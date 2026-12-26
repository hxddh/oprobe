//! Limit faults of the lab (design v5 §4, lab parity): one per limit model the analysis fits.
//!
//! - **Rate limit** ([`RateLimitFault`]): a token bucket over every request; an empty bucket
//!   answers `503 SlowDown` (or `429`). Optionally it steps to another rate a while after the
//!   first measured request ([`RateLimitFault::after`]): a time-varying limit.
//! - **Per-key limit** ([`KeyRateLimitFault`]): one token bucket per object key (or per
//!   prefix, the key up to its last `/`): a hot key throttles while the others are served.
//! - **Queueing** ([`QueueFault`]): an M/M/c server — `servers` requests are served at once,
//!   each for an exponentially distributed time; the others wait in line (latency grows with
//!   the requests in flight, nothing is throttled).
//! - **Aggregate bandwidth cap** ([`LimitState::pace_bytes`]): every response body shares one
//!   byte budget per second, however many streams there are.
//! - **Random 5xx mix** ([`LabConfig::server_error_ratio`](super::LabConfig)): a share of
//!   requests answered `503`/`500` at random, unrelated to the load.
//!
//! The runtime state (buckets, the queue's server clocks, the shared byte clock) lives in
//! [`LimitState`], one per lab server.
//!
//! Every request meets the faults of [`REQUEST_FAULTS`] in order (the limits above, resets,
//! `500`s, latency, the queue, stragglers) before the lab serves it; the faults of one S3
//! operation are in its handler (`super::s3`).

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// A token bucket over all requests.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RateLimitFault {
    /// Tokens added per second.
    pub requests_per_s: f64,
    /// Bucket size (requests accepted at once after an idle period).
    pub burst: u32,
    /// After this long (from the first measured request, see [`LimitState::elapsed`]), the rate
    /// becomes the second value: a time-varying limit.
    pub after: Option<(Duration, f64)>,
}

/// One token bucket per key (or per prefix).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeyRateLimitFault {
    pub requests_per_s: f64,
    pub burst: u32,
    /// Limit per prefix (the key up to its last `/`) instead of per key.
    pub by_prefix: bool,
}

/// An M/M/c queue in front of the handler.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QueueFault {
    /// Requests served at once.
    pub servers: usize,
    /// Mean service time (exponentially distributed).
    pub service: Duration,
}

#[derive(Clone, Copy, Debug)]
struct Bucket {
    tokens: f64,
    last: Instant,
}

impl Bucket {
    fn new(burst: f64, now: Instant) -> Self {
        Self {
            tokens: burst,
            last: now,
        }
    }

