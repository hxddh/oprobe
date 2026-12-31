//! Operations for an embedded operator (design v7 B1): [`OperationObserveLayer`] wraps every
//! service, whatever its scheme, and runs each OpenDAL call as one logical operation in an
//! [`OpScope`], so the HTTP requests (or in-process backend calls) it issues are linked to it,
//! the way oprobe's own engine links the requests of the operations it drives.
//!
//! What one operation is:
//! - `stat`, `create_dir`, `rename`, `restore`: one call;
//! - a read: one `open` (until its stream ends or is dropped) or one ranged `read`;
//! - a write, list, batch delete or copy: the writer's (lister's, …) life, from its creation
//!   until it is closed or dropped.
//!
//! Retries. The trace layer sits below the retry layer (it installs the HTTP transport, which the
//! layers above wrap), so OpenDAL's `RetryLayer` calls it again for every attempt. With a
//! [`RetryNotify`] installed (`RetryLayer::with_notify(handle.retry_notify())`), the attempts of
//! one call are one operation: a call that failed with a temporary error is parked on its task;
//! the retry notification (which the retry layer sends right after the failure, before another
//! future of the task runs) marks it retrying and records the backoff; the next attempt of the
//! same call (verb and key) on the same task (or, for a future driven by `block_on`, the same
//! thread) resumes it. Calls running concurrently in one task (`join_all`, `FuturesUnordered`)
//! each keep their own parked attempt. A parked call that is not retried completes as failed
//! (at the next call on its task, or when the handle takes a snapshot); one marked retrying whose
//! retry never comes completes as failed once it is stale. Without the notifier every attempt is
//! an operation of its own.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use opendal_core::raw::oio::{self};
use opendal_core::raw::*;
use opendal_core::*;

use crate::{Api, OpCompletion, OpScope, Recorder};
use crate::unit::Unit;

/// Parked operations at most (calls that failed and may be retried); beyond it the oldest
/// complete as failed.
const MAX_PARKED: usize = 4096;

/// A call marked retrying whose retry never came (its future was dropped during the backoff)
/// completes as failed after this long.
const STALE_RETRY: std::time::Duration = std::time::Duration::from_secs(600);

/// A parked call still not marked retrying this long after it failed never will be (the
/// notification follows a failure at once): the next operation started on any task completes
/// it as failed. 9.3.3 completed it only at the next call on its own task or at a snapshot,
/// so an exporter (OpenTelemetry) saw failed operations late, or not until a snapshot.
const NOT_RETRIED: std::time::Duration = std::time::Duration::from_secs(1);

/// How long past its backoff a retry may wait for a concurrency permit while other operations
/// are in flight (an operation `ConcurrentLimitLayer` beneath `RetryLayer` holds the retry
/// before the trace layer sees it). With nothing else in flight nothing holds a permit, and
/// [`NOT_RETRIED`] applies.
const PERMIT_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// How often the parked calls of every task are swept for [`NOT_RETRIED`] ones, at most.
const SWEEP_EVERY_MS: u64 = 100;

/// The key an embedded operation records (design v7 B1, docs/privacy.md): the first path
/// segment (at most 32 bytes, so prefixes still slice the traffic) and a 48-bit hash of the
/// whole key (so hot keys and repeated reads are still told apart), never the key itself:
/// `logs/2026/11/a.parquet` → `logs/#3f2a…`.
pub fn private_key(path: &str) -> String {
    let path = path.trim_start_matches('/');
    if path.is_empty() {
        return String::new();
    }
    // FNV-1a: stable across processes and Rust versions.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let mut out = String::with_capacity(48);
    if let Some(i) = path.find('/') {
        let mut end = i.min(32);
        while !path.is_char_boundary(end) {
            end -= 1;
        }
        out.push_str(&path[..end]);
        out.push('/');
    }
    out.push('#');
    let h = h >> 16;
    for i in (0..12).rev() {
        out.push(char::from(b"0123456789abcdef"[((h >> (i * 4)) & 0xf) as usize]));
    }
    out
}

/// The error class of an operation that failed with `e` (the classes of oprobe's engine:
/// `rate_limited`, `not_found`, `condition_not_match`, `server_error`, `network`, …).
/// `last_status` is the HTTP status of its last request.
pub fn error_class(e: &Error, last_status: Option<u16>) -> String {
    use ErrorKind as K;
    let class = match e.kind() {
        K::RateLimited => "rate_limited",
        K::PermissionDenied => "permission_denied",
        K::NotFound => "not_found",
        K::ConfigInvalid => "config_invalid",
        K::Unsupported => "unsupported",
        K::IsADirectory => "is_a_directory",
        K::NotADirectory => "not_a_directory",
        K::AlreadyExists => "already_exists",
        K::IsSameFile => "is_same_file",
        K::ConditionNotMatch => "condition_not_match",
        K::RangeNotSatisfied => "range_not_satisfied",
        #[cfg(not(feature = "opendal-0-58"))]
        K::Conflict => "conflict",
        K::Unexpected => match (last_status, e.message()) {
            (Some(429 | 503), _) => "rate_limited",
            (Some(401 | 403), _) => "permission_denied",
            (_, "operation timeout reached" | "io operation timeout reached") => "timeout",
            (_, "cancelled by tail cut" | "io cancelled by tail cut") => "tail_cut",
            (Some(s), _) if s >= 500 => "server_error",
            _ if e.is_temporary() => "network",
            _ => "unexpected",
        },
        other => return other.into_static().to_ascii_lowercase().replace(' ', "_"),
    };
    class.to_owned()
}

/// What an operation in progress carries.
struct OpState {
    scope: Arc<OpScope>,
    verb: &'static str,
    key: String,
    started: Instant,
    read: u64,
    written: u64,
}

/// Coalesces chunked or multi-range `oio::Read::read` calls issued on one `OpReader` (OpenDAL's
/// `Reader::fetch` and concurrent chunked reads) into a single logical read operation. The layer
/// does not see where one call of the application ends, only what one read never does: ask for
/// the same bytes twice ([`ReadGroup::takes`]).
const READ_COALESCE_IDLE: std::time::Duration = std::time::Duration::from_millis(5);

struct ReadGroup {
    st: OpState,
    active: usize,
    calls: usize,
    last_end: Option<Instant>,
    error: Option<Error>,
    /// A read of the group was dropped before it returned (a timeout, the application).
    cancelled: bool,
    /// The last read failed temporarily with a [`RetryNotify`] installed: the scope's retry
    /// count then. A notification raises it, and the retry layer's next attempt (after a
    /// backoff far longer than [`READ_COALESCE_IDLE`]) resumes this group.
    retry_mark: Option<u64>,
    /// The range of that read: the retry layer retries the same range, and a read of another
    /// one is another chunk (9.8 T4: a chunk started during the backoff was taken for the
    /// retry, and its success made the failed read one).
    retry_range: Option<RangeKey>,
    /// The ranges read, or being read (not those that failed).
    ranges: Vec<RangeKey>,
    /// The end of the furthest range asked for, those that failed included.
    asked_to: u64,
}

/// A read's range, as [`ReadGroup::retry_range`] compares it.
type RangeKey = (u64, Option<u64>);

fn range_key(r: &BytesRange) -> RangeKey {
    (r.offset(), r.size())
}

fn range_end(r: RangeKey) -> u64 {
    r.1.map_or(u64::MAX, |n| r.0.saturating_add(n))
}

/// Two ranges share bytes, or may (one without an end, the whole object).
fn overlap(a: RangeKey, b: RangeKey) -> bool {
    a.0 < range_end(b) && b.0 < range_end(a)
}

impl ReadGroup {
    /// A read of `range` can be another part of this read: it asks for none of the bytes
    /// already asked for, and the operation still has room for its request. (1.6.0 joined every
    /// read that overlapped another in time: a reader shared by an application's tasks was one
    /// operation, as long as its traffic, and in no snapshot before that ended.)
    fn takes(&self, range: RangeKey) -> bool {
        self.ranges.len() < crate::scope::MAX_REQUESTS_PER_OP
            && !self.ranges.iter().any(|r| overlap(*r, range))
    }

    /// `range` starts where one of its ranges ends.
    fn follows(&self, range: RangeKey) -> bool {
        self.ranges
            .iter()
            .any(|r| r.1.is_some_and(|n| r.0.saturating_add(n) == range.0))
    }

    /// With none of its reads in flight, `range` can still be the next part of this read: it
    /// lies after all of them (a chunked stream goes on where it was, `Reader::fetch` reads its
    /// ranges in order). One before them is another read: an index after its footer. (Until
    /// 1.6.2 any range within [`READ_COALESCE_IDLE`] joined.)
    fn goes_on_with(&self, range: RangeKey) -> bool {
        self.asked_to <= range.0
    }

    /// `range` was not read: the retry asks for it again.
    fn forget(&mut self, range: RangeKey) {
        if let Some(i) = self.ranges.iter().rposition(|r| *r == range) {
            self.ranges.swap_remove(i);
        }
    }

    /// A retry notification followed the group's failed read, and its retry has not come yet
    /// (nor gone stale).
    fn retry_pending(&self) -> bool {
        self.retry_mark
            .is_some_and(|m| self.st.scope.with(|d| d.retries) > m)
            && self.last_end.is_none_or(|t| t.elapsed() <= STALE_RETRY)
    }

    /// [`ReadGroup::retry_pending`], with no read of the group in flight.
    fn awaiting_retry(&self) -> bool {
        self.active == 0 && self.retry_pending()
    }

    /// The failed read's retry is pending, and `range` is its range.
    fn is_retry(&self, range: RangeKey) -> bool {
        self.retry_pending() && self.retry_range == Some(range)
    }

    /// A read failed temporarily (or was cut) with a [`RetryNotify`] installed: its retry may
    /// follow.
    fn mark_retry(&mut self, range: RangeKey) {
        self.retry_mark = Some(self.st.scope.with(|d| d.retries));
        self.retry_range = Some(range);
    }

    /// Complete the group's operation: as its failure when one of its reads failed (9.7: a
    /// sibling dropped after it made the read `cancelled`), else as cancelled when one of its
    /// reads was dropped.
    fn finish(self, obs: &Observer) {
        obs.linker.forget_scope(&self.st.scope);
        let end = self.last_end.unwrap_or_else(Instant::now);
        if self.cancelled && self.error.is_none() {
            complete(&obs.recorder, self.st, end, Some("cancelled".into()));
        } else {
            obs.finish_at(self.st, end, self.error.as_ref(), self.calls == 1);
        }
    }
}

/// One read of a [`ReadGroup`] in flight: dropped before it returned, it leaves the group,
/// which then completes as cancelled. (9.3.3 left the group's count of reads above zero, and
/// the operation never completed: it stayed live and in flight, and held its intervals open.)
struct ActiveRead<'a> {
    slot: &'a ReadSlot,
    /// The scope of the group it belongs to.
    op: u64,
    range: RangeKey,
    returned: bool,
}

impl Drop for ActiveRead<'_> {
    fn drop(&mut self) {
        if self.returned {
            return;
        }
        let mut given_up = Vec::new();
        let mut g = self.slot.group.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(x) = g.of(self.op) {
            x.active = x.active.saturating_sub(1);
            x.last_end = Some(Instant::now());
            x.cancelled = true;
            x.forget(self.range);
            // A `TimeoutLayer` beneath `RetryLayer` drops the attempt it cuts: a retry may
            // follow, as after a failed attempt, and resumes this group (9.6: after a backoff
            // over `READ_COALESCE_IDLE` the retry was a second operation, and a fast retry that
            // succeeded still left the group `cancelled`).
            if self.slot.obs.linker.enabled() {
                let cut = Error::new(ErrorKind::Unexpected, "cancelled").set_temporary();
                given_up = self.slot.obs.hold_failed_call(&x.st, &cut);
                x.mark_retry(self.range);
            }
        }
        drop(g);
        self.slot.obs.complete_parked(given_up);
    }
}

/// Shared slot registered with [`Linker`] while an [`OpReader`] holds a coalesced [`ReadGroup`],
/// so [`Linker::flush`] (`Handle::snapshot`) completes finished bursts even before the caller
/// drops its `Reader`.
struct ReadSlot {
    group: Mutex<Groups>,
    obs: Observer,
}

/// The reads of one reader that are not complete.
#[derive(Default)]
struct Groups {
    /// What the next range may join.
    open: Option<ReadGroup>,
    /// Those no range joins any more, with reads in flight or a retry to come.
    closed: Vec<ReadGroup>,
}

impl Groups {
    fn all(&mut self) -> impl Iterator<Item = &mut ReadGroup> {
        self.open.iter_mut().chain(&mut self.closed)
    }

    /// The group of scope `op`.
    fn of(&mut self, op: u64) -> Option<&mut ReadGroup> {
        self.all().find(|x| x.st.scope.id == op)
    }

    /// Take out the groups `f` matches.
    fn take(&mut self, f: impl Fn(&ReadGroup) -> bool) -> Vec<ReadGroup> {
        let (mut out, keep) = std::mem::take(&mut self.closed).into_iter().partition(&f);
        self.closed = keep;
        if self.open.as_ref().is_some_and(&f) {
            Vec::extend(&mut out, self.open.take());
        }
        out
    }
}

impl crate::unit::EndsWithUnit for ReadSlot {
    fn unit_ended(&self, _unit: &Unit) {
        self.flush_idle(true);
    }
}

impl ReadSlot {
    /// Complete the group when no read of it is in flight. A group whose retry is pending stays
    /// (a snapshot between a failed attempt and its retry must not split them), unless `force`
    /// (the reader is gone: no retry can come).
    fn flush_idle(&self, force: bool) {
        let done = {
            let mut g = self.group.lock().unwrap_or_else(|e| e.into_inner());
            g.take(|x| x.active == 0 && (force || !x.awaiting_retry()))
        };
        for g in done {
            g.finish(&self.obs);
        }
    }
}

fn same_op_family(a: &str, b: &str) -> bool {
    a == b || (a.starts_with("read.") && b.starts_with("read."))
}

/// Where a call runs: its Tokio task, or (a future driven by `block_on`, which never moves) its
/// thread. A retry layer retries a call on the same one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Key {
    Task(tokio::task::Id),
    Thread(std::thread::ThreadId),
}

