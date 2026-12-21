//! Self-observation (design v5 §3, fixes M7/M8): is the load generator itself the bottleneck?
//!
//! A [`SelfProbe`] runs during the measurement window and measures, after warmup:
//! - a 1 ms scheduling-lag probe (how late a timer task wakes: tokio workers that are busy or
//!   starved delay every request's bookkeeping, which then shows up as server time);
//! - the tokio runtime's busy share and global queue depth;
//! - the process CPU over the window, as a share of the cores in use;
//! - current and peak resident memory.
//!
//! The recorder adds the measured observer cost per operation. The result is
//! `report.self` ([`crate::model::SelfStats`]); `client_saturated` flags a run whose
//! server-side stages cannot be trusted.
//!
//! A stored run keeps the `client_saturated` it was built with, also one stored by 11.0 (a
//! fixed 5 ms lag): the flag is not judged again on load. The report's findings, capacity,
//! verdict and exit code were derived from it together, and none of them is derived again
//! when a run is read; a flag judged anew would contradict the findings stored beside it
//! (a `client_bound` with no saturated client). Run the target again for the 11.1 rule.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use hdrhistogram::Histogram;

use crate::trace::SelfObservation;

/// Scheduling-lag p99 below which the client never counts as saturated: the scheduler's own
/// noise on a busy machine ([`lag_limit_ms`]).
pub(crate) const SATURATED_LAG_P99_MS: f64 = 5.0;
/// The share of the run's median request the scheduling-lag p99 must pass to count as
/// saturation ([`lag_limit_ms`]).
pub(crate) const SATURATED_LAG_SHARE_RATIO: f64 = 0.1;
/// CPU share of the cores in use at or above which the client counts as saturated.
pub(crate) const SATURATED_CPU_RATIO: f64 = 0.9;

/// The scheduling-lag p99 above which the client counts as saturated: a tenth of the run's
/// median request, and never below [`SATURATED_LAG_P99_MS`] (§2, 11.1).
///
/// The lag is how late a woken task runs: each request's timestamps can be that late, so it
/// matters next to the requests it would distort, not as a fixed number. A fixed 5 ms made a
/// busy machine's noise (macOS CI: 5.06–5.38 ms; a 3-core machine with CPU hogs: 4–6 ms)
/// a saturated client beside parts of 250 ms (`lab://uplink`) and waits of 160 ms
/// (`lab://queueing -c 64`). At a tenth of the median request the lag moves a typical
/// request by at most a tenth; below 5 ms it is the scheduler's own noise, whatever the
/// requests (`lab://clean` serves in about a millisecond).
pub(crate) fn lag_limit_ms(median_request_ms: Option<f64>) -> f64 {
    median_request_ms
        .filter(|m| m.is_finite())
        .map_or(SATURATED_LAG_P99_MS, |m| {
            SATURATED_LAG_P99_MS.max(SATURATED_LAG_SHARE_RATIO * m)
        })
}

/// Whether the client was saturated (`report.self.client_saturated`): its CPU busy at
/// [`SATURATED_CPU_RATIO`] of the cores in use, or its scheduling lag p99 past
/// [`lag_limit_ms`] of the run's median request.
pub(crate) fn saturated(
    lag_p99_ms: Option<f64>,
    cpu_ratio: Option<f64>,
    median_request_ms: Option<f64>,
) -> bool {
    lag_p99_ms.is_some_and(|l| l > lag_limit_ms(median_request_ms))
        || cpu_ratio.is_some_and(|c| c >= SATURATED_CPU_RATIO)
}

/// The client's busy CPU as a share of the cores it can use (1 = all of them busy): the one
/// definition the capacity fit, the findings and the diagnosis read (11.1.1; 11.1 fitted the
/// process's CPU over the whole run against the machine's cores, and judged the findings on
/// the probe's).
///
/// It is the probe's measure (`cpu_ratio`: the process CPU over the measurement window, a
/// share of the cores in use, which are the runtime's workers bounded by the machine), and
/// only without a probe the process's CPU over the run as a share of the machine's cores.
pub(crate) fn cpu_busy_ratio(
    probe_cpu_ratio: Option<f64>,
    process: &crate::trace::ClientStats,
) -> f64 {
    probe_cpu_ratio.unwrap_or(process.cpu_ratio / process.cpu_cores.max(1) as f64)
}

