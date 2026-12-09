//! The abort of a multipart upload, shielded from what times and delays the writer's calls.
//!
//! [`super::upload::Upload`] never drops a call of its writer, and aborts the upload when a
//! call fails. Two things of the measured stack can still keep that abort from happening:
//!
//! - **The per-call timers cut it.** `TimeoutLayer` (`layers.timeout.io`) and `TailCutLayer`
//!   wrap `Writer::abort` like any other call: an abort slower than the I/O timeout, or than
//!   the tail cut's deadline for writes, is dropped half-way. Without a retry layer above, the
//!   upload stays.
//! - **A wait above the transport outlasts the stop.** `ThrottleLayer` waits for its bytes,
//!   and `RetryLayer` backs off, before a request reaches the [`super::gate`], which is what
//!   stops a cancelled run's requests. A 64 MiB write at 1 MiB/s waits a minute: the session's
//!   wait for its uploads ([`super::upload::SETTLE_GRACE`]) gives up first, and the upload is
//!   reported as left behind although nothing has been sent for it.
//!
//! [`AbortShieldLayer`] sits beneath every measured layer, directly above the transport. Its
//! writer runs `abort` on a task of its own, which no timer above can drop: a cut abort is
//! still running, and the next call of `abort` (a retry, the session's own) waits for it. And
//! it keeps each writer where the session finds it ([`super::upload::Aborts`]): once the run
//! is cancelled, the uploads whose writer is between two calls (waiting in a throttle or a
//! backoff above, or between two writes) are aborted at once, and the waiting call then fails
//! without sending anything.

use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use opendal::Hints;
use opendal::raw::oio;
use opendal::raw::{
    Layer, OpCompose, OpCopy, OpCreateDir, OpList, OpPresign, OpRead, OpRename, OpRestore, OpStat,
    OpWrite, RpCreateDir, RpPresign, RpRename, RpRestore, RpStat, Service, ServiceInfo, Servicer,
};
use opendal::{
    BytesRange, Capability, Error, ErrorKind, Execute, Metadata, OperationContext, Result,
};
use tokio::sync::oneshot;

/// The writers of one session's uploads, for [`super::upload::Aborts`].
#[derive(Default)]
pub(super) struct Shields {
    slots: Mutex<Vec<Weak<Slot>>>,
}

impl Shields {
    fn register(&self, slot: &Arc<Slot>) {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        slots.retain(|s| s.strong_count() > 0);
        slots.push(Arc::downgrade(slot));
    }

    /// The paths of the writers not yet closed or aborted: what a process killed now leaves
    /// (a writer inside a call counts too).
    pub(super) fn open_paths(&self) -> Vec<String> {
        let live: Vec<Arc<Slot>> = self
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        live.iter()
            .filter(|slot| match slot.state.try_lock() {
                Ok(state) => !matches!(*state, State::Closed | State::Aborted),
                Err(_) => true,
            })
            .map(|slot| slot.path.clone())
            .collect()
    }

    /// Abort every upload whose writer is between two calls now; the paths whose abort went
    /// through (or had nothing to abort). A writer inside a call is left to it: the gate
    /// stops the call, and the upload's task aborts.
    pub(super) async fn abort_idle(&self, timeout: Duration) -> Vec<String> {
        let live: Vec<Arc<Slot>> = self
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        let aborts = live.into_iter().map(|slot| async move {
            let Ok(mut state) = slot.state.try_lock() else {
                return None;
            };
            let aborted = tokio::time::timeout(timeout, slot.abort(&mut state)).await;
            matches!(aborted, Ok(Ok(()))).then(|| slot.path.clone())
        });
        futures::future::join_all(aborts)
            .await
            .into_iter()
            .flatten()
            .collect()
    }
}

/// Puts [`ShieldWriter`]s beneath the layers stacked after it.
#[derive(Clone)]
pub(crate) struct AbortShieldLayer {
    shields: Arc<Shields>,
}

impl std::fmt::Debug for AbortShieldLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AbortShieldLayer")
    }
}

impl AbortShieldLayer {
    pub(super) fn new(shields: Arc<Shields>) -> Self {
        Self { shields }
    }
}

impl Layer for AbortShieldLayer {
    fn apply_service(&self, inner: Servicer) -> Servicer {
        Arc::new(ShieldService {
            inner,
            shields: self.shields.clone(),
        })
    }
}