fn key() -> Key {
    match tokio::task::try_id() {
        Some(id) => Key::Task(id),
        None => Key::Thread(std::thread::current().id()),
    }
}

/// A call parked after a temporary failure, waiting to learn whether it is retried.
struct Parked {
    op: OpState,
    /// The unit of work the call belongs to.
    unit: Option<u64>,
    ended: Instant,
    error: String,
    retrying: bool,
    /// When the retry is due (the end of its backoff), once marked retrying.
    due: Option<Instant>,
}

impl Parked {
    /// Marked retrying, and the retry never came: [`NOT_RETRIED`] past the end of its backoff
    /// (the caller dropped the operation while it backed off), or stale. 9.5 waited
    /// [`STALE_RETRY`] (10 minutes) in every case, and the operation stayed in flight and out of
    /// every snapshot meanwhile.
    ///
    /// While `others` (operations other than the parked ones) are in flight, the retry may be
    /// waiting for a permit they hold, and gets [`PERMIT_WAIT`] (9.7 T3: under a saturated
    /// `ConcurrentLimitLayer` it was split, as a failure and a second operation).
    fn retry_overdue(&self, others: bool) -> bool {
        let slack = if others { PERMIT_WAIT } else { NOT_RETRIED };
        self.due.is_some_and(|d| d.elapsed() > slack) || self.ended.elapsed() > STALE_RETRY
    }
}

/// Links the attempts of a retried call (see the module documentation).
#[derive(Default)]
pub struct Linker {
    /// A [`RetryNotify`] exists: temporary failures are parked.
    enabled: AtomicBool,
    /// Per task, its parked calls in the order they failed.
    parked: Mutex<HashMap<Key, Vec<Parked>>>,
    /// Multi-call operations (writers, listers, …) whose last call failed temporarily: the
    /// scope a retry notification on that task belongs to.
    /// Each with when its call failed. An entry leaves when its retry comes, when its
    /// operation ends on the task, or, once the map is full, oldest first.
    scopes: Mutex<HashMap<Key, (Arc<OpScope>, Instant)>>,
    /// Entries in `scopes`, read without its lock.
    held_scopes: std::sync::atomic::AtomicUsize,
    /// When the parked calls were last swept ([`Linker::expire`]): ms since [`origin`].
    last_sweep_ms: std::sync::atomic::AtomicU64,
    /// Where the parked calls of a unit that ends complete.
    recorder: std::sync::OnceLock<std::sync::Weak<Recorder>>,
    /// Active [`OpReader`] slots holding coalesced chunked/range reads.
    readers: Mutex<Readers>,
}

/// The readers alive, and some gone since they were last looked through.
#[derive(Default)]
struct Readers {
    slots: Vec<std::sync::Weak<ReadSlot>>,
    /// How many `slots` may hold before it is looked through: twice those alive the last time,
    /// so that a new reader costs the same however many there are.
    prune_at: usize,
}

impl Readers {
    fn add(&mut self, slot: &Arc<ReadSlot>) {
        if self.slots.len() >= self.prune_at.max(MAX_PARKED) {
            self.slots.retain(|w| w.strong_count() > 0);
            self.prune_at = self.slots.len() * 2;
        }
        self.slots.push(Arc::downgrade(slot));
    }

    /// Those alive; the others go.
    fn live(&mut self) -> Vec<Arc<ReadSlot>> {
        let mut live = Vec::with_capacity(self.slots.len());
        self.slots.retain(|w| {
            let slot = w.upgrade();
            let alive = slot.is_some();
            live.extend(slot);
            alive
        });
        self.prune_at = live.len() * 2;
        live
    }
}

impl std::fmt::Debug for Linker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Linker")
    }
}

impl crate::unit::EndsWithUnit for Linker {
    /// The calls of `unit` that failed for good complete in it: its future has returned, so no
    /// retry follows. (1.6.0 completed them at the task's next call: a unit whose last call
    /// failed after its retries lost the failure, and one that did nothing else was not
    /// counted.) One backing off on another task goes on: it is not part of the unit.
    fn unit_ended(&self, unit: &Unit) {
        let Some(rec) = self.recorder.get().and_then(std::sync::Weak::upgrade) else {
            return;
        };
        let here = key();
        let mut done = Vec::new();
        {
            let mut p = self.parked();
            for (id, calls) in p.iter_mut() {
                done.extend(take_where(calls, |x| {
                    x.unit == Some(unit.id) && (!x.retrying || *id == here)
                }));
            }
            p.retain(|_, calls| !calls.is_empty());
        }
        for x in done {
            complete(&rec, x.op, x.ended, Some(x.error));
        }
    }
}

impl Linker {
    fn parked(&self) -> std::sync::MutexGuard<'_, HashMap<Key, Vec<Parked>>> {
        self.parked.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn scopes(&self) -> std::sync::MutexGuard<'_, HashMap<Key, (Arc<OpScope>, Instant)>> {
        self.scopes.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The scope a retry notification on task `id` belongs to, taken out.
    fn take_scope(&self, id: Key) -> Option<Arc<OpScope>> {
        if self.held_scopes.load(Ordering::Relaxed) == 0 {
            return None;
        }
        let mut s = self.scopes();
        // A retry follows its failure at once: a scope held this long belongs to an operation
        // whose task went on to other work (a thread-keyed one, to an unrelated later call).
        let out = s
            .remove(&id)
            .filter(|(_, at)| at.elapsed() <= STALE_RETRY)
            .map(|(scope, _)| scope);
        self.held_scopes.store(s.len(), Ordering::Relaxed);
        out
    }

    /// `scope` failed a call on task `id`: a retry notification there belongs to it. A full
    /// map makes room by evicting its oldest entry (9.3.3 refused new entries instead, and
    /// once 4 096 operations had left theirs behind no retry was linked again).
    fn hold_scope(&self, id: Key, scope: Arc<OpScope>) {
        let mut s = self.scopes();
        if s.len() >= MAX_PARKED
            && !s.contains_key(&id)
            && let Some(oldest) = s.iter().min_by_key(|(_, (_, at))| *at).map(|(k, _)| *k)
        {
            s.remove(&oldest);
        }
        s.insert(id, (scope, Instant::now()));
        self.held_scopes.store(s.len(), Ordering::Relaxed);
    }

    /// `scope`'s operation ended: its entry on this task, if any, goes.
    fn forget_scope(&self, scope: &Arc<OpScope>) {
        if self.held_scopes.load(Ordering::Relaxed) == 0 {
            return;
        }
        let mut s = self.scopes();
        let id = key();
        if s.get(&id).is_some_and(|(held, _)| Arc::ptr_eq(held, scope)) {
            s.remove(&id);
        }
        self.held_scopes.store(s.len(), Ordering::Relaxed);
    }

    fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Complete every parked call that is not being retried, or whose retry never came
    /// (before a snapshot), plus any idle coalesced [`OpReader`] bursts.
    pub fn flush(&self, rec: &Recorder) {
        let slots = self
            .readers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .live();
        for s in slots {
            s.flush_idle(false);
        }
        if !self.enabled() {
            return;
        }
        // Scopes whose retry never came (9.5 C4: they stayed until the map filled up).
        {
            let mut s = self.scopes();
            s.retain(|_, (_, at)| at.elapsed() <= STALE_RETRY);
            self.held_scopes.store(s.len(), Ordering::Relaxed);
        }
        let done: Vec<Parked> = {
            let mut p = self.parked();
            let others = others_in_flight(rec, &p);
            let mut done = Vec::new();
            for calls in p.values_mut() {
                done.extend(take_where(calls, |x| !x.retrying || x.retry_overdue(others)));
            }
            p.retain(|_, calls| !calls.is_empty());
            done
        };
        for x in done {
            complete(rec, x.op, x.ended, Some(x.error));
        }
    }

    /// Complete the parked calls of every task that were not retried by now, or whose retry
    /// never came; at most every [`SWEEP_EVERY_MS`].
    fn expire(&self, rec: &Recorder) {
        let now = origin().elapsed().as_millis() as u64;
        let last = self.last_sweep_ms.load(Ordering::Relaxed);
        if now < last + SWEEP_EVERY_MS
            || self
                .last_sweep_ms
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        let done: Vec<Parked> = {
            let mut p = self.parked();
            if p.is_empty() {
                return;
            }
            let others = others_in_flight(rec, &p);
            let mut done = Vec::new();
            for calls in p.values_mut() {
                done.extend(take_where(calls, |x| {
                    let age = x.ended.elapsed();
                    (!x.retrying && age > NOT_RETRIED) || x.retry_overdue(others)
                }));
            }
            p.retain(|_, calls| !calls.is_empty());
            done
        };
        for x in done {
            complete(rec, x.op, x.ended, Some(x.error));
        }
    }

    /// Take the parked calls of task `id` that were not retried: the retry notification
    /// follows a failure at once, so a call still not marked retrying never will be.
    fn take_not_retried(&self, id: Key) -> Vec<Parked> {
        let mut p = self.parked();
        let Some(calls) = p.get_mut(&id) else {
            return Vec::new();
        };
        let done = take_where(calls, |x| !x.retrying);
        if calls.is_empty() {
            p.remove(&id);
        }
        done
    }
}

/// Operations other than the parked calls are in flight (each parked call is an operation
/// started and not completed).
fn others_in_flight(rec: &Recorder, parked: &HashMap<Key, Vec<Parked>>) -> bool {
    rec.ops_in_flight() > parked.values().map(Vec::len).sum::<usize>() as u64
}

/// The origin of [`Linker::last_sweep_ms`].
fn origin() -> Instant {
    static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

/// Remove and return the elements of `v` matching `f`, keeping the order of the others.
fn take_where(v: &mut Vec<Parked>, f: impl Fn(&Parked) -> bool) -> Vec<Parked> {
    let (out, keep) = std::mem::take(v).into_iter().partition(|x| f(x));
    *v = keep;
    out
}

/// The retry notifier of [`crate::Handle::retry_notify`]: pass it to OpenDAL's
/// `RetryLayer::with_notify`, so retries land in the profile's Retries section (count, backoff,
/// throttling) and the attempts of one call are one operation.
#[derive(Clone)]
pub struct RetryNotify {
    recorder: Arc<Recorder>,
    linker: Arc<Linker>,
    /// Hears the retries of operators without the trace layer too: those are not its own.
    traced_only: bool,
}

impl std::fmt::Debug for RetryNotify {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RetryNotify")
    }
}

impl RetryNotify {
    pub(crate) fn new(recorder: Arc<Recorder>, linker: Arc<Linker>) -> Self {
        let _ = linker.recorder.set(Arc::downgrade(&recorder));
        linker.enabled.store(true, Ordering::Relaxed);
        recorder.set_retries_linked(true);
        Self {
            recorder,
            linker,
            traced_only: false,
        }
    }

    /// For a retry layer that operators without the trace layer have too.
    #[cfg(feature = "opendal-0-60")]
    pub(crate) fn of_traced_only(mut self) -> Self {
        self.traced_only = true;
        self
    }

    /// The retry layer is about to wait `backoff` before retrying after `err`.
    pub fn retrying(&self, err: &Error, backoff: std::time::Duration) {
        let throttled = err.kind() == ErrorKind::RateLimited;
        let tail_cut = err.message().contains("tail cut");
        let scope = self.retried_scope(backoff);
        if scope.is_none() && self.traced_only {
            return;
        }
        if let Some(e) = self.recorder.exporter() {
            // The status of the attempt that failed tells 503 from a network error.
            let last = scope
                .as_ref()
                .and_then(|s| s.with(|d| d.requests.last().map(|r| r.status)));
            e.on_retry(retry_reason(err, last), backoff);
        }
        match scope {
            Some(s) => s.record_retry_with_cut(backoff, throttled, tail_cut),
            None => self.recorder.record_unscoped_retry(backoff),
        }
    }

    /// The operation a retry notification on this task belongs to: the current scope (the
    /// trace layer above the retry layer); else the call that just failed on this task (the
    /// last one parked and not yet retrying, now marked retrying); else the multi-call
    /// operation whose call failed last.
    fn retried_scope(&self, backoff: std::time::Duration) -> Option<Arc<OpScope>> {
        if let Some(s) = OpScope::current() {
            return Some(s);
        }
        let id = key();
        if let Some(p) = self
            .linker
            .parked()
            .get_mut(&id)
            .and_then(|calls| calls.iter_mut().rev().find(|p| !p.retrying))
        {
            p.retrying = true;
            p.due = Some(Instant::now() + backoff);
            return Some(p.op.scope.clone());
        }
        self.linker.take_scope(id)
    }
}

impl opendal_layer_retry::RetryInterceptor for RetryNotify {
    fn intercept(&self, event: opendal_layer_retry::RetryEvent<'_>) {
        self.retrying(event.err, event.retry_after);
    }
}

/// Hand a completed operation to the recorder.
fn complete(rec: &Recorder, st: OpState, end: Instant, error: Option<String>) {
    let data = st.scope.take();
    let latency_us = end.saturating_duration_since(st.started).as_micros() as u64;
    let verb = match st.verb {
        "write"
            if data.requests.iter().any(|r| {
                matches!(
                    r.api,
                    Api::UploadPart | Api::CreateMultipart | Api::CompleteMultipart
                )
            }) =>
        {
            "write.multipart"
        }
        v => v,
    };
    rec.complete_op(
        true,
        OpCompletion {
            verb,
            op_id: st.scope.id,
            started: st.started,
            latency_us,
            logical_read: st.read,
            logical_write: st.written,
            error,
            key: st.key,
            data,
            schedule_us: None,
        },
    );
}

#[derive(Clone)]
struct Observer {
    recorder: Arc<Recorder>,
    linker: Arc<Linker>,
}

impl Observer {
    /// Start (or, for the retry of a parked call on this task, resume) an operation. `None`
    /// when an operation is already in progress on this task (an outer trace layer, or
    /// oprobe's engine): its scope collects the requests.
    fn start(&self, verb: &'static str, path: &str) -> Option<OpState> {
        if OpScope::current().is_some() {
            return None;
        }
        if self.linker.enabled() {
            self.linker.expire(&self.recorder);
            self.complete_parked(self.linker.take_not_retried(key()));
        }
        self.begin(verb, path)
    }