/// The median time of the window's successful requests (ms), weighted by what each sampled
/// row stands for. Without request rows (`memory://`, `fs://`), the operations' service time:
/// an open loop's queue (`breakdown.queue_us`) is the schedule's lateness, which a lagging
/// client lengthens itself.
pub(crate) fn median_request_ms(
    reqs: &[crate::model::ReqRow],
    ops: &[crate::model::OpRow],
) -> Option<f64> {
    use crate::analysis::stats::weighted_quantile_us_ms;
    let weights: std::collections::HashMap<u64, f64> = ops
        .iter()
        .filter(|o| (o.weight() - 1.0).abs() > f64::EPSILON)
        .map(|o| (o.op_id(), o.weight()))
        .collect();
    let mut v: Vec<(u64, f64)> = reqs
        .iter()
        .filter(|q| q.t_us() >= 0 && !q.is_error())
        .map(|q| {
            (
                q.total_us(),
                weights.get(&q.op_id()).copied().unwrap_or(1.0),
            )
        })
        .collect();
    if v.is_empty() {
        v = ops
            .iter()
            .filter(|o| o.t_us() >= 0 && o.ok())
            .map(|o| {
                (
                    o.latency_us().saturating_sub(o.breakdown().queue_us),
                    o.weight(),
                )
            })
            .collect();
    }
    (!v.is_empty()).then(|| weighted_quantile_us_ms(&mut v, 0.5))
}

/// Resident memory now (Linux: `/proc/self/statm`; Windows: the working set; elsewhere the
/// peak, which is all the OS reports cheaply).
pub(crate) fn current_rss_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let s = std::fs::read_to_string("/proc/self/statm").ok()?;
        let pages: u64 = s.split_whitespace().nth(1)?.parse().ok()?;
        // SAFETY: sysconf has no preconditions.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        Some(pages * page.max(4096) as u64)
    }
    #[cfg(not(target_os = "linux"))]
    {
        super::procstat::usage().map(|u| u.rss_bytes)
    }
}

/// Peak resident memory of the process so far.
pub(crate) fn peak_rss_bytes() -> Option<u64> {
    #[cfg(windows)]
    {
        current_rss_bytes()
    }
    #[cfg(not(windows))]
    {
        super::procstat::usage().map(|u| u.rss_bytes)
    }
}

struct RuntimeMark {
    at: Instant,
    busy: Duration,
    workers: usize,
}

fn runtime_mark() -> Option<RuntimeMark> {
    let h = tokio::runtime::Handle::try_current().ok()?;
    let m = h.metrics();
    let workers = m.num_workers();
    #[cfg(target_has_atomic = "64")]
    let busy = (0..workers).map(|w| m.worker_total_busy_duration(w)).sum();
    #[cfg(not(target_has_atomic = "64"))]
    let busy = Duration::ZERO;
    Some(RuntimeMark {
        at: Instant::now(),
        busy,
        workers,
    })
}

/// Measures the client's health during a measurement window.
pub(crate) struct SelfProbe {
    stop: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<(Histogram<u64>, u64, u64)>,
    start: Instant,
    cpu0: Option<Duration>,
    rt0: Option<RuntimeMark>,
}