    /// Refill at `rate` up to `burst`, then take one token if there is one.
    fn take(&mut self, rate: f64, burst: f64, now: Instant) -> bool {
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + dt * rate).min(burst.max(1.0));
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// The runtime state of the limit faults of one lab server.
#[derive(Debug)]
pub(crate) struct LimitState {
    first: Mutex<Option<Instant>>,
    global: Mutex<Option<Bucket>>,
    keys: Mutex<HashMap<String, Bucket>>,
    /// When each of the queue's servers is next free (virtual time, see
    /// [`LimitState::serve_queued`]).
    queue: Mutex<Vec<Instant>>,
    /// When the shared byte budget is next free (the aggregate bandwidth cap).
    byte_clock: Mutex<Option<Instant>>,
    rng: AtomicU64,
}

impl Default for LimitState {
    fn default() -> Self {
        Self {
            first: Mutex::new(None),
            global: Mutex::new(None),
            keys: Mutex::new(HashMap::new()),
            queue: Mutex::new(Vec::new()),
            byte_clock: Mutex::new(None),
            rng: AtomicU64::new(0x9e37_79b9_7f4a_7c15),
        }
    }
}

/// Per-key buckets kept at most ([`LimitState::admit_key`]).
const MAX_KEY_BUCKETS: usize = 65_536;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The key a per-key limit counts: the object key (`bucket/key` path), or its prefix.
pub(crate) fn limit_key(path: &str, by_prefix: bool) -> String {
    let p = path.trim_start_matches('/');
    if by_prefix {
        match p.rfind('/') {
            Some(i) => p[..i].to_owned(),
            None => String::new(),
        }
    } else {
        p.to_owned()
    }
}

impl LimitState {
    /// A uniform random number in `[0, 1)` (splitmix64; good enough for fault injection).
    pub(crate) fn uniform(&self) -> f64 {
        let mut z = self
            .rng
            .fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed)
            .wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        (z >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Time since the first measured request: the first request this state saw that the run
    /// did not mark as unmeasured ([`crate::engine::operator::UNMEASURED_HEADER`]: the probes,
    /// the dataset's upload, the warmup) starts the clock; `None` while it has not started.
    /// Unmeasured requests are limited like any other but leave the clock alone: counted from
    /// the first request, `lab://timevarying`'s drop fell 0.5–1 s into the 3 s window,
    /// depending on how long the upload and its retries took, and a short side before it was
    /// read as an in-flight limit (11.0 CI). Counted from the window, it falls half way
    /// through every run's.
    pub(crate) fn elapsed(&self, now: Instant, unmeasured: bool) -> Option<Duration> {
        let mut f = lock(&self.first);
        let start = match *f {
            Some(start) => start,
            None if unmeasured => return None,
            None => *f.insert(now),
        };
        Some(now.saturating_duration_since(start))
    }

    /// The rate of `f` now (it may have stepped).
    pub(crate) fn current_rate(&self, f: &RateLimitFault, now: Instant, unmeasured: bool) -> f64 {
        let elapsed = self.elapsed(now, unmeasured);
        match (f.after, elapsed) {
            (Some((after, rps)), Some(e)) if e >= after => rps,
            _ => f.requests_per_s,
        }
    }

    /// Admit one request under the global bucket (`false`: throttle it). `unmeasured`: the
    /// run marked it so, and it does not start the clock of a stepping rate.
    pub(crate) fn admit_global(&self, f: &RateLimitFault, now: Instant, unmeasured: bool) -> bool {
        let rate = self.current_rate(f, now, unmeasured).max(0.0);
        let burst = f64::from(f.burst.max(1));
        let mut g = lock(&self.global);
        g.get_or_insert_with(|| Bucket::new(burst, now))
            .take(rate, burst, now)
    }

    /// Admit one request for `key` under the per-key buckets (`false`: throttle it).
    ///
    /// At most [`MAX_KEY_BUCKETS`] buckets are kept (v11.1 review: one per distinct key, for
    /// ever): when they are that many, the ones that have refilled are dropped (a full bucket
    /// is what a new key gets), and if none has, half of them.
    pub(crate) fn admit_key(&self, f: &KeyRateLimitFault, path: &str, now: Instant) -> bool {
        let key = limit_key(path, f.by_prefix);
        let rate = f.requests_per_s.max(0.0);
        let burst = f64::from(f.burst.max(1));
        let mut m = lock(&self.keys);
        if m.len() >= MAX_KEY_BUCKETS && !m.contains_key(&key) {
            m.retain(|_, b| {
                let dt = now.saturating_duration_since(b.last).as_secs_f64();
                b.tokens + dt * rate < burst
            });
            if m.len() >= MAX_KEY_BUCKETS {
                let mut i = 0usize;
                m.retain(|_, _| {
                    i += 1;
                    i.is_multiple_of(2)
                });
            }
        }
        m.entry(key)
            .or_insert_with(|| Bucket::new(burst, now))
            .take(rate, burst, now)
    }

    /// Wait in line for one of the queue's servers, then for an exponentially distributed
    /// service time (first come, first served).
    ///
    /// The servers run on virtual time: an arrival takes the server that frees first, starts
    /// at `max(now, free_at)` and moves that server's `free_at` to its own end, then sleeps
    /// until that deadline. A sleep that wakes late (timer coalescing on macOS, the 15.6 ms
    /// park of an idle runtime on Windows) only delays its own response, never the next
    /// request's start, so the capacity is exactly `servers / service` whatever the runtime's
    /// timer resolution. Holding a semaphore for the sleep's actual length made the capacity
    /// grow with the workers on those systems: a busier runtime overslept less.
    pub(crate) async fn serve_queued(&self, q: &QueueFault) {
        if let Some(end) = self.reserve_server(q, Instant::now()) {
            tokio::time::sleep_until(end.into()).await;
        }
    }

    /// Book the server that frees first for one request arriving at `now`; its deadline.
    fn reserve_server(&self, q: &QueueFault, now: Instant) -> Option<Instant> {
        if q.servers == 0 {
            return None;
        }
        let u = self.uniform().max(1e-9);
        let mean = q.service.as_secs_f64();
        // Cap a single service time at 20 means so one sample cannot stall a short run.
        let service = Duration::from_secs_f64((mean * -u.ln()).min(mean * 20.0));
        let mut free = lock(&self.queue);
        if free.len() != q.servers {
            *free = vec![now; q.servers];
        }
        let next = free.iter_mut().min().expect("at least one server");
        // An idle server banks no credit: it starts now.
        let end = (*next).max(now) + service;
        *next = end;
        Some(end)
    }

    /// Reserve `bytes` of the aggregate byte budget (`kib_s` KiB/s shared by every stream) and
    /// return how long to wait before sending them.
    pub(crate) fn pace_bytes(&self, bytes: usize, kib_s: u64, now: Instant) -> Duration {
        if kib_s == 0 {
            return Duration::ZERO;
        }
        let cost = Duration::from_secs_f64(bytes as f64 / (kib_s as f64 * 1024.0));
        let mut c = lock(&self.byte_clock);
        // An idle budget does not bank credit beyond 50 ms (a small burst).
        let floor = now.checked_sub(Duration::from_millis(50)).unwrap_or(now);
        let start = c.map_or(floor, |t| t.max(floor));
        let done = start + cost;
        *c = Some(done);
        done.saturating_duration_since(now)
    }
}

/// What a request fault does to the request it applies to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Effect {
    /// Answer `503 SlowDown` (or `429`) at once.
    Throttle,
    /// Answer `500 InternalError` at once.
    InternalError,
    /// Drop the connection without a response.
    Reset,
    /// Wait this long, then go on.
    Wait(Duration),
    /// Wait in the M/M/c queue, then go on.
    Queue(QueueFault),
    /// Hold the response this long after it is ready (time to first byte).
    Straggle(Duration),
}

/// A request as the request faults see it.
pub(crate) struct Arrival<'a> {
    /// The request's sequence number (1-based, every request counted).
    pub seq: u64,
    /// Requests in flight at the server, this one included.
    pub inflight: usize,
    /// The request's path (`/bucket/key`).
    pub path: &'a str,
    /// The run marked it as outside the measured window (the probes, the dataset's upload,
    /// the warmup): limited like any request, but it does not start the clock of a stepping
    /// rate.
    pub unmeasured: bool,
}