    /// Complete parked calls that no retry followed. Never with a lock held: the exporter
    /// hears of them.
    fn complete_parked(&self, calls: Vec<Parked>) {
        for p in calls {
            complete(&self.recorder, p.op, p.ended, Some(p.error));
        }
    }

    /// [`Observer::start`], once this task's calls that were not retried are taken out.
    fn begin(&self, verb: &'static str, path: &str) -> Option<OpState> {
        if OpScope::current().is_some() {
            return None;
        }
        let key_of_path = private_key(path);
        if self.linker.enabled() {
            let id = key();
            // The retry of a parked call: the retry layer calls again with the same verb family
            // (a mid-stream `read.full` retry resumes with `read.range`) and path.
            let mut parked = self.linker.parked();
            if let Some(calls) = parked.get_mut(&id)
                && let Some(i) = calls
                    .iter()
                    .position(|p| same_op_family(p.op.verb, verb) && p.op.key == key_of_path)
            {
                let p = calls.remove(i);
                if calls.is_empty() {
                    parked.remove(&id);
                }
                return Some(p.op);
            }
        }
        let started = Instant::now();
        let scope = OpScope::new_at(true, started, Some(self.recorder.clone()));
        scope.add_key(path);
        self.recorder.op_started_at(scope.id, started);
        Some(OpState {
            scope,
            verb,
            key: key_of_path,
            started,
            read: 0,
            written: 0,
        })
    }

    /// End a single-call operation: a temporary failure is parked while a retry may follow.
    fn finish(&self, st: OpState, err: Option<&Error>) {
        self.finish_at(st, Instant::now(), err, true);
    }

    fn finish_at(&self, st: OpState, end: Instant, err: Option<&Error>, may_park: bool) {
        let Some(e) = err else {
            complete(&self.recorder, st, end, None);
            return;
        };
        let class = class_of(&st.scope, e);
        if may_park && e.is_temporary() && self.linker.enabled() {
            self.park(st, end, class);
            return;
        }
        complete(&self.recorder, st, end, Some(class));
    }

    /// Park a failed call of this task while a retry may follow ([`Linker`] on): a retry links
    /// to it, and it completes as `class` when none comes.
    fn park(&self, st: OpState, end: Instant, class: String) {
        let id = key();
        let unit = st.scope.with(|d| d.unit.clone());
        // An earlier failure of a multi-call operation on this task was not retried.
        self.linker.take_scope(id);
        let mut done = self.linker.take_not_retried(id);
        {
            let mut p = self.linker.parked();
            if p.values().map(Vec::len).sum::<usize>() >= MAX_PARKED {
                // Full: the oldest parked call completes as failed.
                let oldest = p
                    .iter()
                    .flat_map(|(k, calls)| {
                        calls.iter().enumerate().map(move |(i, x)| (*k, i, x.ended))
                    })
                    .min_by_key(|(_, _, ended)| *ended)
                    .map(|(k, i, _)| (k, i));
                if let Some((k, i)) = oldest
                    && let Some(calls) = p.get_mut(&k)
                {
                    done.push(calls.remove(i));
                    if calls.is_empty() {
                        p.remove(&k);
                    }
                }
            }
            p.entry(id).or_default().push(Parked {
                op: st,
                unit: unit.as_ref().map(|u| u.id),
                ended: end,
                error: class,
                retrying: false,
                due: None,
            });
        }
        if let Some(u) = unit {
            let linker: Arc<dyn crate::unit::EndsWithUnit> = self.linker.clone();
            u.flush_at_end(Arc::downgrade(&linker));
        }
        for x in done {
            complete(&self.recorder, x.op, x.ended, Some(x.error));
        }
    }

    /// Creating a writer (lister, copier) failed: the operation ends there.
    fn failed_start(&self, st: Option<OpState>, e: Error) -> Error {
        if let Some(st) = st {
            let class = class_of(&st.scope, &e);
            complete(&self.recorder, st, Instant::now(), Some(class));
        }
        e
    }

    /// A call of a multi-call operation failed: a retry notification on this task belongs to
    /// its scope.
    fn failed_call(&self, st: &OpState, e: &Error) {
        self.complete_parked(self.hold_failed_call(st, e));
    }

    /// [`Observer::failed_call`], leaving the calls it ends to [`Observer::complete_parked`].
    #[must_use]
    fn hold_failed_call(&self, st: &OpState, e: &Error) -> Vec<Parked> {
        if !e.is_temporary() || !self.linker.enabled() {
            return Vec::new();
        }
        // Parked calls of this task not retried by now never will be: the notification
        // that follows is this call's.
        let given_up = self.linker.take_not_retried(key());
        self.linker.hold_scope(key(), st.scope.clone());
        given_up
    }
}

/// The reason of a retry after `e` (the status of the last request, when known), as the
/// exporter labels it: a few values, whatever the error.
fn retry_reason(e: &Error, last_status: Option<u16>) -> &'static str {
    match error_class(e, last_status).as_str() {
        "rate_limited" => "throttled",
        "server_error" => "server_error",
        "timeout" => "timeout",
        "tail_cut" => "tail_cut",
        "network" => "network",
        _ => "other",
    }
}

fn class_of(scope: &OpScope, e: &Error) -> String {
    let last = scope.with(|d| {
        d.signer_refused
            .or_else(|| d.requests.last().map(|r| r.status))
    });
    error_class(e, last)
}

/// Run `fut` in the operation's scope (as is when there is none).
async fn in_scope<F: std::future::Future>(st: &Option<OpState>, fut: F) -> F::Output {
    match st {
        Some(s) => s.scope.run(fut).await,
        None => fut.await,
    }
}

/// Run one call of a multi-call operation (a writer's `write`, a lister's `next`, …) in its
/// scope. Cut before it returns (a `TimeoutLayer` beneath `RetryLayer`), the call is noted as
/// failed, so the retry that follows on the same object belongs to this operation (9.7 T4: it
/// went unattributed).
async fn call_in<F: std::future::Future>(obs: &Observer, st: &Option<OpState>, fut: F) -> F::Output {
    struct Cut<'a>(&'a Observer, Option<&'a OpState>);
    impl Drop for Cut<'_> {
        fn drop(&mut self) {
            if let Some(st) = self.1.take()
                && self.0.linker.enabled()
            {
                let cut = Error::new(ErrorKind::Unexpected, "cancelled").set_temporary();
                self.0.failed_call(st, &cut);
            }
        }
    }
    let mut cut = Cut(obs, st.as_ref());
    let r = in_scope(st, fut).await;
    cut.1 = None;
    r
}

/// Synchronous counterpart of [`in_scope`] (constructor calls and `Drop` cleanup).
fn in_sync_scope<R>(st: &Option<OpState>, f: impl FnOnce() -> R) -> R {
    match st {
        Some(s) => s.scope.sync_run(f),
        None => f(),
    }
}

/// An operation that completes when dropped, as cancelled, unless it was finished: a future
/// dropped by a timeout or the application is still counted.
struct OpGuard {
    obs: Observer,
    st: Option<OpState>,
}

impl OpGuard {
    fn new(obs: &Observer, verb: &'static str, path: &str) -> Self {
        Self {
            st: obs.start(verb, path),
            obs: obs.clone(),
        }
    }

    fn finish(mut self, err: Option<&Error>) {
        if let Some(st) = self.st.take() {
            self.obs.finish(st, err);
        }
    }
}

impl Drop for OpGuard {
    /// Dropped before it returned. With retries linked the call is parked, as `cancelled`:
    /// `TimeoutLayer` beneath `RetryLayer` drops the attempt it cuts, and the retry that
    /// follows is the same operation (9.5 C3: it counted as a second one, the first
    /// `cancelled`, and the retry went unscoped). Without a retry it completes as `cancelled`.
    fn drop(&mut self) {
        if let Some(st) = self.st.take() {
            if self.obs.linker.enabled() {
                self.obs.park(st, Instant::now(), "cancelled".into());
                return;
            }
            complete(
                &self.obs.recorder,
                st,
                Instant::now(),
                Some("cancelled".into()),
            );
        }
    }
}

/// Wraps every service in operation scopes (see the module documentation).
#[derive(Clone)]
pub struct OperationObserveLayer {
    obs: Observer,
}

impl std::fmt::Debug for OperationObserveLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OperationObserveLayer")
    }
}

impl OperationObserveLayer {
    pub fn new(recorder: Arc<Recorder>, linker: Arc<Linker>) -> Self {
        Self {
            obs: Observer { recorder, linker },
        }
    }
}

impl Layer for OperationObserveLayer {
    fn apply_service(&self, inner: Servicer) -> Servicer {
        Arc::new(OpService {
            inner,
            obs: self.obs.clone(),
        })
    }
}

struct OpService {
    inner: Servicer,
    obs: Observer,
}

impl std::fmt::Debug for OpService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpService")
    }
}

impl OpService {
    async fn one<T>(
        &self,
        verb: &'static str,
        path: &str,
        fut: impl std::future::Future<Output = Result<T>>,
    ) -> Result<T> {
        if OpScope::current().is_some() {
            return fut.await;
        }
        let g = OpGuard::new(&self.obs, verb, path);
        let r = in_scope(&g.st, fut).await;
        g.finish(r.as_ref().err());
        r
    }
}

impl Service for OpService {
    type Reader = OpReader;
    type Writer = OpWriter;
    type Lister = OpLister;
    type Deleter = OpDeleter;
    type Copier = OpCopier;
    #[cfg(not(feature = "opendal-0-58"))]
    type Composer = OpComposer;

    fn info(&self) -> ServiceInfo {
        self.inner.info()
    }

    fn capability(&self) -> Capability {
        self.inner.capability()
    }

    #[cfg(feature = "opendal-0-60")]
    fn hints(&self) -> opendal_core::Hints {
        self.inner.hints()
    }

    async fn create_dir(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: OpCreateDir,
    ) -> Result<RpCreateDir> {
        self.one("create_dir", path, self.inner.create_dir(ctx, path, args))
            .await
    }

    fn read(&self, ctx: &OperationContext, path: &str, args: OpRead) -> Result<Self::Reader> {
        Ok(OpReader {
            inner: self.inner.read(ctx, path, args)?,
            obs: self.obs.clone(),
            path: path.to_owned(),
            slot: std::sync::OnceLock::new(),
            unit: Unit::current(),
        })
    }

    fn write(&self, ctx: &OperationContext, path: &str, args: OpWrite) -> Result<Self::Writer> {
        let st = if OpScope::current().is_some() {
            None
        } else {
            self.obs.start("write", path)
        };
        let inner = match in_sync_scope(&st, || self.inner.write(ctx, path, args)) {
            Ok(i) => i,
            Err(e) => return Err(self.obs.failed_start(st, e)),
        };
        Ok(OpWriter {
            inner: Some(inner),
            obs: self.obs.clone(),
            st,
            error: None,
            closed: false,
        })
    }

    fn copy(
        &self,
        ctx: &OperationContext,
        from: &str,
        to: &str,
        args: OpCopy,
        #[cfg(feature = "opendal-0-58")] opts: opendal_core::raw::OpCopier,
    ) -> Result<Self::Copier> {
        let st = if OpScope::current().is_some() {
            None
        } else {
            self.obs.start("copy", to)
        };
        if let Some(st) = &st {
            st.scope.add_key(from);
        }
        let inner = match in_sync_scope(&st, || copy!(self.inner, ctx, from, to, args, opts)) {
            Ok(i) => i,
            Err(e) => return Err(self.obs.failed_start(st, e)),
        };
        Ok(OpCopier {
            inner: Some(inner),
            obs: self.obs.clone(),
            st,
            error: None,
        })
    }

    #[cfg(not(feature = "opendal-0-58"))]
    fn compose(&self, ctx: &OperationContext, to: &str, args: opendal_core::raw::OpCompose) -> Result<Self::Composer> {
        let st = if OpScope::current().is_some() {
            None
        } else {
            self.obs.start("compose", to)
        };
        let inner = match in_sync_scope(&st, || self.inner.compose(ctx, to, args)) {
            Ok(i) => i,
            Err(e) => return Err(self.obs.failed_start(st, e)),
        };
        Ok(OpComposer {
            inner: Some(inner),
            obs: self.obs.clone(),
            st,
            error: None,
        })
    }

    async fn rename(
        &self,
        ctx: &OperationContext,
        from: &str,
        to: &str,
        args: OpRename,
    ) -> Result<RpRename> {
        if OpScope::current().is_some() {
            return self.inner.rename(ctx, from, to, args).await;
        }
        let g = OpGuard::new(&self.obs, "rename", to);
        if let Some(st) = &g.st {
            st.scope.add_key(from);
        }
        let r = in_scope(&g.st, self.inner.rename(ctx, from, to, args)).await;
        g.finish(r.as_ref().err());
        r
    }

    #[cfg(not(feature = "opendal-0-58"))]
    async fn restore(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: opendal_core::raw::OpRestore,
    ) -> Result<opendal_core::raw::RpRestore> {
        self.one("restore", path, self.inner.restore(ctx, path, args))
            .await
    }

    async fn stat(&self, ctx: &OperationContext, path: &str, args: OpStat) -> Result<RpStat> {
        self.one("stat", path, self.inner.stat(ctx, path, args))
            .await
    }

    fn delete(&self, ctx: &OperationContext) -> Result<Self::Deleter> {
        Ok(OpDeleter {
            inner: Some(self.inner.delete(ctx)?),
            obs: self.obs.clone(),
            st: None,
            started: false,
            error: None,
        })
    }

    fn list(&self, ctx: &OperationContext, path: &str, args: OpList) -> Result<Self::Lister> {
        let st = if OpScope::current().is_some() {
            None
        } else {
            self.obs.start("list", path)
        };
        let inner = match in_sync_scope(&st, || self.inner.list(ctx, path, args)) {
            Ok(i) => i,
            Err(e) => return Err(self.obs.failed_start(st, e)),
        };
        Ok(OpLister {
            inner: Some(inner),
            obs: self.obs.clone(),
            st,
            error: None,
            in_call: false,
        })
    }

    async fn presign(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: OpPresign,
    ) -> Result<RpPresign> {
        self.inner.presign(ctx, path, args).await
    }
}