impl SelfProbe {
    /// Start probing (call when the measurement window opens, after warmup).
    pub(crate) fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let task = tokio::spawn(async move {
            let mut lag = Histogram::<u64>::new_with_bounds(1, 60_000_000, 3)
                .expect("valid histogram bounds");
            let mut queue_max = 0u64;
            let mut peak_rss = 0u64;
            let mut tick = tokio::time::interval(Duration::from_millis(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut n = 0u64;
            while !s.load(Ordering::Acquire) {
                let due = tick.tick().await;
                let late = Instant::now().saturating_duration_since(due.into_std());
                let _ = lag.record((late.as_micros() as u64).max(1));
                n += 1;
                if n.is_multiple_of(10)
                    && let Ok(h) = tokio::runtime::Handle::try_current()
                {
                    queue_max = queue_max.max(h.metrics().global_queue_depth() as u64);
                }
                if n.is_multiple_of(250)
                    && let Some(r) = current_rss_bytes()
                {
                    peak_rss = peak_rss.max(r);
                }
            }
            (lag, queue_max, peak_rss)
        });
        Self {
            stop,
            task,
            start: Instant::now(),
            cpu0: super::procstat::usage().map(|u| u.cpu),
            rt0: runtime_mark(),
        }
    }

    /// Stop probing and summarize. `observer_per_op_us` comes from the recorder.
    pub(crate) async fn finish(self, observer_per_op_us: Option<f64>) -> SelfObservation {
        let wall = self.start.elapsed();
        let cpu1 = super::procstat::usage().map(|u| u.cpu);
        let rt1 = runtime_mark();
        self.stop.store(true, Ordering::Release);
        let (lag, queue_max, peak_sampled) = self.task.await.unwrap_or_else(|_| {
            (
                Histogram::new_with_bounds(1, 60_000_000, 3).expect("valid histogram bounds"),
                0,
                0,
            )
        });
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let busy_ratio = match (&self.rt0, &rt1) {
            (Some(a), Some(b)) if b.workers > 0 && b.busy > Duration::ZERO => {
                let wall = b.at.saturating_duration_since(a.at).as_secs_f64();
                (wall > 0.0).then(|| {
                    (b.busy.saturating_sub(a.busy).as_secs_f64() / (wall * b.workers as f64))
                        .clamp(0.0, 1.0)
                })
            }
            _ => None,
        };
        // The cores the client can use: the runtime's workers (plus the blocking pool and the
        // timer, which rarely matter) bounded by the machine.
        let cores_in_use = rt1.as_ref().map_or(cores, |r| r.workers.clamp(1, cores));
        let cpu_ratio = match (self.cpu0, cpu1) {
            (Some(a), Some(b)) if wall.as_secs_f64() > 0.05 => {
                Some(b.saturating_sub(a).as_secs_f64() / (wall.as_secs_f64() * cores_in_use as f64))
            }
            _ => None,
        };
        let lag_p99_ms = (!lag.is_empty())
            .then(|| crate::trace::quantile::of_histogram(&lag, 0.99) as f64 / 1000.0);
        let current = current_rss_bytes();
        let peak = peak_rss_bytes()
            .into_iter()
            .chain(current)
            .chain((peak_sampled > 0).then_some(peak_sampled))
            .max();
        // The probe knows no request: this is the floor alone. The report decides against the
        // run's median request ([`saturated`], `SelfStats::from_observation`).
        let saturated = saturated(lag_p99_ms, cpu_ratio, None);
        SelfObservation {
            observer_per_op_us,
            runtime_busy_ratio: busy_ratio,
            runtime_workers_count: rt1.as_ref().map(|r| r.workers as u64),
            global_queue_depth_max_count: rt1.as_ref().map(|_| queue_max),
            sched_lag_p99_ms: lag_p99_ms,
            sched_lag_max_ms: (!lag.is_empty()).then(|| lag.max() as f64 / 1000.0),
            cpu_ratio,
            cores_in_use_count: cores_in_use as u64,
            rss_current_bytes: current,
            rss_peak_bytes: peak,
            client_saturated: saturated,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_idle_client_is_not_saturated_and_a_blocked_one_is() {
        let p = SelfProbe::start();
        tokio::time::sleep(Duration::from_millis(150)).await;
        let o = p.finish(Some(1.5)).await;
        assert_eq!(o.observer_per_op_us, Some(1.5));
        assert!(o.sched_lag_p99_ms.is_some());
        assert!(o.rss_current_bytes.unwrap_or(1) > 0);
        assert!(o.rss_peak_bytes >= o.rss_current_bytes);
        assert_eq!(o.runtime_workers_count, Some(2));

        // Both workers blocked: the 1 ms probe wakes late. Each blocker spins until both run,
        // then 360 ms more, never yielding: a blocker that yielded, or rounds spawned from this
        // (non-worker) thread, could share one worker while the other parked, and a loaded
        // machine read 0.46 busy. Spawned from outside the runtime, the second blocker waits in
        // the injection queue for the other worker, so the first's wait ends.
        let p = SelfProbe::start();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let running = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let block = || {
            let running = running.clone();
            tokio::spawn(async move {
                running.fetch_add(1, Ordering::AcqRel);
                while running.load(Ordering::Acquire) < 2 {
                    std::hint::spin_loop();
                }
                let t = Instant::now();
                while t.elapsed() < Duration::from_millis(360) {
                    std::hint::spin_loop();
                }
            })
        };
        let (a, b) = (block(), block());
        let _ = tokio::join!(a, b);
        // tokio publishes a worker's busy time when the worker parks: on a loaded machine the
        // worker that ran a blocker may not have parked yet, and its 360 ms read as idle (0.46).
        let m = tokio::runtime::Handle::current().metrics();
        let deadline = Instant::now() + Duration::from_secs(10);
        while (0..2).any(|w| m.worker_total_busy_duration(w) < Duration::from_millis(360))
            && Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let o = p.finish(None).await;
        assert!(o.sched_lag_max_ms.unwrap() > SATURATED_LAG_P99_MS, "{o:?}");
        assert!(o.client_saturated, "{o:?}");
        assert!(o.runtime_busy_ratio.unwrap() > 0.5, "{o:?}");
    }

    /// §2 (11.1): the lag counts against the run's own requests. A fixed 5 ms made macOS CI's
    /// noise floor (5.06–5.38 ms) a saturated client beside 250 ms parts; it now has to be a
    /// tenth of the median request, and never less than 5 ms. A busy CPU counts as before.
    #[test]
    fn saturation_is_relative_to_the_runs_requests() {
        // At the floor and past it, for requests of 10 ms.
        assert!(!saturated(Some(5.0), Some(0.1), Some(10.0)));
        assert!(saturated(Some(5.01), Some(0.1), Some(10.0)));
        // `lab://uplink` on 3 cores with hogs: 6 ms against parts of 260 ms.
        assert!(!saturated(Some(6.0), Some(0.1), Some(260.0)));
        assert!(saturated(Some(26.5), Some(0.1), Some(260.0)));
        assert_eq!(lag_limit_ms(Some(260.0)), 26.0);
        // No request measured: the floor.
        assert_eq!(lag_limit_ms(None), SATURATED_LAG_P99_MS);
        assert!(saturated(Some(5.5), None, None));
        // A busy CPU, whatever the lag.
        assert!(saturated(Some(0.5), Some(0.95), Some(260.0)));
        assert!(!saturated(None, None, None));
    }

    #[test]
    fn the_median_request_leaves_out_warmup_failures_and_open_loop_queue() {
        let req = |t_us: i64, total_us: u64, status: u16| {
            let mut q = crate::analysis::outliers::test_req(t_us, total_us);
            q.status = status;
            q
        };
        let reqs = vec![
            req(-5, 900_000, 200),
            req(1, 10_000, 200),
            req(2, 20_000, 200),
            req(3, 30_000, 200),
            req(4, 1_000, 500),
        ];
        assert_eq!(median_request_ms(&reqs, &[]), Some(20.0));
        // No request rows (`memory://`): the operations' service time.
        let op = |latency_us: u64, queue_us: u64| {
            let mut o = crate::analysis::simulate::tests::op(1, 0, latency_us);
            o.breakdown.queue_us = queue_us;
            o
        };
        let ops = vec![op(110_000, 100_000), op(12_000, 0), op(14_000, 4_000)];
        assert_eq!(median_request_ms(&[], &ops), Some(10.0));
        assert_eq!(median_request_ms(&[], &[]), None);
    }
}