/// One row of [`REQUEST_FAULTS`].
pub(crate) struct RequestFault {
    /// Cleanup (the run's cleaner, the abort of a multipart upload) is spared this fault, so
    /// teardown and its verification stay clean.
    pub spares_cleanup: bool,
    /// What the fault does to a request under `faults`, if anything.
    pub apply: fn(&super::LabConfig, &LimitState, &Arrival<'_>) -> Option<Effect>,
}

/// The faults every request meets before the lab serves it, in order: the first that answers
/// the request (or drops it) ends it; a wait or a straggle lets it go on. Faults of one API
/// (a slow list page, a stalled GET, a failing part, a slow multipart create or complete) are
/// in its handler.
pub(crate) const REQUEST_FAULTS: &[RequestFault] = &[
    // Above a concurrency, every n-th request, a token bucket, one per key, random 5xx.
    RequestFault {
        spares_cleanup: true,
        apply: limits,
    },
    // Resets fall one request before the errors' multiples, and a reset that still lands on
    // an error's request (`reset_every_n: 3` and `error_every_n: 2` meet at request 2) yields
    // to the error: `error_every_n: 25` is 4 % errors whatever the resets (K4).
    RequestFault {
        spares_cleanup: true,
        apply: |f, _, a| {
            (every(f.reset_every_n, a.seq, 1) && !every(f.error_every_n, a.seq, 0))
                .then_some(Effect::Reset)
        },
    },
    RequestFault {
        spares_cleanup: true,
        apply: |f, _, a| every(f.error_every_n, a.seq, 0).then_some(Effect::InternalError),
    },
    // The service's latency (cleanup too).
    RequestFault {
        spares_cleanup: false,
        apply: |f, state, _| {
            let mut wait = f.base_ttfb_delay;
            if !f.ttfb_spread.is_zero() {
                wait += f.ttfb_spread.mul_f64(state.uniform());
            }
            (!wait.is_zero()).then_some(Effect::Wait(wait))
        },
    },
    // An M/M/c queue: wait for a server, then the service time (the server is free again at
    // its deadline, before the body streams).
    RequestFault {
        spares_cleanup: true,
        apply: |f, _, _| f.queue.map(Effect::Queue),
    },
    RequestFault {
        spares_cleanup: true,
        apply: |f, _, a| {
            (f.straggler_every_n > 0
                && a.seq.is_multiple_of(f.straggler_every_n as u64)
                && !f.straggler_delay.is_zero())
            .then_some(Effect::Straggle(f.straggler_delay))
        },
    },
];

/// `seq + offset` is a multiple of `n` (none, or 0: never).
fn every(n: Option<usize>, seq: u64, offset: u64) -> bool {
    n.filter(|&n| n > 0)
        .is_some_and(|n| (seq + offset).is_multiple_of(n as u64))
}

/// The limit faults (design v5 §4): requests in flight above a limit, every n-th request, a
/// token bucket, one per key, and random 5xx — half of those a `500`, the others throttled.
/// Every limit is asked of every request (a token is taken even when another limit throttles
/// it), as a service's limits each count every request.
fn limits(f: &super::LabConfig, state: &LimitState, a: &Arrival<'_>) -> Option<Effect> {
    let over_conc = f
        .max_inflight_before_503
        .map(|limit| a.inflight > limit)
        .unwrap_or(false);
    let periodic_throttle = f
        .throttle_every_n_requests
        .filter(|&n| n > 0)
        .map(|n| a.seq.is_multiple_of(n as u64))
        .unwrap_or(false);
    let now = Instant::now();
    let rate_limited = f
        .rate_limit
        .as_ref()
        .is_some_and(|r| !state.admit_global(r, now, a.unmeasured));
    let key_limited = f
        .key_rate_limit
        .as_ref()
        .is_some_and(|k| !state.admit_key(k, a.path, now));
    let random_5xx = f
        .server_error_ratio
        .filter(|r| *r > 0.0)
        .is_some_and(|r| state.uniform() < r);
    if random_5xx && state.uniform() < 0.5 {
        return Some(Effect::InternalError);
    }
    (over_conc || periodic_throttle || rate_limited || key_limited || random_5xx)
        .then_some(Effect::Throttle)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bandwidth lab's latency varies: with one latency, streams set in step stay in step,
    /// and their number, which shows a shared cap, never varies.
    #[test]
    fn the_bandwidth_lab_does_not_keep_its_streams_in_step() {
        let f = super::super::Scenario::Bandwidth.config();
        let state = LimitState::default();
        let waits: Vec<Duration> = (0..200)
            .filter_map(|_| {
                let a = Arrival {
                    seq: 1,
                    inflight: 1,
                    path: "/b/k",
                    unmeasured: false,
                };
                REQUEST_FAULTS
                    .iter()
                    .find_map(|r| match (r.apply)(&f, &state, &a) {
                        Some(Effect::Wait(d)) => Some(d),
                        _ => None,
                    })
            })
            .collect();
        let ms = Duration::from_millis;
        assert_eq!(waits.len(), 200);
        assert!(waits.iter().all(|w| (ms(5)..ms(50)).contains(w)));
        assert!(waits.iter().any(|w| *w < ms(15)) && waits.iter().any(|w| *w > ms(40)));
    }

    /// The limits doc: every limit is asked of every request, a token taken even when another
    /// limit throttles it. A per-key token was not taken when the global bucket throttled.
    #[test]
    fn every_limit_takes_its_token() {
        let f = super::super::LabConfig {
            rate_limit: Some(RateLimitFault {
                requests_per_s: 0.001,
                burst: 1,
                after: None,
            }),
            key_rate_limit: Some(KeyRateLimitFault {
                requests_per_s: 0.001,
                burst: 3,
                by_prefix: false,
            }),
            ..Default::default()
        };
        let s = LimitState::default();
        let a = |seq| Arrival {
            seq,
            inflight: 1,
            path: "/b/k",
            unmeasured: false,
        };
        assert_eq!(limits(&f, &s, &a(1)), None);
        // The global bucket is empty: throttled, and the key's tokens are taken all the same.
        assert_eq!(limits(&f, &s, &a(2)), Some(Effect::Throttle));
        assert_eq!(limits(&f, &s, &a(3)), Some(Effect::Throttle));
        let key = KeyRateLimitFault {
            requests_per_s: 0.001,
            burst: 3,
            by_prefix: false,
        };
        assert!(!s.admit_key(&key, "/b/k", Instant::now()));
    }

    /// K4: errors keep their rate whatever the resets, also where the two land on one request.
    #[test]
    fn resets_never_take_an_errors_request() {
        let f = super::super::LabConfig {
            reset_every_n: Some(3),
            error_every_n: Some(2),
            ..Default::default()
        };
        let s = LimitState::default();
        let mut errors = 0;
        let mut resets = 0;
        for seq in 1..=60 {
            let a = Arrival {
                seq,
                inflight: 1,
                path: "/b/k",
                unmeasured: false,
            };
            match REQUEST_FAULTS.iter().find_map(|r| (r.apply)(&f, &s, &a)) {
                Some(Effect::InternalError) => errors += 1,
                Some(Effect::Reset) => resets += 1,
                _ => {}
            }
        }
        assert_eq!(errors, 30);
        assert!(resets > 0);
    }

    /// v11.1 review: a per-key limit kept one bucket per distinct key, for ever.
    #[test]
    fn per_key_buckets_are_bounded() {
        let f = KeyRateLimitFault {
            requests_per_s: 1.0,
            burst: 2,
            by_prefix: false,
        };
        let s = LimitState::default();
        let t0 = Instant::now();
        // A hot key, then many keys seen once each, at once (no bucket refilled).
        assert!(s.admit_key(&f, "/b/hot", t0));
        for i in 0..(MAX_KEY_BUCKETS * 2) {
            s.admit_key(&f, &format!("/b/k{i}"), t0);
        }
        assert!(lock(&s.keys).len() <= MAX_KEY_BUCKETS);
        // Later, the buckets that refilled go first, the ones still in use stay.
        let later = t0 + Duration::from_secs(10);
        for i in 0..MAX_KEY_BUCKETS {
            s.admit_key(&f, &format!("/b/later{i}"), later);
        }
        let m = lock(&s.keys);
        assert!(m.len() <= MAX_KEY_BUCKETS);
        assert!(m.keys().all(|k| k.starts_with("b/later")));
    }

    #[test]
    fn a_token_bucket_admits_its_rate() {
        let s = LimitState::default();
        let f = RateLimitFault {
            requests_per_s: 100.0,
            burst: 10,
            after: None,
        };
        let t0 = Instant::now();
        // 1000 arrivals over one second (every ms): the burst plus ~100 refills.
        let ok = (0..1000)
            .filter(|i| s.admit_global(&f, t0 + Duration::from_millis(*i), false))
            .count();
        assert!((105..=112).contains(&ok), "{ok}");
    }

    #[test]
    fn the_rate_steps_after_its_time() {
        let s = LimitState::default();
        let f = RateLimitFault {
            requests_per_s: 400.0,
            burst: 1,
            after: Some((Duration::from_secs(1), 100.0)),
        };
        let t0 = Instant::now();
        let ok = |from: u64, to: u64| {
            (from..to)
                .filter(|i| s.admit_global(&f, t0 + Duration::from_micros(i * 500), false))
                .count()
        };
        let first = ok(0, 2000);
        let second = ok(2000, 4000);
        assert!((380..=420).contains(&first), "{first}");
        assert!((90..=110).contains(&second), "{second}");
    }

    /// Unmeasured requests leave the clock of a stepping rate alone: the step comes `after`
    /// the first measured request, however long the upload and the warmup took.
    #[test]
    fn unmeasured_requests_do_not_start_the_clock() {
        let s = LimitState::default();
        let f = RateLimitFault {
            requests_per_s: 400.0,
            burst: 1,
            after: Some((Duration::from_secs(1), 100.0)),
        };
        let t0 = Instant::now();
        // Two seconds of upload and warmup: limited at the first rate, no clock.
        assert_eq!(s.current_rate(&f, t0 + Duration::from_secs(2), true), 400.0);
        assert_eq!(s.elapsed(t0 + Duration::from_secs(2), true), None);
        // The window starts the clock at 2 s; the rate steps at 3 s.
        let at = |ms: u64, unmeasured: bool| {
            s.current_rate(&f, t0 + Duration::from_millis(ms), unmeasured)
        };
        assert_eq!(at(2_000, false), 400.0);
        assert_eq!(at(2_900, false), 400.0);
        assert_eq!(at(2_950, true), 400.0);
        assert_eq!(at(3_000, false), 100.0);
        // Once started, unmeasured requests read the same clock (the verification after it).
        assert_eq!(at(3_500, true), 100.0);
    }

    #[test]
    fn per_key_buckets_are_independent() {
        let s = LimitState::default();
        let f = KeyRateLimitFault {
            requests_per_s: 10.0,
            burst: 2,
            by_prefix: false,
        };
        let t = Instant::now();
        assert!(s.admit_key(&f, "/lab/a", t));
        assert!(s.admit_key(&f, "/lab/a", t));
        assert!(!s.admit_key(&f, "/lab/a", t));
        assert!(s.admit_key(&f, "/lab/b", t));
        assert_eq!(limit_key("/lab/p/x/obj", true), "lab/p/x");
        assert_eq!(limit_key("/lab/p/x/obj", false), "lab/p/x/obj");
    }

    #[test]
    fn the_byte_clock_is_shared() {
        let s = LimitState::default();
        let t = Instant::now();
        // 1 MiB/s: two 512 KiB chunks at once — the second waits ~0.5 s more than the first.
        let a = s.pace_bytes(512 * 1024, 1024, t);
        let b = s.pace_bytes(512 * 1024, 1024, t);
        assert!(b > a, "{a:?} {b:?}");
        assert!((b - a).as_secs_f64() > 0.45, "{a:?} {b:?}");
    }

    /// The queue's capacity is `servers / service` on virtual time, however late the sleeps
    /// wake: 800 requests arriving at once on 4 servers of 10 ms finish ≈ 2 s later, and a
    /// request booked late (its predecessor's sleep overslept) still starts at the server's
    /// deadline, not at the late wake.
    #[test]
    fn the_queue_capacity_follows_deadlines_not_sleeps() {
        let s = LimitState::default();
        let q = QueueFault {
            servers: 4,
            service: Duration::from_millis(10),
        };
        let t = Instant::now();
        let last = (0..800)
            .map(|_| s.reserve_server(&q, t).unwrap())
            .max()
            .unwrap();
        let span = (last - t).as_secs_f64();
        assert!(
            (1.7..=2.3).contains(&span),
            "800 × 10 ms / 4 servers took {span:.2} s"
        );
        // Arrivals that keep the servers busy (each a little after the last booking, as when
        // the runtime wakes late) still see the same throughput: the backlog sets the start.
        let s = LimitState::default();
        let mut now = t;
        let mut end = t;
        for i in 0..800 {
            end = end.max(s.reserve_server(&q, now).unwrap());
            if i % 4 == 3 {
                now += Duration::from_millis(1);
            }
        }
        let span = (end - t).as_secs_f64();
        assert!((1.7..=2.3).contains(&span), "{span:.2} s");
        assert_eq!(s.reserve_server(&QueueFault { servers: 0, ..q }, t), None);
    }
}