/// A multi-call operation's end: `error` is the last call's failure, if it was not followed
/// by a success.
/// A call on a writer, deleter or copier after its `close` or `abort`: OpenDAL's own error for it
/// (`CompleteLayer`), not a panic (9.7: the layer turned the application's error into a crash).
fn ended(what: &str) -> Error {
    Error::new(
        ErrorKind::Unexpected,
        format!("{what} has been closed or aborted"),
    )
}

fn end_multi(obs: &Observer, st: &mut Option<OpState>, error: Option<String>) {
    if let Some(st) = st.take() {
        // A retry notification can no longer be this operation's.
        obs.linker.forget_scope(&st.scope);
        complete(&obs.recorder, st, Instant::now(), error);
    }
}

pub struct OpReader {
    inner: oio::Reader,
    obs: Observer,
    path: String,
    slot: std::sync::OnceLock<Arc<ReadSlot>>,
    /// The unit of work that made the reader: OpenDAL reads concurrent ranges on tasks of its
    /// own, which know no unit.
    unit: Option<Arc<Unit>>,
}

fn read_verb(range: &BytesRange) -> &'static str {
    if range.is_full() {
        "read.full"
    } else {
        "read.range"
    }
}

/// Note the range `st`'s read asks for, when the workload is recorded.
fn note_range(obs: &Observer, scope: &OpScope, range: &BytesRange) {
    if !obs.recorder.records_workload() {
        return;
    }
    let asked = match (range.is_suffix(), range.offset(), range.size()) {
        (true, _, size) => (None, size),
        (false, offset, size) => (Some(offset), size),
    };
    scope.with(|d| {
        if d.ranges.len() < crate::workload::MAX_RANGES_PER_OP {
            d.ranges.push(asked);
        } else {
            d.ranges_truncated = true;
        }
    });
}

/// A whole read of `range` returned `len` bytes: a range to the object's end is noted as long
/// as it was. The bytes of its operation could not say it: they count a range read twice twice.
fn note_returned(obs: &Observer, scope: &OpScope, range: &BytesRange, len: u64) {
    if range.is_suffix() || range.size().is_some() || !obs.recorder.records_workload() {
        return;
    }
    let asked = (Some(range.offset()), None);
    scope.with(|d| {
        if let Some(r) = d.ranges.iter_mut().find(|r| **r == asked) {
            r.1 = Some(len);
        }
    });
}

impl oio::Read for OpReader {
    #[cfg(feature = "opendal-0-60")]
    fn check_range(&self, range: BytesRange) -> Result<()> {
        self.inner.check_range(range)
    }

    async fn open(&self, range: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
        if OpScope::current().is_some() {
            return self.inner.open(range).await;
        }
        let mut g = Unit::or(self.unit.as_ref(), || {
            OpGuard::new(&self.obs, read_verb(&range), &self.path)
        });
        if let Some(st) = &g.st {
            note_range(&self.obs, &st.scope, &range);
        }
        match in_scope(&g.st, self.inner.open(range)).await {
            Ok((rp, stream)) => {
                let st = g.st.take();
                Ok((
                    rp,
                    Box::new(OpStream {
                        inner: Some(stream),
                        obs: self.obs.clone(),
                        st,
                        in_call: false,
                    }) as Box<dyn oio::ReadStreamDyn>,
                ))
            }
            Err(e) => {
                g.finish(Some(&e));
                Err(e)
            }
        }
    }

    async fn read(&self, range: BytesRange) -> Result<(RpRead, Buffer)> {
        if OpScope::current().is_some() {
            return self.inner.read(range).await;
        }
        let verb = read_verb(&range);
        let slot = self.slot.get_or_init(|| {
            let s = Arc::new(ReadSlot {
                group: Mutex::default(),
                obs: self.obs.clone(),
            });
            self.obs
                .linker
                .readers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .add(&s);
            s
        });
        let rkey = range_key(&range);
        // What ends here completes once the group's lock is released.
        let mut given_up = Vec::new();
        if self.obs.linker.enabled() {
            self.obs.linker.expire(&self.obs.recorder);
        }
        let (flushed, scope, retry) = {
            let mut g = slot.group.lock().unwrap_or_else(|e| e.into_inner());
            let recent = |x: &ReadGroup| {
                x.active > 0
                    || x.retry_pending()
                    || x.last_end.is_some_and(|t| t.elapsed() <= READ_COALESCE_IDLE)
            };
            // The retry layer's next attempt of a failed read: the same call, not another one.
            // While it is pending, another chunk is still the same read.
            let retried = g
                .all()
                .find(|x| x.is_retry(rkey))
                .map(|x| x.st.scope.id);
            // Of two reads at once, the one it goes on with.
            let follows = |x: &&mut ReadGroup| recent(x) && x.follows(rkey) && x.takes(rkey);
            let joins = retried
                .or_else(|| g.all().find(follows).map(|x| x.st.scope.id))
                .or_else(|| {
                    g.open
                        .as_ref()
                        .filter(|x| {
                            let goes_on =
                                x.active > 0 || x.retry_pending() || x.goes_on_with(rkey);
                            // Asked for while the group was reading, and late to run.
                            let at_once = crate::scope::spawned_at()
                                .is_some_and(|t| x.last_end.is_some_and(|end| t <= end));
                            x.takes(rkey) && (at_once || recent(x) && goes_on)
                        })
                        .map(|x| x.st.scope.id)
                });
            if joins.is_none()
                && let Some(x) = g.open.take()
            {
                g.closed.push(x);
            }
            let flushed = g.take(|x| Some(x.st.scope.id) != joins && !recent(x));
            if let Some(x) = joins.and_then(|id| g.of(id)) {
                x.active += 1;
                x.ranges.push(rkey);
                x.asked_to = x.asked_to.max(range_end(rkey));
                if retried.is_some() {
                    x.retry_mark = None;
                    x.retry_range = None;
                    // The retry of a dropped attempt: the group goes on.
                    x.cancelled = false;
                } else {
                    x.calls += 1;
                    x.st.verb = "read.range";
                }
                (flushed, Some(x.st.scope.clone()), retried.is_some())
            } else if let Some(st) = Unit::or(self.unit.as_ref(), || {
                if self.obs.linker.enabled() {
                    given_up = self.obs.linker.take_not_retried(key());
                }
                self.obs.begin(verb, &self.path)
            }) {
                // Its unit ends when the application has the bytes, which is before a task of
                // OpenDAL's lets go of the reader: the read counts in the unit all the same.
                if let Some(u) = st.scope.with(|d| d.unit.clone()) {
                    u.flush_at_end(Arc::<ReadSlot>::downgrade(slot));
                }
                let sc = st.scope.clone();
                g.open = Some(ReadGroup {
                    st,
                    active: 1,
                    calls: 1,
                    last_end: None,
                    error: None,
                    cancelled: false,
                    retry_mark: None,
                    retry_range: None,
                    ranges: vec![rkey],
                    asked_to: range_end(rkey),
                });
                (flushed, Some(sc), false)
            } else {
                (flushed, None, false)
            }
        };
        self.obs.complete_parked(given_up);
        for prev in flushed {
            prev.finish(&self.obs);
        }
        if !retry && let Some(s) = &scope {
            note_range(&self.obs, s, &range);
        }
        let mut active = scope.as_ref().map(|s| ActiveRead {
            slot,
            op: s.id,
            range: rkey,
            returned: false,
        });
        let r = match &scope {
            Some(s) => s.run(self.inner.read(range)).await,
            None => self.inner.read(range).await,
        };
        let end = Instant::now();
        if let (Some(s), Ok((_, b))) = (&scope, &r) {
            note_returned(&self.obs, s, &range, b.len() as u64);
        }
        if let Some(a) = active.as_mut() {
            a.returned = true;
        }
        let mut given_up = Vec::new();
        {
            let mut g = slot.group.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(x) = scope.as_ref().and_then(|s| g.of(s.id)) {
                x.active = x.active.saturating_sub(1);
                x.last_end = Some(end);
                match &r {
                    Ok((_, b)) => {
                        x.st.read += b.len() as u64;
                        // Only the retry of the failed call makes the read a success; another
                        // chunk that succeeds leaves the failure (9.7 T5).
                        if retry {
                            x.error = None;
                        }
                    }
                    Err(e) => {
                        x.forget(rkey);
                        // Whatever the call count: 9.3.4 linked only the failures of a group's
                        // later calls, so a first read that failed and was retried after a
                        // backoff became two operations, one of them failed.
                        given_up = self.obs.hold_failed_call(&x.st, e);
                        if e.is_temporary() && self.obs.linker.enabled() {
                            x.mark_retry(rkey);
                        }
                        x.error = Some(Error::new(e.kind(), e.message().to_owned()));
                        if e.is_temporary()
                            && let Some(err) = x.error.take()
                        {
                            x.error = Some(err.set_temporary());
                        }
                    }
                }
            }
        }
        self.obs.complete_parked(given_up);
        r
    }
}

impl Drop for OpReader {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.get() {
            slot.flush_idle(true);
        }
    }
}

/// The body of an opened read: the operation ends with the stream (its end, an error, or the
/// stream dropped part-way).
pub struct OpStream {
    inner: Option<Box<dyn oio::ReadStreamDyn>>,
    obs: Observer,
    st: Option<OpState>,
    /// A `read` is in flight (set until it returns): dropped then, the read was cut.
    in_call: bool,
}

impl oio::ReadStream for OpStream {
    async fn read(&mut self) -> Result<Buffer> {
        let Some(inner) = self.inner.as_mut() else {
            return Ok(Buffer::new());
        };
        // Keep the operation scope active while reading so mid-stream retries link here.
        self.in_call = true;
        let r = in_scope(&self.st, inner.read_dyn()).await;
        self.in_call = false;
        match &r {
            Ok(b) if b.is_empty() => {
                drop(self.inner.take());
                if let Some(st) = self.st.take() {
                    self.obs.finish(st, None);
                }
            }
            Ok(b) => {
                if let Some(st) = self.st.as_mut() {
                    st.read += b.len() as u64;
                }
            }
            Err(e) => {
                // The operation ends here; the stream stays, to answer whoever reads it again as
                // it would without the layer (dropped, it said the object had ended).
                if let Some(st) = self.st.take() {
                    self.obs.finish(st, Some(e));
                }
            }
        }
        r
    }
}

impl Drop for OpStream {
    fn drop(&mut self) {
        // Drop the inner body stream inside `OpScope` BEFORE closing it so `TimedResponseBody::drop`
        // records its `aborted` `RequestRecord` onto this operation instead of orphaning it.
        if let Some(inner) = self.inner.take() {
            in_sync_scope(&self.st, || drop(inner));
        }
        // Dropped between reads, the application stopped reading (not a failure); inside one,
        // the read was cut (9.6: it read as a success). A cut read is parked while retries are
        // linked: a `TimeoutLayer` beneath `RetryLayer` cuts it, and the retry reopens the same
        // read (9.7 T4: it was a second operation, the first `cancelled`).
        if let Some(st) = self.st.take() {
            if !self.in_call {
                complete(&self.obs.recorder, st, Instant::now(), None);
            } else if self.obs.linker.enabled() {
                self.obs.park(st, Instant::now(), "cancelled".into());
            } else {
                complete(&self.obs.recorder, st, Instant::now(), Some("cancelled".into()));
            }
        }
    }
}

pub struct OpWriter {
    inner: Option<oio::Writer>,
    obs: Observer,
    st: Option<OpState>,
    error: Option<String>,
    closed: bool,
}

impl OpWriter {
    fn note<T>(&mut self, r: &Result<T>) {
        match (r, &self.st) {
            (Ok(_), _) => self.error = None,
            (Err(e), Some(st)) => {
                self.error = Some(class_of(&st.scope, e));
                self.obs.failed_call(st, e);
            }
            (Err(_), None) => {}
        }
    }
}

impl oio::Write for OpWriter {
    async fn write(&mut self, bs: Buffer) -> Result<()> {
        let n = bs.len() as u64;
        let inner = self.inner.as_mut().ok_or_else(|| ended("writer"))?;
        let r = call_in(&self.obs, &self.st, inner.write(bs)).await;
        if let (Ok(()), Some(st)) = (&r, self.st.as_mut()) {
            st.written += n;
        }
        self.note(&r);
        r
    }

    #[cfg(not(feature = "opendal-0-58"))]
    async fn copy_from(&mut self, path: &str, args: OpRead, range: BytesRange) -> Result<()> {
        let n = range.size().unwrap_or(0);
        if let Some(st) = &self.st {
            st.scope.add_key(path);
        }
        let inner = self.inner.as_mut().ok_or_else(|| ended("writer"))?;
        let r = call_in(&self.obs, &self.st, inner.copy_from(path, args, range)).await;
        if let (Ok(()), Some(st)) = (&r, self.st.as_mut()) {
            st.written += n;
        }
        self.note(&r);
        r
    }

    async fn close(&mut self) -> Result<Metadata> {
        let inner = self.inner.as_mut().ok_or_else(|| ended("writer"))?;
        let r = call_in(&self.obs, &self.st, inner.close()).await;
        self.note(&r);
        if r.is_ok() {
            self.closed = true;
            drop(self.inner.take());
            end_multi(&self.obs, &mut self.st, None);
        }
        r
    }

    async fn abort(&mut self) -> Result<()> {
        let inner = self.inner.as_mut().ok_or_else(|| ended("writer"))?;
        let r = call_in(&self.obs, &self.st, inner.abort()).await;
        self.closed = true;
        drop(self.inner.take());
        let error = self.error.take().or_else(|| Some("aborted".into()));
        end_multi(&self.obs, &mut self.st, error);
        r
    }
}

impl Drop for OpWriter {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            in_sync_scope(&self.st, || drop(inner));
        }
        let error = self.error.take().or_else(|| Some("cancelled".into()));
        end_multi(&self.obs, &mut self.st, error.filter(|_| !self.closed));
    }
}

pub struct OpLister {
    inner: Option<oio::Lister>,
    obs: Observer,
    st: Option<OpState>,
    error: Option<String>,
    /// A `next` is in flight (set until it returns): dropped then, the call was cut.
    in_call: bool,
}