struct ShieldService {
    inner: Servicer,
    shields: Arc<Shields>,
}

impl std::fmt::Debug for ShieldService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ShieldService")
    }
}

impl Service for ShieldService {
    type Reader = oio::Reader;
    type Writer = ShieldWriter;
    type Lister = oio::Lister;
    type Deleter = oio::Deleter;
    type Copier = oio::Copier;
    type Composer = oio::Composer;

    fn info(&self) -> ServiceInfo {
        self.inner.info()
    }

    fn capability(&self) -> Capability {
        self.inner.capability()
    }

    fn hints(&self) -> Hints {
        self.inner.hints()
    }

    async fn create_dir(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: OpCreateDir,
    ) -> Result<RpCreateDir> {
        self.inner.create_dir(ctx, path, args).await
    }

    async fn stat(&self, ctx: &OperationContext, path: &str, args: OpStat) -> Result<RpStat> {
        self.inner.stat(ctx, path, args).await
    }

    fn read(&self, ctx: &OperationContext, path: &str, args: OpRead) -> Result<Self::Reader> {
        self.inner.read(ctx, path, args)
    }

    fn write(&self, ctx: &OperationContext, path: &str, args: OpWrite) -> Result<Self::Writer> {
        let writer = self.inner.write(ctx, path, args)?;
        let slot = Arc::new(Slot {
            path: path.to_owned(),
            executor: ctx.executor().clone().into_inner(),
            state: tokio::sync::Mutex::new(State::Live(writer)),
        });
        self.shields.register(&slot);
        Ok(ShieldWriter { slot })
    }

    fn delete(&self, ctx: &OperationContext) -> Result<Self::Deleter> {
        self.inner.delete(ctx)
    }

    fn list(&self, ctx: &OperationContext, path: &str, args: OpList) -> Result<Self::Lister> {
        self.inner.list(ctx, path, args)
    }

    fn copy(
        &self,
        ctx: &OperationContext,
        from: &str,
        to: &str,
        args: OpCopy,
    ) -> Result<Self::Copier> {
        self.inner.copy(ctx, from, to, args)
    }

    fn compose(&self, ctx: &OperationContext, to: &str, args: OpCompose) -> Result<Self::Composer> {
        self.inner.compose(ctx, to, args)
    }

    async fn rename(
        &self,
        ctx: &OperationContext,
        from: &str,
        to: &str,
        args: OpRename,
    ) -> Result<RpRename> {
        self.inner.rename(ctx, from, to, args).await
    }

