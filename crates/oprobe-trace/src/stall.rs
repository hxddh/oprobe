//! Whether the client itself stood still: its CPU quota spent, its machine frozen, or its
//! runtime blocked by synchronous work. Everything the layer times is late by as much, and
//! nothing in the requests tells it from a slow service.
//!
//! A task ticks every [`TICK`]; a wake-up late by [`MIN_STALL`] or more is a stall, as long as
//! it was late. The task starts with the first request of the layer's own HTTP client, holds the recorder
//! weakly and ends with it (or with its runtime; the next request starts another).
//!
//! Not with an operation of any service: an application that only uses `memory` or `fs` measures
//! no service. The tick is [`crate::timer`]'s: the runtime may have no timers.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::Recorder;

/// How often the task wakes.
const TICK: Duration = Duration::from_millis(20);
/// The shortest stall counted: a busy scheduler's own lateness is a few milliseconds, tens on a
/// loaded shared machine.
pub const MIN_STALL: Duration = Duration::from_millis(100);

/// Whether a watch runs (one per recorder).
#[derive(Default)]
pub(crate) struct Watching(Arc<AtomicBool>);

/// Clears the flag when the task ends, however it ends (its runtime may drop it).
struct Running(Arc<AtomicBool>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Recorder {
    /// Watch this process for stalls while the recorder lives. Cheap when it already does; does
    /// nothing outside a Tokio runtime.
    pub fn watch_client(self: &Arc<Self>) {
        let flag = &self.watching.0;
        if flag.load(Ordering::Relaxed) || flag.swap(true, Ordering::AcqRel) {
            return;
        }
        let running = Running(flag.clone());
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let rec = Arc::downgrade(self);
        rt.spawn(async move {
            let _running = running;
            loop {
                let before = Instant::now();
                crate::timer::sleep(TICK).await;
                let Some(rec) = rec.upgrade() else { return };
                let late = before.elapsed().saturating_sub(TICK);
                if late >= MIN_STALL {
                    rec.client_stalled(late);
                }
            }
        });
    }
}

#[cfg(all(test, target_os = "linux"))]
impl Recorder {
    pub(crate) fn watches_client(&self) -> bool {
        self.watching.0.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_blocked_runtime_is_a_stall_in_the_intervals_it_covers() {
        let r = Recorder::new();
        r.set_phase(crate::Phase::Measure);
        r.watch_client();
        r.watch_client();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(r.snapshot().client.stalled_ms, 0.0);
        std::thread::sleep(Duration::from_millis(1200));
        tokio::time::sleep(Duration::from_millis(60)).await;
        let s = r.snapshot();
        // The tick it interrupted is part of it: up to 20 ms less than the block.
        assert!(s.client.stalled_ms >= 1150.0, "{:?}", s.client);
        let points: Vec<f64> = s.timeline.iter().map(|t| t.client_stalled_ms).collect();
        assert!(points.len() >= 2 && points[0] > 0.0 && points[1] > 0.0, "{points:?}");
        assert!((points.iter().sum::<f64>() - s.client.stalled_ms).abs() < 0.01);
        assert!(points.iter().all(|p| *p <= 1000.0), "{points:?}");
    }

    #[test]
    fn the_watch_ends_with_its_runtime_and_starts_again_on_the_next() {
        let r = Recorder::new();
        r.watch_client();
        assert!(!r.watching.0.load(Ordering::Acquire), "no runtime, no watch");
        for _ in 0..2 {
            let rt = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            rt.block_on(async { r.watch_client() });
            assert!(r.watching.0.load(Ordering::Acquire));
            drop(rt);
            assert!(!r.watching.0.load(Ordering::Acquire));
        }
        assert_eq!(Arc::strong_count(&r), 1);
    }
}