impl oio::List for OpLister {
    async fn next(&mut self) -> Result<Option<oio::Entry>> {
        let Some(inner) = self.inner.as_mut() else {
            return Ok(None);
        };
        self.in_call = true;
        let r = call_in(&self.obs, &self.st, inner.next()).await;
        self.in_call = false;
        match (&r, &self.st) {
            (Ok(Some(_)), _) => self.error = None,
            (Ok(None), _) => {
                self.error = None;
                drop(self.inner.take());
                end_multi(&self.obs, &mut self.st, None);
            }
            (Err(e), Some(st)) => {
                self.error = Some(class_of(&st.scope, e));
                self.obs.failed_call(st, e);
            }
            (Err(_), None) => {}
        }
        r
    }
}

impl Drop for OpLister {
    fn drop(&mut self) {
        // Dropped between pages: the application stopped listing (not a failure); inside a
        // `next`, the call was cut (9.6: it read as a success).
        if let Some(inner) = self.inner.take() {
            in_sync_scope(&self.st, || drop(inner));
        }
        let cut = self.in_call.then(|| "cancelled".to_owned());
        let error = self.error.take().or(cut);
        end_multi(&self.obs, &mut self.st, error);
    }
}

/// A batch delete: one operation from the first path queued until the deleter is closed.
pub struct OpDeleter {
    inner: Option<oio::Deleter>,
    obs: Observer,
    st: Option<OpState>,
    started: bool,
    error: Option<String>,
}

impl OpDeleter {
    fn note<T>(&mut self, r: &Result<T>) {
        match (r, &self.st) {
            (Ok(_), _) => self.error = None,
            (Err(e), Some(st)) => {
                self.error = Some(class_of(&st.scope, e));
                self.obs.failed_call(st, e);
            }
            (Err(_), None) => {}
        }
    }
}

impl oio::Delete for OpDeleter {
    async fn delete(&mut self, path: &str, args: OpDelete) -> Result<()> {
        if !self.started {
            self.started = true;
            if OpScope::current().is_none() {
                self.st = self.obs.start("delete", path);
            }
        }
        if let Some(st) = &self.st {
            st.scope.add_key(path);
        }
        let inner = self.inner.as_mut().ok_or_else(|| ended("deleter"))?;
        let r = call_in(&self.obs, &self.st, inner.delete(path, args)).await;
        self.note(&r);
        r
    }

    async fn close(&mut self) -> Result<()> {
        let inner = self.inner.as_mut().ok_or_else(|| ended("deleter"))?;
        let r = call_in(&self.obs, &self.st, inner.close()).await;
        self.note(&r);
        if r.is_ok() {
            drop(self.inner.take());
            end_multi(&self.obs, &mut self.st, None);
        }
        r
    }
}

impl Drop for OpDeleter {
    /// Dropped before `close`: the deletes it queued were never sent, so the operation did not
    /// complete, as for a writer (9.6: it read as a success). `close` ends it otherwise.
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            in_sync_scope(&self.st, || drop(inner));
        }
        let error = self.error.take().or_else(|| Some("cancelled".into()));
        end_multi(&self.obs, &mut self.st, error);
    }
}

pub struct OpCopier {
    inner: Option<oio::Copier>,
    obs: Observer,
    st: Option<OpState>,
    error: Option<String>,
}

impl OpCopier {
    fn note<T>(&mut self, r: &Result<T>) {
        match (r, &self.st) {
            (Ok(_), _) => self.error = None,
            (Err(e), Some(st)) => {
                self.error = Some(class_of(&st.scope, e));
                self.obs.failed_call(st, e);
            }
            (Err(_), None) => {}
        }
    }
}

impl oio::Copy for OpCopier {
    async fn next(&mut self) -> Result<Option<usize>> {
        let inner = self.inner.as_mut().ok_or_else(|| ended("copier"))?;
        let r = call_in(&self.obs, &self.st, inner.next()).await;
        if let (Ok(Some(n)), Some(st)) = (&r, self.st.as_mut()) {
            st.written += *n as u64;
        }
        self.note(&r);
        r
    }

    async fn close(&mut self) -> Result<Metadata> {
        let inner = self.inner.as_mut().ok_or_else(|| ended("copier"))?;
        let r = call_in(&self.obs, &self.st, inner.close()).await;
        self.note(&r);
        if r.is_ok() {
            drop(self.inner.take());
            end_multi(&self.obs, &mut self.st, None);
        }
        r
    }

    async fn abort(&mut self) -> Result<()> {
        let inner = self.inner.as_mut().ok_or_else(|| ended("copier"))?;
        let r = call_in(&self.obs, &self.st, inner.abort()).await;
        drop(self.inner.take());
        let error = self.error.take().or_else(|| Some("aborted".into()));
        end_multi(&self.obs, &mut self.st, error);
        r
    }
}

impl Drop for OpCopier {
    /// Dropped before `close` or `abort`: the copy did not complete, as for a writer (9.6: it
    /// read as a success).
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            in_sync_scope(&self.st, || drop(inner));
        }
        let error = self.error.take().or_else(|| Some("cancelled".into()));
        end_multi(&self.obs, &mut self.st, error);
    }
}

/// Objects joined into one: from the composer's making until it is closed.
#[cfg(not(feature = "opendal-0-58"))]
pub struct OpComposer {
    inner: Option<oio::Composer>,
    obs: Observer,
    st: Option<OpState>,
    error: Option<String>,
}

#[cfg(not(feature = "opendal-0-58"))]
impl OpComposer {
    fn note<T>(&mut self, r: &Result<T>) {
        match (r, &self.st) {
            (Ok(_), _) => self.error = None,
            (Err(e), Some(st)) => {
                self.error = Some(class_of(&st.scope, e));
                self.obs.failed_call(st, e);
            }
            (Err(_), None) => {}
        }
    }
}

#[cfg(not(feature = "opendal-0-58"))]
impl oio::Compose for OpComposer {
    async fn compose(&mut self, path: &str, args: OpRead) -> Result<()> {
        if let Some(st) = &self.st {
            st.scope.add_key(path);
        }
        let inner = self.inner.as_mut().ok_or_else(|| ended("composer"))?;
        let r = call_in(&self.obs, &self.st, inner.compose(path, args)).await;
        self.note(&r);
        r
    }

    async fn close(&mut self) -> Result<Metadata> {
        let inner = self.inner.as_mut().ok_or_else(|| ended("composer"))?;
        let r = call_in(&self.obs, &self.st, inner.close()).await;
        self.note(&r);
        if r.is_ok() {
            drop(self.inner.take());
            end_multi(&self.obs, &mut self.st, None);
        }
        r
    }
}