    async fn restore(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: OpRestore,
    ) -> Result<RpRestore> {
        self.inner.restore(ctx, path, args).await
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

/// Where an upload stands.
enum State {
    Live(oio::Writer),
    /// A write of these bytes runs on a task: the writer comes back with its result. A write
    /// that a timer above cut is still running here, and the next call waits for it.
    Writing(
        opendal::Buffer,
        oneshot::Receiver<(oio::Writer, Result<()>)>,
    ),
    /// Its abort runs on a task: the writer comes back with the abort's result.
    Aborting(oneshot::Receiver<(oio::Writer, Result<()>)>),
    /// Aborted (or there was nothing to abort).
    Aborted,
    /// Completed.
    Closed,
    /// A call was dropped while it held the writer: nothing is left to abort with.
    Lost,
}

/// One writer, shared by its [`ShieldWriter`] and the session's [`Shields`].
struct Slot {
    path: String,
    executor: Arc<dyn Execute>,
    state: tokio::sync::Mutex<State>,
}

fn stopped() -> Error {
    Error::new(
        ErrorKind::Unexpected,
        "the upload was aborted: the run was stopped",
    )
}

impl Slot {
    /// Wait for a write a dropped call left running (`state` is this slot's, locked): its
    /// writer comes back, with the upload id it may have created. The bytes it wrote come
    /// back when it went through: the call that started it is gone, and only a retry of it
    /// can follow ([`Slot::write`]).
    async fn settle(&self, state: &mut State) -> Option<opendal::Buffer> {
        let State::Writing(bs, rx) = state else {
            return None;
        };
        let bs = bs.clone();
        // Awaited in place: a call dropped here leaves the write where the next one finds it.
        let answer = rx.await;
        match answer {
            Ok((writer, res)) => {
                *state = State::Live(writer);
                res.is_ok().then_some(bs)
            }
            Err(_) => {
                *state = State::Lost;
                None
            }
        }
    }

    /// Write `bs` on a task no caller can drop (9.5 C2). OpenDAL's multipart writer creates the
    /// upload inside a write: a `TimeoutLayer` or `TailCutLayer` above that cut the write while
    /// `CreateMultipartUpload` was in flight lost the upload id, and the abort that followed
    /// found nothing to abort, so the upload stayed on the target, unreported.
    ///
    /// A write a timer above cut, and that went through beneath it, is not written again by
    /// the retry that follows (9.9 S1): OpenDAL's multipart writer had taken the chunk, and a
    /// second write of it stored it twice. Nothing but that retry can follow a cut write:
    /// [`super::upload::Upload`] aborts on any failed call, so the same bytes are its retry.
    async fn write(&self, state: &mut State, bs: opendal::Buffer) -> Result<()> {
        let written = self.settle(state).await;
        if !matches!(state, State::Live(_)) {
            return Err(not_live(state));
        }
        if written.is_some_and(|w| w.len() == bs.len() && w.to_bytes() == bs.to_bytes()) {
            return Ok(());
        }
        let State::Live(mut writer) = std::mem::replace(state, State::Lost) else {
            unreachable!()
        };
        let (tx, rx) = oneshot::channel();
        let sent = bs.clone();
        self.executor.execute(Box::pin(async move {
            let res = oio::Write::write(&mut writer, sent).await;
            let _ = tx.send((writer, res));
        }));
        *state = State::Writing(bs, rx);
        let State::Writing(_, rx) = state else {
            unreachable!()
        };
        match rx.await {
            Ok((writer, res)) => {
                *state = State::Live(writer);
                res
            }
            Err(_) => {
                *state = State::Lost;
                Err(Error::new(
                    ErrorKind::Unexpected,
                    "the write's task ended without an answer",
                ))
            }
        }
    }

    /// Abort the upload (`state` is this slot's, locked), on a task no caller can drop. A
    /// call dropped while it waits leaves the abort running, and the next call waits for it.
    /// The task also waits for a write still running (9.9 S2: that wait ran in the caller, and
    /// an abort cut there never started).
    async fn abort(&self, state: &mut State) -> Result<()> {
        if matches!(state, State::Live(_) | State::Writing(..)) {
            let taken = std::mem::replace(state, State::Lost);
            let (tx, rx) = oneshot::channel();
            self.executor.execute(Box::pin(async move {
                let mut writer = match taken {
                    State::Live(writer) => writer,
                    State::Writing(_, running) => match running.await {
                        Ok((writer, _)) => writer,
                        // Lost with its task: nothing is left to abort with.
                        Err(_) => return,
                    },
                    _ => unreachable!("only a live or writing upload is taken"),
                };
                let res = oio::Write::abort(&mut writer).await;
                let _ = tx.send((writer, res));
            }));
            *state = State::Aborting(rx);
        }
        match state {
            State::Aborting(rx) => {
                let answer = rx.await;
                let Ok((writer, res)) = answer else {
                    *state = State::Lost;
                    return Err(Error::new(
                        ErrorKind::Unexpected,
                        "the abort's task ended without an answer",
                    ));
                };
                match res {
                    Ok(()) => {
                        *state = State::Aborted;
                        Ok(())
                    }
                    // Nothing to abort: a writer without multipart uploads (OpenDAL's default
                    // `abort`), or an upload already gone. Kept live, it held a stop for the
                    // whole grace and was named as left open (9.9 S3).
                    Err(e) if matches!(e.kind(), ErrorKind::Unsupported | ErrorKind::NotFound) => {
                        *state = State::Aborted;
                        Ok(())
                    }
                    // Failed: it may be tried again.
                    Err(e) => {
                        *state = State::Live(writer);
                        Err(e)
                    }
                }
            }
            State::Aborted | State::Closed => Ok(()),
            State::Lost => Err(Error::new(
                ErrorKind::Unexpected,
                "the writer was lost in a dropped call",
            )),
            State::Live(_) | State::Writing(..) => unreachable!("handled above"),
        }
    }
}

/// A writer whose abort no layer above can cut, and which the session can abort while it
/// waits between two calls ([`Shields::abort_idle`]).
pub(crate) struct ShieldWriter {
    slot: Arc<Slot>,
}

/// Why a writer that is not live refuses a call.
fn not_live(state: &State) -> Error {
    match state {
        State::Closed => Error::new(ErrorKind::Unexpected, "the writer is closed"),
        State::Lost => Error::new(
            ErrorKind::Unexpected,
            "the writer was lost in a dropped call",
        ),
        _ => stopped(),
    }
}

impl oio::Write for ShieldWriter {
    async fn write(&mut self, bs: opendal::Buffer) -> Result<()> {
        let mut state = self.slot.state.lock().await;
        self.slot.write(&mut state, bs).await
    }

    async fn copy_from(&mut self, path: &str, args: OpRead, range: BytesRange) -> Result<()> {
        let mut state = self.slot.state.lock().await;
        self.slot.settle(&mut state).await;
        match &mut *state {
            State::Live(writer) => oio::Write::copy_from(writer, path, args, range).await,
            other => Err(not_live(other)),
        }
    }

    async fn close(&mut self) -> Result<Metadata> {
        let mut state = self.slot.state.lock().await;
        self.slot.settle(&mut state).await;
        let State::Live(writer) = &mut *state else {
            return Err(not_live(&state));
        };
        let meta = oio::Write::close(writer).await?;
        *state = State::Closed;
        Ok(meta)
    }

    async fn abort(&mut self) -> Result<()> {
        let mut state = self.slot.state.lock().await;
        self.slot.abort(&mut state).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    /// A writer whose write takes `write_ms`, and whose abort answers `abort`.
    struct Mock {
        write_ms: u64,
        abort: ErrorKind,
        aborted: Arc<AtomicBool>,
    }

    impl oio::Write for Mock {
        async fn write(&mut self, _: opendal::Buffer) -> Result<()> {
            tokio::time::sleep(Duration::from_millis(self.write_ms)).await;
            Ok(())
        }
        async fn close(&mut self) -> Result<Metadata> {
            unimplemented!("not called")
        }
        async fn abort(&mut self) -> Result<()> {
            self.aborted.store(true, Ordering::SeqCst);
            match self.abort {
                ErrorKind::Unexpected => Ok(()),
                kind => Err(Error::new(kind, "mock")),
            }
        }
    }

    fn slot(shields: &Shields, mock: Mock) -> Arc<Slot> {
        let slot = Arc::new(Slot {
            path: "k".into(),
            executor: opendal::Executor::new().into_inner(),
            state: tokio::sync::Mutex::new(State::Live(Box::new(mock))),
        });
        shields.register(&slot);
        slot
    }

    /// 9.9 S3: a writer with no multipart upload to abort (OpenDAL's default `abort` answers
    /// `Unsupported`) is aborted for the stop: it was kept live, the stop waited the whole
    /// grace for its task, and the write was named as a left-open upload.
    #[tokio::test]
    async fn a_writer_with_nothing_to_abort_counts_as_aborted() {
        let shields = Shields::default();
        let aborted = Arc::new(AtomicBool::new(false));
        let _slot = slot(
            &shields,
            Mock {
                write_ms: 0,
                abort: ErrorKind::Unsupported,
                aborted: aborted.clone(),
            },
        );
        let paths = shields.abort_idle(Duration::from_secs(1)).await;
        assert!(aborted.load(Ordering::SeqCst));
        assert_eq!(paths, ["k"]);
        assert!(shields.open_paths().is_empty());
    }

    /// 9.9 S2: an abort cut while it waits for a cut write still aborts once the write ends,
    /// though nobody holds the writer any more: the wait ran in the caller, outside the
    /// abort's task, and the upload was dropped with the writer.
    #[tokio::test]
    async fn an_abort_cut_while_a_write_runs_still_aborts() {
        let shields = Shields::default();
        let aborted = Arc::new(AtomicBool::new(false));
        let slot = slot(
            &shields,
            Mock {
                write_ms: 300,
                abort: ErrorKind::Unexpected,
                aborted: aborted.clone(),
            },
        );
        let mut w = ShieldWriter { slot };
        let cut = Duration::from_millis(50);
        let write = oio::Write::write(&mut w, opendal::Buffer::from(vec![1u8; 4]));
        assert!(tokio::time::timeout(cut, write).await.is_err());
        assert!(
            tokio::time::timeout(cut, oio::Write::abort(&mut w))
                .await
                .is_err()
        );
        drop(w);
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(
            aborted.load(Ordering::SeqCst),
            "the upload was never aborted"
        );
    }
}