#[cfg(not(feature = "opendal-0-58"))]
impl Drop for OpComposer {
    /// Dropped before `close`: the objects were not joined, as for a copier.
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            in_sync_scope(&self.st, || drop(inner));
        }
        let error = self.error.take().or_else(|| Some("cancelled".into()));
        end_multi(&self.obs, &mut self.st, error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_never_recorded_in_full() {
        let k = private_key("logs/2026/11/secret-customer.parquet");
        assert!(k.starts_with("logs/#"), "{k}");
        assert!(!k.contains("secret"), "{k}");
        assert_eq!(k.len(), "logs/#".len() + 12);
        // Stable, and distinct keys stay distinct.
        assert_eq!(k, private_key("logs/2026/11/secret-customer.parquet"));
        assert_ne!(k, private_key("logs/2026/11/other.parquet"));
        // A flat key keeps no clear text; a long first segment is truncated.
        assert!(private_key("flat-secret").starts_with('#'));
        let long = private_key(&format!("{}/x", "a".repeat(100)));
        assert_eq!(long.split('/').next().unwrap().len(), 32);
        assert_eq!(private_key(""), "");
    }

    fn linked() -> (Arc<Recorder>, Observer, RetryNotify) {
        let rec = Recorder::always_on(100);
        let linker = Arc::new(Linker::default());
        let notify = RetryNotify::new(rec.clone(), linker.clone());
        let obs = Observer {
            recorder: rec.clone(),
            linker,
        };
        (rec, obs, notify)
    }

    fn slow_down() -> Error {
        Error::new(ErrorKind::RateLimited, "slow down").set_temporary()
    }

    /// T5: a read dropped before it returns (a timeout) completes its operation, as
    /// cancelled. 9.3.3 never decremented the group's count of reads in flight, and the
    /// operation stayed live and in flight for good.
    #[tokio::test]
    async fn a_dropped_read_completes_as_cancelled() {
        struct Hang;
        impl oio::Read for Hang {
            async fn open(&self, _: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
                futures::future::pending().await
            }
            async fn read(&self, _: BytesRange) -> Result<(RpRead, Buffer)> {
                futures::future::pending().await
            }
        }
        let (rec, obs, _) = linked();
        let reader = OpReader {
            inner: Box::new(Hang),
            obs: obs.clone(),
            path: "a/b".into(),
            slot: std::sync::OnceLock::new(),
            unit: Unit::current(),
        };
        let cut = tokio::time::timeout(
            std::time::Duration::from_millis(20),
            oio::Read::read(&reader, BytesRange::new(0, Some(10))),
        )
        .await;
        assert!(cut.is_err(), "the read hangs");
        drop(reader);
        // Parked while a retry may follow; a snapshot (`Handle::snapshot`) flushes it.
        obs.linker.flush(&rec);
        let s = rec.snapshot();
        assert_eq!(s.summary.ops, 1, "{:?}", s.summary);
        assert_eq!(s.summary.failed_ops, 1);
        assert_eq!(s.resilience.error_classes.get("cancelled"), Some(&1));
        assert_eq!(s.summary.inflight_ops, 0);
    }

    /// 9.5 C3: an attempt that a timeout beneath `RetryLayer` drops, then retried, is one
    /// operation with one retry; dropped and never retried, it is one `cancelled` failure.
    #[tokio::test]
    async fn an_attempt_cut_beneath_a_retry_is_the_same_operation() {
        let (rec, obs, notify) = linked();
        let g = OpGuard::new(&obs, "stat", "a/b");
        let cut = tokio::time::timeout(
            std::time::Duration::from_millis(5),
            in_scope(&g.st, futures::future::pending::<()>()),
        )
        .await;
        assert!(cut.is_err());
        drop(g);
        let timeout = Error::new(ErrorKind::Unexpected, "operation timeout").set_temporary();
        notify.retrying(&timeout, std::time::Duration::from_millis(1));
        OpGuard::new(&obs, "stat", "a/b").finish(None);
        obs.linker.flush(&rec);
        let s = rec.snapshot();
        assert_eq!(s.summary.ops, 1, "{:?}", s.summary);
        assert_eq!(s.summary.failed_ops, 0);
        assert_eq!(s.resilience.retries, 1);
        assert_eq!(s.resilience.error_classes.get("cancelled"), None);
        assert_eq!(s.verbs[0].retries, 1);

        let (rec, obs, _) = linked();
        drop(OpGuard::new(&obs, "stat", "a/b"));
        obs.linker.flush(&rec);
        let s = rec.snapshot();
        assert_eq!(s.summary.ops, 1);
        assert_eq!(s.resilience.error_classes.get("cancelled"), Some(&1));
    }

    /// 9.6: a read attempt that a timeout beneath `RetryLayer` drops, then retried, is one
    /// operation that succeeded, whether the retry comes after a backoff longer than
    /// `READ_COALESCE_IDLE` or at once.
    #[tokio::test]
    async fn a_read_attempt_cut_beneath_a_retry_is_the_same_read() {
        struct HangOnce(std::sync::atomic::AtomicUsize);
        impl oio::Read for HangOnce {
            async fn open(&self, _: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
                Err(Error::new(ErrorKind::Unsupported, "no streams"))
            }
            async fn read(&self, _: BytesRange) -> Result<(RpRead, Buffer)> {
                if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                    futures::future::pending().await
                } else {
                    Ok((RpRead::default(), Buffer::from(vec![0u8; 10])))
                }
            }
        }
        for backoff_ms in [30u64, 0] {
            let (rec, obs, notify) = linked();
            let reader = OpReader {
                inner: Box::new(HangOnce(Default::default())),
                obs: obs.clone(),
                path: "a/b".into(),
                slot: std::sync::OnceLock::new(),
                unit: Unit::current(),
            };
            let cut = tokio::time::timeout(
                std::time::Duration::from_millis(5),
                oio::Read::read(&reader, BytesRange::new(0, None)),
            )
            .await;
            assert!(cut.is_err());
            let timeout = Error::new(ErrorKind::Unexpected, "operation timeout").set_temporary();
            notify.retrying(&timeout, std::time::Duration::from_millis(backoff_ms));
            tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
            assert!(oio::Read::read(&reader, BytesRange::new(0, None)).await.is_ok());
            drop(reader);
            obs.linker.flush(&rec);
            let s = rec.snapshot();
            assert_eq!(s.summary.ops, 1, "backoff {backoff_ms} ms: {:?}", s.summary);
            assert_eq!(s.summary.failed_ops, 0, "backoff {backoff_ms} ms");
            assert_eq!(s.resilience.retries, 1);
            assert_eq!(s.resilience.error_classes.get("cancelled"), None);
        }
    }

    /// 9.7: a second `close` (or a call after `abort`) returns OpenDAL's error; it panicked.
    #[tokio::test]
    async fn a_call_after_close_is_an_error_not_a_panic() {
        struct Sink;
        impl oio::Write for Sink {
            async fn write(&mut self, _: Buffer) -> Result<()> {
                Ok(())
            }
            async fn close(&mut self) -> Result<Metadata> {
                #[cfg(feature = "opendal-0-58")]
                return Ok(Metadata::new(EntryMode::FILE));
                #[cfg(not(feature = "opendal-0-58"))]
                Ok(MetadataBuilder::file(0).build())
            }
            async fn abort(&mut self) -> Result<()> {
                Ok(())
            }
        }
        let (_, obs, _) = linked();
        let mut w = OpWriter {
            inner: Some(Box::new(Sink)),
            obs: obs.clone(),
            st: obs.start("write", "a/b"),
            error: None,
            closed: false,
        };
        assert!(oio::Write::close(&mut w).await.is_ok());
        let e = oio::Write::close(&mut w).await.unwrap_err();
        assert!(e.to_string().contains("writer has been closed or aborted"), "{e}");
        assert!(oio::Write::write(&mut w, Buffer::new()).await.is_err());
        struct Queue;
        impl oio::Delete for Queue {
            async fn delete(&mut self, _: &str, _: OpDelete) -> Result<()> {
                Ok(())
            }
            async fn close(&mut self) -> Result<()> {
                Ok(())
            }
        }
        let mut d = OpDeleter {
            inner: Some(Box::new(Queue)),
            obs: obs.clone(),
            st: None,
            started: false,
            error: None,
        };
        assert!(oio::Delete::close(&mut d).await.is_ok());
        assert!(oio::Delete::close(&mut d).await.is_err());
    }

    /// 9.6: a call whose retry never comes (the caller dropped the operation during the
    /// backoff) completes at the next snapshot once its backoff is long past, not 10 minutes on.
    #[test]
    fn a_retry_abandoned_during_its_backoff_completes_when_its_backoff_is_long_past() {
        let (rec, obs, notify) = linked();
        let st = obs.start("stat", "a/b").unwrap();
        obs.finish(st, Some(&slow_down()));
        notify.retrying(&slow_down(), std::time::Duration::from_millis(10));
        obs.linker.flush(&rec);
        assert_eq!(rec.snapshot().summary.ops, 0, "its retry is still due");
        for calls in obs.linker.parked().values_mut() {
            for p in calls {
                p.due = p.due.map(|d| d - NOT_RETRIED - std::time::Duration::from_millis(100));
            }
        }
        obs.linker.flush(&rec);
        let s = rec.snapshot();
        assert_eq!((s.summary.ops, s.summary.failed_ops), (1, 1));
    }

    /// 9.7 T3: a retry that waits past its backoff for a permit (`ConcurrentLimitLayer` beneath
    /// `RetryLayer`, above the trace layer) while other operations hold the permits is still
    /// the same operation (it was completed as failed at `due + 1 s`, and the retry was a
    /// second operation). With nothing else in flight, nothing holds a permit, and an
    /// abandoned retry completes as before.
    #[test]
    fn a_retry_waiting_for_a_permit_others_hold_is_the_same_operation() {
        let (rec, obs, notify) = linked();
        let holder = obs.start("read.full", "c/d").unwrap();
        let st = obs.start("stat", "a/b").unwrap();
        obs.finish(st, Some(&slow_down()));
        notify.retrying(&slow_down(), std::time::Duration::from_millis(10));
        for calls in obs.linker.parked().values_mut() {
            for p in calls {
                p.due = p.due.map(|d| d - NOT_RETRIED - std::time::Duration::from_millis(100));
            }
        }
        obs.linker.flush(&rec);
        assert_eq!(rec.snapshot().summary.ops, 0, "its retry waits for a permit");
        let st = obs.start("stat", "a/b").unwrap();
        obs.finish(st, None);
        obs.finish(holder, None);
        let s = rec.snapshot();
        assert_eq!((s.summary.ops, s.summary.failed_ops), (2, 0), "{:?}", s.summary);
        assert_eq!(s.resilience.retries, 1);
    }

    /// 9.7 T5: a coalesced read whose chunk failed keeps that failure: a sibling dropped
    /// afterwards (OpenDAL drops the rest of a `concurrent(n)` read) does not make it
    /// `cancelled`, and a sibling's success does not make it a success (only a retry of the
    /// failed call does).
    #[tokio::test]
    async fn a_coalesced_read_keeps_its_chunks_failure() {
        struct Mixed;
        impl oio::Read for Mixed {
            async fn open(&self, _: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
                Err(Error::new(ErrorKind::Unsupported, "no streams"))
            }
            async fn read(&self, range: BytesRange) -> Result<(RpRead, Buffer)> {
                match range.offset() {
                    0 => Err(Error::new(ErrorKind::PermissionDenied, "denied")),
                    10 => futures::future::pending().await,
                    _ => {
                        // In flight while the other fails.
                        tokio::task::yield_now().await;
                        Ok((RpRead::default(), Buffer::from(vec![0u8; 10])))
                    }
                }
            }
        }
        for sibling in [10u64, 20] {
            let (rec, obs, _) = linked();
            let reader = OpReader {
                inner: Box::new(Mixed),
                obs: obs.clone(),
                path: "a/b".into(),
                slot: std::sync::OnceLock::new(),
                unit: Unit::current(),
            };
            let mut other = Box::pin(oio::Read::read(&reader, BytesRange::new(sibling, Some(10))));
            // Started (in flight) before the failure, as OpenDAL's concurrent chunks are.
            let first = futures::poll!(other.as_mut());
            let failed = oio::Read::read(&reader, BytesRange::new(0, Some(10)));
            assert!(failed.await.is_err());
            // The hanging sibling is dropped; the succeeding one has returned.
            if first.is_pending() {
                let _ =
                    tokio::time::timeout(std::time::Duration::from_millis(5), &mut other).await;
            }
            drop(other);
            drop(reader);
            obs.linker.flush(&rec);
            let s = rec.snapshot();
            assert_eq!(
                (s.summary.ops, s.summary.failed_ops),
                (1, 1),
                "sibling at {sibling}: {:?}",
                s.summary
            );
            assert_eq!(
                s.resilience.error_classes.get("permission_denied"),
                Some(&1),
                "sibling at {sibling}: {:?}",
                s.resilience.error_classes
            );
        }
    }

    /// #76 review: a range to the object's end is as long as what it returned, also when it is
    /// read twice at once (two operations since 1.6.1).
    #[tokio::test]
    async fn a_recorded_read_to_the_end_keeps_its_length() {
        struct Thousand;
        impl oio::Read for Thousand {
            async fn open(&self, _: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
                Err(Error::new(ErrorKind::Unsupported, "no streams"))
            }
            async fn read(&self, range: BytesRange) -> Result<(RpRead, Buffer)> {
                let len = 1000 - range.offset() as usize;
                Ok((RpRead::default(), Buffer::from(vec![0u8; len])))
            }
        }
        let (rec, obs, _) = linked();
        rec.record_workload(10);
        let reader = OpReader {
            inner: Box::new(Thousand),
            obs: obs.clone(),
            path: "a/b".into(),
            slot: std::sync::OnceLock::new(),
            unit: Unit::current(),
        };
        let rest = BytesRange::new(100, None);
        let (a, b) = tokio::join!(
            oio::Read::read(&reader, rest),
            oio::Read::read(&reader, rest)
        );
        a.unwrap();
        b.unwrap();
        drop(reader);
        let log = rec.workload().unwrap().log(u64::MAX, &[]);
        assert_eq!(log.ops.len(), 2);
        for op in &log.ops {
            assert_eq!(op.bytes, 900);
            assert_eq!(op.ranges, [(Some(100), Some(900))]);
        }
    }

    /// 9.8 T4: a chunk that starts while a failed chunk backs off is not that chunk's retry
    /// (the retry layer retries the same range): its success does not make the read one.
    #[tokio::test]
    async fn a_new_chunk_during_a_retry_backoff_is_not_the_retry() {
        struct Flaky;
        impl oio::Read for Flaky {
            async fn open(&self, _: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
                Err(Error::new(ErrorKind::Unsupported, "no streams"))
            }
            async fn read(&self, range: BytesRange) -> Result<(RpRead, Buffer)> {
                match range.offset() {
                    0 => Err(slow_down()),
                    _ => Ok((RpRead::default(), Buffer::from(vec![0u8; 10]))),
                }
            }
        }
        let (rec, obs, notify) = linked();
        let reader = OpReader {
            inner: Box::new(Flaky),
            obs: obs.clone(),
            path: "a/b".into(),
            slot: std::sync::OnceLock::new(),
            unit: Unit::current(),
        };
        assert!(
            oio::Read::read(&reader, BytesRange::new(0, Some(10)))
                .await
                .is_err()
        );
        notify.retrying(&slow_down(), std::time::Duration::from_millis(50));
        tokio::time::sleep(READ_COALESCE_IDLE * 2).await;
        // Another chunk, during the backoff; the caller then gives up on the failed one.
        assert!(
            oio::Read::read(&reader, BytesRange::new(20, Some(10)))
                .await
                .is_ok()
        );
        drop(reader);
        obs.linker.flush(&rec);
        let s = rec.snapshot();
        assert_eq!((s.summary.ops, s.summary.failed_ops), (1, 1), "{:?}", s.summary);
        let verbs: Vec<&str> = s.verbs.iter().map(|v| v.verb.as_str()).collect();
        assert_eq!(verbs, ["read.range"], "two calls of a chunked read");
    }

    /// 9.7 T4: a stream read that a timeout beneath `RetryLayer` cuts, then reopened by the
    /// retry, is one operation with one retry (it was two: the first `cancelled`).
    #[tokio::test]
    async fn a_stream_read_cut_beneath_a_retry_is_the_same_read() {
        struct HangThenEnd(bool);
        impl oio::ReadStream for HangThenEnd {
            async fn read(&mut self) -> Result<Buffer> {
                if self.0 {
                    futures::future::pending().await
                } else {
                    Ok(Buffer::new())
                }
            }
        }
        struct Opens(std::sync::atomic::AtomicUsize);
        impl oio::Read for Opens {
            async fn open(&self, _: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
                let first = self.0.fetch_add(1, Ordering::Relaxed) == 0;
                Ok((RpRead::default(), Box::new(HangThenEnd(first))))
            }
            async fn read(&self, _: BytesRange) -> Result<(RpRead, Buffer)> {
                Err(Error::new(ErrorKind::Unsupported, "no reads"))
            }
        }
        let (rec, obs, notify) = linked();
        let reader = OpReader {
            inner: Box::new(Opens(Default::default())),
            obs: obs.clone(),
            path: "a/b".into(),
            slot: std::sync::OnceLock::new(),
            unit: Unit::current(),
        };
        let (_, mut stream) = oio::Read::open(&reader, BytesRange::new(0, None)).await.unwrap();
        let cut = tokio::time::timeout(
            std::time::Duration::from_millis(5),
            oio::ReadStreamDyn::read_dyn(&mut *stream),
        )
        .await;
        assert!(cut.is_err());
        drop(stream);
        let timeout = Error::new(ErrorKind::Unexpected, "io operation timeout").set_temporary();
        notify.retrying(&timeout, std::time::Duration::from_millis(1));
        let (_, mut stream) = oio::Read::open(&reader, BytesRange::new(0, None)).await.unwrap();
        assert!(oio::ReadStreamDyn::read_dyn(&mut *stream).await.unwrap().is_empty());
        drop(stream);
        drop(reader);
        obs.linker.flush(&rec);
        let s = rec.snapshot();
        assert_eq!((s.summary.ops, s.summary.failed_ops), (1, 0), "{:?}", s.summary);
        assert_eq!(s.resilience.retries, 1);
        assert_eq!(s.resilience.error_classes.get("cancelled"), None);
    }

    /// 9.7 T4: a lister `next` cut beneath `RetryLayer`, then retried on the same lister, is
    /// one operation with its retry.
    #[tokio::test]
    async fn a_listing_cut_beneath_a_retry_is_one_operation() {
        struct HangOnce(bool);
        impl oio::List for HangOnce {
            async fn next(&mut self) -> Result<Option<oio::Entry>> {
                if std::mem::take(&mut self.0) {
                    futures::future::pending().await
                } else {
                    Ok(None)
                }
            }
        }
        let (rec, obs, notify) = linked();
        let mut l = OpLister {
            inner: Some(Box::new(HangOnce(true))),
            obs: obs.clone(),
            st: obs.start("list", "a/"),
            error: None,
            in_call: false,
        };
        let cut = tokio::time::timeout(
            std::time::Duration::from_millis(5),
            oio::List::next(&mut l),
        )
        .await;
        assert!(cut.is_err());
        let timeout = Error::new(ErrorKind::Unexpected, "io operation timeout").set_temporary();
        notify.retrying(&timeout, std::time::Duration::from_millis(1));
        assert!(oio::List::next(&mut l).await.unwrap().is_none());
        drop(l);
        obs.linker.flush(&rec);
        let s = rec.snapshot();
        assert_eq!((s.summary.ops, s.summary.failed_ops), (1, 0), "{:?}", s.summary);
        assert_eq!(s.resilience.retries, 1);
        let list = s.verbs.iter().find(|v| v.verb == "list");
        assert_eq!(list.map(|v| v.retries), Some(1), "{:?}", s.verbs);
    }

    /// 9.6: a stream dropped inside a `read` was cut; dropped between reads, the application
    /// stopped reading. A deleter dropped before `close` never sent its deletes.
    #[tokio::test]
    async fn a_call_cut_part_way_is_cancelled_and_a_stop_between_calls_is_not() {
        struct Chunks;
        impl oio::ReadStream for Chunks {
            async fn read(&mut self) -> Result<Buffer> {
                Ok(Buffer::from(vec![0u8; 4]))
            }
        }
        struct Hang;
        impl oio::ReadStream for Hang {
            async fn read(&mut self) -> Result<Buffer> {
                futures::future::pending().await
            }
        }
        let stream = |obs: &Observer, inner: Box<dyn oio::ReadStreamDyn>| OpStream {
            inner: Some(inner),
            obs: obs.clone(),
            st: obs.start("read.full", "a/b"),
            in_call: false,
        };
        // Stopped between reads: a success.
        let (rec, obs, _) = linked();
        let mut s = stream(&obs, Box::new(Chunks));
        assert!(oio::ReadStream::read(&mut s).await.is_ok());
        drop(s);
        let snap = rec.snapshot();
        assert_eq!((snap.summary.ops, snap.summary.failed_ops), (1, 0));
        // Cut inside a read: cancelled.
        let (rec, obs, _) = linked();
        let mut s = stream(&obs, Box::new(Hang));
        let cut = tokio::time::timeout(
            std::time::Duration::from_millis(5),
            oio::ReadStream::read(&mut s),
        )
        .await;
        assert!(cut.is_err());
        drop(s);
        // Parked while a retry may follow; with none, it completes as cancelled.
        obs.linker.flush(&rec);
        let snap = rec.snapshot();
        assert_eq!((snap.summary.ops, snap.summary.failed_ops), (1, 1));
        assert_eq!(snap.resilience.error_classes.get("cancelled"), Some(&1));
        // A deleter dropped before `close`: its deletes never went out.
        struct Queue;
        impl oio::Delete for Queue {
            async fn delete(&mut self, _: &str, _: OpDelete) -> Result<()> {
                Ok(())
            }
            async fn close(&mut self) -> Result<()> {
                Ok(())
            }
        }
        let (rec, obs, _) = linked();
        let mut d = OpDeleter {
            inner: Some(Box::new(Queue)),
            obs: obs.clone(),
            st: None,
            started: false,
            error: None,
        };
        oio::Delete::delete(&mut d, "a/b", OpDelete::default()).await.unwrap();
        drop(d);
        let snap = rec.snapshot();
        assert_eq!((snap.summary.ops, snap.summary.failed_ops), (1, 1));
        assert_eq!(snap.resilience.error_classes.get("cancelled"), Some(&1));
    }

    /// A read whose first attempt fails and is retried after a backoff (OpenDAL's default
    /// starts at 1 s, far past the 5 ms that coalesces a reader's reads) is one operation,
    /// also with a snapshot taken during the backoff. 9.3.4 linked only the failures of a
    /// group's later reads: this was 2 operations, 1 of them failed, and an unscoped retry.
    #[tokio::test]
    async fn a_read_retried_after_its_first_attempt_failed_is_one_operation() {
        struct FailOnce(std::sync::atomic::AtomicUsize);
        impl oio::Read for FailOnce {
            async fn open(&self, _: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
                Err(Error::new(ErrorKind::Unsupported, "no streams"))
            }
            async fn read(&self, _: BytesRange) -> Result<(RpRead, Buffer)> {
                if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                    Err(Error::new(ErrorKind::Unexpected, "reset").set_temporary())
                } else {
                    Ok((RpRead::default(), Buffer::from(vec![0u8; 10])))
                }
            }
        }
        let (rec, obs, notify) = linked();
        let reader = OpReader {
            inner: Box::new(FailOnce(Default::default())),
            obs: obs.clone(),
            path: "a/b".into(),
            slot: std::sync::OnceLock::new(),
            unit: Unit::current(),
        };
        let first = oio::Read::read(&reader, BytesRange::new(0, None)).await;
        assert!(first.is_err());
        notify.retrying(&first.unwrap_err(), std::time::Duration::from_millis(30));
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        // A snapshot during the backoff neither completes nor splits the read.
        obs.linker.flush(&rec);
        assert_eq!(rec.snapshot().summary.ops, 0);
        let second = oio::Read::read(&reader, BytesRange::new(0, None)).await;
        assert!(second.is_ok());
        drop(reader);
        let s = rec.snapshot();
        assert_eq!(s.summary.ops, 1, "{:?}", s.summary);
        assert_eq!(s.summary.failed_ops, 0);
        assert_eq!(s.resilience.retries, 1);
        assert_eq!(s.verbs.len(), 1);
        assert_eq!(s.verbs[0].verb, "read.full", "a retry is no second range");
        assert_eq!(s.verbs[0].retries, 1);

        // Retries exhausted (no notification after the last failure): one failed operation.
        struct Fail;
        impl oio::Read for Fail {
            async fn open(&self, _: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
                Err(Error::new(ErrorKind::Unsupported, "no streams"))
            }
            async fn read(&self, _: BytesRange) -> Result<(RpRead, Buffer)> {
                Err(Error::new(ErrorKind::Unexpected, "reset").set_temporary())
            }
        }
        let (rec, obs, notify) = linked();
        let reader = OpReader {
            inner: Box::new(Fail),
            obs: obs.clone(),
            path: "a/b".into(),
            slot: std::sync::OnceLock::new(),
            unit: Unit::current(),
        };
        let e = oio::Read::read(&reader, BytesRange::new(0, Some(10))).await.unwrap_err();
        notify.retrying(&e, std::time::Duration::from_millis(10));
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        assert!(oio::Read::read(&reader, BytesRange::new(0, Some(10))).await.is_err());
        drop(reader);
        obs.linker.flush(&rec);
        let s = rec.snapshot();
        assert_eq!(s.summary.ops, 1, "{:?}", s.summary);
        assert_eq!(s.summary.failed_ops, 1);
        assert_eq!(s.resilience.retries, 1);
    }

    /// T6: operations that leave a retry scope behind never fill the map. 9.3.3 kept the
    /// scope of every multi-call operation whose last failure was not retried; after 4 096
    /// of them no new scope was held, and a later operation's retry was counted in the
    /// totals but not under its verb.
    #[test]
    fn ended_operations_leave_no_retry_scope_behind() {
        let (rec, obs, notify) = linked();
        // Writers that fail a write temporarily, are not retried, and end.
        for i in 0..5_000 {
            let st = obs.start("write", &format!("w/{i}")).unwrap();
            obs.failed_call(&st, &slow_down());
            end_multi(&obs, &mut Some(st), Some("rate_limited".into()));
        }
        assert_eq!(obs.linker.scopes().len(), 0, "every ended operation's scope left");
        // Scopes left by operations that never end (on other tasks) are evicted oldest first.
        for i in 0..(MAX_PARKED + 10) {
            let st = obs.start("list", &format!("l/{i}")).unwrap();
            obs.linker.hold_scope(Key::Task(fake_task(i)), st.scope.clone());
        }
        assert!(obs.linker.scopes().len() <= MAX_PARKED);
        // A later writer's retry is still linked to it, and counted under its verb.
        let st = obs.start("write", "w/late").unwrap();
        obs.failed_call(&st, &slow_down());
        notify.retrying(&slow_down(), std::time::Duration::from_millis(1));
        end_multi(&obs, &mut Some(st), None);
        let s = rec.snapshot();
        let write = s.verbs.iter().find(|v| v.verb == "write").unwrap();
        assert_eq!(write.retries, 1, "{:?}", s.verbs);
    }

    /// A task id for the tests: ids of tasks spawned and finished.
    fn fake_task(_i: usize) -> tokio::task::Id {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async { tokio::spawn(async { tokio::task::id() }).await.unwrap() })
    }

    /// T4: an exporter sees a failed request as it happens, and a failed call that is not
    /// retried soon after, without a snapshot. 9.3.3 exported requests with their completed
    /// operation, and completed a parked call only at the next call on its own task or at a
    /// snapshot: before one, an exporter saw neither.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_exporter_sees_failures_as_they_happen() {
        #[derive(Default)]
        struct Seen {
            requests: std::sync::atomic::AtomicU64,
            failed: std::sync::atomic::AtomicU64,
        }
        impl crate::Exporter for Seen {
            fn on_request(&self, _: &crate::RequestRecord) {
                self.requests.fetch_add(1, Ordering::Relaxed);
            }
            fn on_op(&self, _: &'static str, _: u64, failed: bool) {
                if failed {
                    self.failed.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        let (rec, obs, _notify) = linked();
        let seen = Arc::new(Seen::default());
        rec.set_exporter(seen.clone());
        let r503 = crate::RequestRecord {
            operation: None,
            api: crate::Api::HeadObject,
            method: "HEAD".into(),
            status: 503,
            protocol: crate::Protocol::Http1,
            reused: true,
            conn_id: 1,
            start_offset_us: 0,
            timing: Default::default(),
            bytes_up: 0,
            bytes_down: 0,
            request_id: None,
            retry_after_ms: None,
            error: None,
            remote: None,
            server: None,
            service_op: None,
            service: None,
            tls: None,
            tcp: None,
            detail: None,
        };
        // A call that fails temporarily on its own task, and is never retried.
        let failing = {
            let obs = obs.clone();
            tokio::spawn(async move {
                let st = obs.start("stat", "a/b").unwrap();
                st.scope.push_request(r503);
                obs.finish(st, Some(&slow_down()));
            })
        };
        failing.await.unwrap();
        assert_eq!(seen.requests.load(Ordering::Relaxed), 1, "the 503 at once");
        assert_eq!(seen.failed.load(Ordering::Relaxed), 0, "parked: a retry may follow");
        // Later, any operation on another task completes it.
        tokio::time::sleep(NOT_RETRIED + std::time::Duration::from_millis(200)).await;
        let other = {
            let obs = obs.clone();
            tokio::spawn(async move {
                let st = obs.start("stat", "a/c").unwrap();
                obs.finish(st, None);
            })
        };
        other.await.unwrap();
        assert_eq!(seen.failed.load(Ordering::Relaxed), 1, "completed without a snapshot");
        // Each request is exported once.
        obs.linker.flush(&rec);
        assert_eq!(seen.requests.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn retried_attempts_are_one_operation() {
        let (rec, obs, notify) = linked();
        // In a task and in `block_on` alike.
        let in_task = {
            let obs = obs.clone();
            let notify = notify.clone();
            tokio::spawn(async move {
                let st = obs.start("stat", "a/b").unwrap();
                obs.finish(st, Some(&slow_down()));
                notify.retrying(&slow_down(), std::time::Duration::from_millis(5));
                let st = obs.start("stat", "a/b").unwrap();
                obs.finish(st, None);
            })
        };
        in_task.await.unwrap();
        let st = obs.start("stat", "a/c").unwrap();
        obs.finish(st, Some(&slow_down()));
        notify.retrying(&slow_down(), std::time::Duration::from_millis(5));
        let st = obs.start("stat", "a/c").unwrap();
        obs.finish(st, None);
        obs.linker.flush(&rec);
        let s = rec.snapshot();
        assert_eq!(s.summary.ops, 2, "two calls, four attempts");
        assert_eq!(s.summary.failed_ops, 0);
        assert_eq!(s.resilience.retries, 2);
        assert!((s.resilience.retry_backoff_ms - 10.0).abs() < 1e-9);
        assert_eq!(s.verbs[0].retries, 2);
    }

    #[tokio::test]
    async fn a_call_not_retried_fails_once() {
        let (rec, obs, notify) = linked();
        let st = obs.start("stat", "a/b").unwrap();
        obs.finish(st, Some(&slow_down()));
        notify.retrying(&slow_down(), std::time::Duration::from_millis(1));
        let st = obs.start("stat", "a/b").unwrap();
        // Retries exhausted: no notification follows.
        obs.finish(st, Some(&slow_down()));
        // Parked until the handle takes a snapshot (or the next call on this task).
        assert_eq!(rec.snapshot().summary.ops, 0);
        obs.linker.flush(&rec);
        let s = rec.snapshot();
        assert_eq!(s.summary.ops, 1);
        assert_eq!(s.summary.failed_ops, 1);
        assert_eq!(s.resilience.retries, 1);
        assert_eq!(s.resilience.error_classes.get("rate_limited"), Some(&1));
        // A persistent failure is never parked.
        let st = obs.start("stat", "a/b").unwrap();
        obs.finish(st, Some(&Error::new(ErrorKind::NotFound, "no")));
        assert_eq!(rec.snapshot().summary.ops, 2);
        // A call marked retrying is resumed only by the same call: another call on the task
        // starts afresh (the first may be waiting out its backoff concurrently), and the
        // abandoned call completes as failed once stale.
        let st = obs.start("stat", "a/b").unwrap();
        obs.finish(st, Some(&slow_down()));
        notify.retrying(&slow_down(), std::time::Duration::from_millis(1));
        let st = obs.start("stat", "a/other").unwrap();
        obs.finish(st, None);
        let s = rec.snapshot();
        assert_eq!(s.summary.ops, 3);
        assert_eq!(s.summary.failed_ops, 2, "the exhausted retry and the not-found");
        for calls in obs.linker.parked().values_mut() {
            for p in calls {
                p.ended -= STALE_RETRY + std::time::Duration::from_secs(1);
            }
        }
        obs.linker.flush(&rec);
        let s = rec.snapshot();
        assert_eq!(s.summary.ops, 4);
        assert_eq!(s.summary.failed_ops, 3, "the exhausted retry, the not-found and the abandoned call");
    }

    /// 1.6.0 completed a call whose retries ran out at the task's next call, after its unit had
    /// been reported: the unit lost the failure, or, without another operation, was not counted.
    #[tokio::test]
    async fn a_unit_whose_last_call_fails_after_its_retries_counts_as_failed() {
        let (rec, obs, notify) = linked();
        for (i, stat_first) in [(0, true), (1, false), (2, false)] {
            let (obs, notify) = (obs.clone(), notify.clone());
            // Each on its own task, as a server handles requests.
            tokio::spawn(crate::label("req", async move {
                if stat_first {
                    let st = obs.start("stat", "a/ok").unwrap();
                    obs.finish(st, None);
                }
                let st = obs.start("stat", "a/b").unwrap();
                obs.finish(st, Some(&slow_down()));
                notify.retrying(&slow_down(), std::time::Duration::from_millis(1));
                // The last: retried in vain, or given up on during the backoff.
                if i < 2 {
                    let st = obs.start("stat", "a/b").unwrap();
                    obs.finish(st, Some(&slow_down()));
                }
            }))
            .await
            .unwrap();
        }
        let s = rec.snapshot();
        assert_eq!((s.summary.ops, s.summary.failed_ops), (4, 3), "without a flush");
        let u = &s.units[0];
        assert_eq!((u.units_count, u.with_errors_count), (3, 3), "{u:?}");
    }

    /// 1.6.0 joined every read of one reader that overlapped another in time, or followed it
    /// within 5 ms: a reader shared by an application's tasks was one operation, for as long as
    /// it was used, and in no snapshot meanwhile.
    #[tokio::test]
    async fn reads_that_share_a_reader_are_operations_of_their_own() {
        struct Slow;
        impl oio::Read for Slow {
            async fn open(&self, _: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
                unreachable!("read whole")
            }
            async fn read(&self, r: BytesRange) -> Result<(RpRead, Buffer)> {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                let n = r.size().unwrap() as usize;
                Ok((RpRead::default(), Buffer::from(vec![0u8; n])))
            }
        }
        let (rec, obs, _) = linked();
        let shared = || {
            Arc::new(OpReader {
                inner: Box::new(Slow),
                obs: obs.clone(),
                path: "a/b".into(),
                slot: std::sync::OnceLock::new(),
                unit: None,
            })
        };
        let reader = shared();
        // Each task reads the object in four chunks, 25 times over.
        let tasks: Vec<_> = (0..4)
            .map(|_| {
                let r = reader.clone();
                tokio::spawn(async move {
                    for i in 0..100u64 {
                        let chunk = BytesRange::new(i % 4 * 10, Some(10));
                        oio::Read::read(&*r, chunk).await.unwrap();
                    }
                })
            })
            .collect();
        for t in tasks {
            t.await.unwrap();
        }
        // Most are complete while the reader is still open. A machine that is late between two
        // chunks makes them two reads, so there may be more than 100.
        let s = rec.snapshot();
        assert!((90..=400).contains(&s.summary.ops), "{:?}", s.summary);
        drop(reader);
        // One read of many ranges, at once and in turn, stays one, unless the machine is late.
        let far = |i: u64| BytesRange::new(1_000 + i * 100, Some(10));
        let mut on_time = false;
        for _ in 0..50 {
            let before = rec.snapshot().summary.ops;
            let reader = shared();
            futures::future::join_all((0..8).map(|i| oio::Read::read(&*reader, far(i)))).await;
            let mut slowest = std::time::Duration::ZERO;
            for i in 8..12 {
                let t = Instant::now();
                oio::Read::read(&*reader, far(i)).await.unwrap();
                slowest = slowest.max(t.elapsed());
            }
            drop(reader);
            if slowest < READ_COALESCE_IDLE {
                assert_eq!(rec.snapshot().summary.ops, before + 1);
                on_time = true;
                break;
            }
        }
        assert!(on_time, "50 rounds, each late");
        let s = rec.snapshot();
        assert_eq!(s.summary.failed_ops, 0);
        assert_eq!(s.summary.inflight_ops, 0);
    }

    /// A hook that another thread's snapshot, or another part of its operation, waits for would
    /// hang the application (until 1.6.2 `on_request` held the operation's lock, and `on_op`
    /// that of a reader whose next read ended a parked call).
    #[tokio::test]
    async fn no_exporter_hook_holds_a_lock() {
        struct Probe {
            rec: std::sync::Weak<Recorder>,
            linker: Arc<Linker>,
            heard: Mutex<Vec<(&'static str, bool)>>,
        }
        impl Probe {
            fn heard(&self, hook: &'static str) {
                let (rec, linker) = (self.rec.upgrade().unwrap(), self.linker.clone());
                let scope = OpScope::current();
                let (free, is_free) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    if let Some(s) = scope {
                        s.with(|_| ());
                    }
                    linker.flush(&rec);
                    rec.snapshot();
                    let _ = free.send(());
                });
                let free = is_free.recv_timeout(std::time::Duration::from_secs(10));
                self.heard.lock().unwrap().push((hook, free.is_ok()));
            }
        }
        impl crate::Exporter for Probe {
            fn on_request(&self, _: &crate::RequestRecord) {
                self.heard("request");
            }
            fn on_op(&self, verb: &'static str, _: u64, _: bool) {
                self.heard(verb);
            }
            fn on_retry(&self, _: &'static str, _: std::time::Duration) {
                self.heard("retry");
            }
        }
        struct OneRequest;
        impl oio::Read for OneRequest {
            async fn open(&self, _: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
                unreachable!("read whole")
            }
            async fn read(&self, r: BytesRange) -> Result<(RpRead, Buffer)> {
                OpScope::current()
                    .unwrap()
                    .push_request(crate::net::stats::tests::rec());
                if r.offset() == 20 {
                    return Err(slow_down());
                }
                Ok((RpRead::default(), Buffer::from(vec![0u8; 10])))
            }
        }
        let (rec, obs, notify) = linked();
        let probe = Arc::new(Probe {
            rec: Arc::downgrade(&rec),
            linker: obs.linker.clone(),
            heard: Mutex::default(),
        });
        assert!(rec.set_exporter(probe.clone()));
        let reader = OpReader {
            inner: Box::new(OneRequest),
            obs: obs.clone(),
            path: "a/b".into(),
            slot: std::sync::OnceLock::new(),
            unit: None,
        };
        // The read ends a call of its task that no retry followed.
        let stat = obs.start("stat", "a/c").unwrap();
        obs.finish(stat, Some(&slow_down()));
        let range = |at| BytesRange::new(at, Some(10));
        oio::Read::read(&reader, range(0)).await.unwrap();
        // So does the failure of one.
        let stat = obs.start("stat", "a/c").unwrap();
        obs.finish(stat, Some(&slow_down()));
        oio::Read::read(&reader, range(20)).await.unwrap_err();
        notify.retrying(&slow_down(), std::time::Duration::from_millis(1));
        drop(reader);
        let heard = probe.heard.lock().unwrap().clone();
        assert!(heard.iter().all(|(_, free)| *free), "{heard:?}");
        for (hook, n) in [("request", 2), ("stat", 2), ("retry", 1)] {
            assert_eq!(heard.iter().filter(|(h, _)| *h == hook).count(), n, "{heard:?}");
        }
    }

    /// Reads that wait on each other are operations of their own, however soon each follows (a
    /// footer, then the index it points to): only one that goes on after what was read is part
    /// of it. Until 1.6.2 all of these were one operation, one round trip of their unit.
    #[tokio::test]
    async fn a_read_before_the_last_is_another_read() {
        struct Zeros;
        impl oio::Read for Zeros {
            async fn open(&self, _: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
                unreachable!("read whole")
            }
            async fn read(&self, r: BytesRange) -> Result<(RpRead, Buffer)> {
                Ok((RpRead::default(), Buffer::from(vec![0u8; r.size().unwrap() as usize])))
            }
        }
        let (rec, obs, _) = linked();
        let reader = OpReader {
            inner: Box::new(Zeros),
            obs: obs.clone(),
            path: "a/b".into(),
            slot: std::sync::OnceLock::new(),
            unit: None,
        };
        crate::label("page", async {
            for at in [5_000, 4_000, 3_000, 0] {
                oio::Read::read(&reader, BytesRange::new(at, Some(10))).await.unwrap();
            }
        })
        .await;
        let s = rec.snapshot();
        assert_eq!(s.summary.ops, 4, "{:?}", s.verbs);
        assert_eq!(s.units[0].round_trips_per_unit, 4.0, "{:?}", s.units);

        // The chunks of a concurrent read were asked for at once: one that ends before an
        // earlier one's task has run is part of the same read.
        let (rec, obs, _) = linked();
        let reader = Arc::new(OpReader {
            inner: Box::new(Zeros),
            obs: obs.clone(),
            path: "a/b".into(),
            slot: std::sync::OnceLock::new(),
            unit: None,
        });
        let exec = crate::ScopePropagatingExecutor::wrap(opendal_core::Executor::with(OnTokio))
            .into_inner();
        let (last_done, wait) = tokio::sync::oneshot::channel::<()>();
        let (first_done, done) = tokio::sync::oneshot::channel::<()>();
        let r = reader.clone();
        exec.execute(Box::pin(async move {
            wait.await.unwrap();
            oio::Read::read(&*r, BytesRange::new(0, Some(10))).await.unwrap();
            first_done.send(()).unwrap();
        }));
        let r = reader.clone();
        exec.execute(Box::pin(async move {
            oio::Read::read(&*r, BytesRange::new(10, Some(10))).await.unwrap();
            last_done.send(()).unwrap();
        }));
        done.await.unwrap();
        drop(reader);
        assert_eq!(rec.snapshot().summary.ops, 1);
    }

    struct OnTokio;
    impl opendal_core::Execute for OnTokio {
        fn execute(&self, f: opendal_core::raw::BoxedStaticFuture<()>) {
            tokio::spawn(f);
        }
    }

    /// Read again after an error, a stream answers as it does without the layer. Until 1.6.2 it
    /// said the object had ended.
    #[tokio::test]
    async fn a_stream_read_again_after_an_error_does_not_end() {
        struct Cut;
        impl oio::ReadStream for Cut {
            async fn read(&mut self) -> Result<Buffer> {
                Err(Error::new(ErrorKind::Unexpected, "cut"))
            }
        }
        let (rec, obs, _) = linked();
        let mut s = OpStream {
            inner: Some(Box::new(Cut)),
            st: obs.start("read.full", "a/b"),
            obs: obs.clone(),
            in_call: false,
        };
        for _ in 0..3 {
            assert!(oio::ReadStream::read(&mut s).await.is_err());
        }
        drop(s);
        let s = rec.snapshot();
        assert_eq!((s.summary.ops, s.summary.failed_ops), (1, 1));
    }

    /// Until 1.6.2 every new reader looked through all of them once there were 4 096.
    #[test]
    fn a_new_reader_does_not_look_through_the_others() {
        let (_, obs, _) = linked();
        let slot = || {
            Arc::new(ReadSlot {
                group: Mutex::default(),
                obs: obs.clone(),
            })
        };
        let mut readers = Readers::default();
        let mut alive = Vec::new();
        let mut looked_through = 0;
        for _ in 0..MAX_PARKED * 8 {
            let before = readers.prune_at;
            alive.push(slot());
            readers.add(alive.last().unwrap());
            looked_through += usize::from(readers.prune_at != before);
        }
        assert_eq!(looked_through, 3, "at 1, 2 and 4 times the first");
        // Those gone do not pile up.
        alive.clear();
        for _ in 0..MAX_PARKED * 20 {
            readers.add(&slot());
        }
        assert!(readers.slots.len() <= MAX_PARKED * 8, "{}", readers.slots.len());
        assert!(readers.live().is_empty());
    }

    #[cfg(feature = "opendal-0-60")]
    #[test]
    fn a_reader_checks_a_range_as_the_service_does() {
        struct NoSuffix;
        impl oio::Read for NoSuffix {
            fn check_range(&self, _: BytesRange) -> Result<()> {
                Err(Error::new(ErrorKind::Unsupported, "no suffix"))
            }
            async fn open(&self, _: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
                unreachable!()
            }
            async fn read(&self, _: BytesRange) -> Result<(RpRead, Buffer)> {
                unreachable!()
            }
        }
        let (_, obs, _) = linked();
        let reader = OpReader {
            inner: Box::new(NoSuffix),
            obs,
            path: "a/b".into(),
            slot: std::sync::OnceLock::new(),
            unit: None,
        };
        assert!(oio::Read::check_range(&reader, BytesRange::suffix(4)).is_err());
    }

    /// 9.5 C4: a scope held for a retry that never came goes at the next flush (a snapshot),
    /// and a stale one is never handed to a later retry.
    #[test]
    fn a_held_scope_whose_retry_never_came_expires() {
        let (rec, obs, _) = linked();
        let scope = OpScope::new_at(true, Instant::now(), None);
        obs.linker.hold_scope(key(), scope.clone());
        obs.linker.flush(&rec);
        assert_eq!(obs.linker.scopes().len(), 1, "fresh: kept for its retry");
        for (_, at) in obs.linker.scopes().values_mut() {
            *at -= STALE_RETRY + std::time::Duration::from_secs(1);
        }
        assert!(obs.linker.take_scope(key()).is_none(), "stale: no retry links to it");
        obs.linker.hold_scope(key(), scope);
        for (_, at) in obs.linker.scopes().values_mut() {
            *at -= STALE_RETRY + std::time::Duration::from_secs(1);
        }
        obs.linker.flush(&rec);
        assert!(obs.linker.scopes().is_empty());
        assert_eq!(obs.linker.held_scopes.load(Ordering::Relaxed), 0);
    }

    /// Calls running concurrently in one task (`join_all`) under throttling: each call's
    /// attempts are one operation, whatever order the attempts and retries interleave in.
    #[tokio::test]
    async fn concurrent_calls_in_one_task_keep_their_own_retries() {
        let (rec, obs, notify) = linked();
        let backoff = |ms| std::time::Duration::from_millis(ms);
        tokio::spawn(async move {
            // Three calls in flight; each fails, and the retry layer notifies right away.
            let a = obs.start("stat", "a/1").unwrap();
            let b = obs.start("read.full", "a/2").unwrap();
            let c = obs.start("stat", "a/3").unwrap();
            obs.finish(a, Some(&slow_down()));
            notify.retrying(&slow_down(), backoff(1));
            obs.finish(b, Some(&slow_down()));
            notify.retrying(&slow_down(), backoff(2));
            obs.finish(c, Some(&slow_down()));
            notify.retrying(&slow_down(), backoff(4));
            // Their retries in another order; `c` fails again and is retried once more.
            let c = obs.start("stat", "a/3").unwrap();
            let a = obs.start("stat", "a/1").unwrap();
            obs.finish(c, Some(&slow_down()));
            notify.retrying(&slow_down(), backoff(8));
            obs.finish(a, None);
            let b = obs.start("read.full", "a/2").unwrap();
            let c = obs.start("stat", "a/3").unwrap();
            obs.finish(b, None);
            obs.finish(c, None);
            obs.linker.flush(&rec);
            let s = rec.snapshot();
            assert_eq!(s.summary.ops, 3, "three calls");
            assert_eq!(s.summary.failed_ops, 0, "every call succeeded on a retry");
            assert_eq!(s.resilience.retries, 4);
            assert!((s.resilience.retry_backoff_ms - 15.0).abs() < 1e-9);
            let retries = |verb: &str| s.verbs.iter().find(|v| v.verb == verb).unwrap().retries;
            assert_eq!(retries("stat"), 3);
            assert_eq!(retries("read.full"), 1);
        })
        .await
        .unwrap();
    }

    #[test]
    fn a_retry_outside_any_operation_still_counts() {
        let (rec, _obs, notify) = linked();
        notify.retrying(&slow_down(), std::time::Duration::from_millis(3));
        let s = rec.snapshot();
        assert_eq!(s.resilience.retries, 1);
        assert_eq!(s.summary.ops, 0);
    }

    #[test]
    fn error_classes_keep_opendal_kinds() {
        let e = |k| Error::new(k, "x");
        assert_eq!(error_class(&e(ErrorKind::ConditionNotMatch), Some(412)), "condition_not_match");
        assert_eq!(error_class(&e(ErrorKind::AlreadyExists), Some(409)), "already_exists");
        assert_eq!(error_class(&e(ErrorKind::RangeNotSatisfied), Some(416)), "range_not_satisfied");
        assert_eq!(error_class(&e(ErrorKind::Unexpected), Some(503)), "rate_limited");
        assert_eq!(error_class(&e(ErrorKind::Unexpected), Some(500)), "server_error");
        assert_eq!(
            error_class(&e(ErrorKind::Unexpected).set_temporary(), None),
            "network"
        );
    }
}
