//! The units of the application's work, as the CLI and the app show them (15.0): how long each
//! takes, what it waits for, and the order of the operations in one of them.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::model::Run;
use crate::trace::{HELD_UP_FACTOR, HELD_UP_SHARE, UnitStats};

/// One operation of a unit, as a lane of its order chart.
#[derive(Clone, Debug, PartialEq)]
pub struct StepLane {
    /// `read.range`, `stat`, …
    pub verb: String,
    /// The object, numbered from 1 by first use in the unit.
    pub object: u32,
    pub start_ms: f64,
    pub duration_ms: f64,
    pub bytes: u64,
    /// A read sent only after another read had ended. It *may* have needed it: the trace shows
    /// the order, not the reason.
    pub waited: bool,
    /// It held the unit up: far slower than a typical operation, and a good part of the unit.
    pub slow: bool,
}

/// Where a label's mean unit spends its time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnitParts {
    /// With the storage, one slow operation aside.
    pub storage_ms: f64,
    /// What one slow operation took beyond a typical one.
    pub held_up_ms: f64,
    /// With no operation running: the application's own.
    pub own_ms: f64,
}

impl UnitParts {
    pub fn of(u: &UnitStats) -> Self {
        let storage = u.mean_ms * u.storage_ratio;
        let held_up_ms = u.held_up_ms_mean.min(storage);
        Self {
            storage_ms: storage - held_up_ms,
            held_up_ms,
            own_ms: (u.mean_ms - storage).max(0.0),
        }
    }
}

/// The order of the operations in one unit, near its label's median.
#[derive(Clone, Debug, PartialEq)]
pub struct UnitOrder {
    pub label: String,
    pub duration_ms: f64,
    /// In the order they started.
    pub lanes: Vec<StepLane>,
    pub left_out_count: u64,
}

impl UnitOrder {
    /// The example of `u`, when it has one with more than one operation.
    pub fn of(u: &UnitStats) -> Option<Self> {
        let e = u.example.as_ref().filter(|e| e.steps.len() > 1)?;
        let mut lanes: Vec<StepLane> = (e.steps.iter())
            .map(|s| StepLane {
                verb: s.verb.to_string(),
                object: s.key + 1,
                start_ms: s.start_ms,
                duration_ms: s.duration_ms,
                bytes: s.bytes,
                waited: false,
                slow: s.duration_ms >= HELD_UP_FACTOR * u.op_p50_ms
                    && s.duration_ms >= HELD_UP_SHARE * e.duration_ms
                    && u.op_p50_ms > 0.0,
            })
            .collect();
        mark_waited(&mut lanes);
        Some(Self {
            label: u.label.clone(),
            duration_ms: e.duration_ms,
            lanes,
            left_out_count: e.steps_left_out_count,
        })
    }
}

/// Mark what `waiting_reads_per_unit` counts (oprobe-trace's rule): in the longest chain of
/// operations that ran strictly one after another, each read that follows a read.
fn mark_waited(lanes: &mut [StepLane]) {
    let end = |l: &StepLane| l.start_ms + l.duration_ms;
    let mut by_end: Vec<usize> = (0..lanes.len()).collect();
    by_end.sort_by(|a, b| end(&lanes[*a]).total_cmp(&end(&lanes[*b])));
    let mut last: Option<(f64, bool)> = None;
    for i in by_end {
        let read = lanes[i].verb.starts_with("read");
        // The file rounds to a microsecond.
        if last.is_none_or(|(t, _)| lanes[i].start_ms >= t - 0.0015) {
            lanes[i].waited = read && last.is_some_and(|(_, r)| r);
            last = Some((end(&lanes[i]), read));
        }
    }
}

/// One interval of [`UnitPace`]: the units in progress on average over it, by what each
/// waited for. A unit's time is spread evenly over it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PaceInterval {
    pub t_s: f64,
    pub len_s: f64,
    /// An operation was running.
    pub storage_count: f64,
    /// Every operation that ran was waiting to be retried.
    pub retry_count: f64,
    /// None was: the application's own time.
    pub own_count: f64,
}

/// How many units of work the application runs at once, what they wait for, and whether one
/// starts when another is done (18.0).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UnitPace {
    pub intervals: Vec<PaceInterval>,
    /// Units in progress on average over the window.
    pub units_mean_count: f64,
    /// Shares of the units' time.
    pub storage_ratio: f64,
    pub retry_ratio: f64,
    pub own_ratio: f64,
    /// A unit starts when another is done: what makes one faster gives the application the next
    /// one sooner, and so a replay runs them. Otherwise they come at times of their own.
    /// Absent with too few units to tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow: Option<bool>,
}

impl UnitPace {
    /// The pace of `run`'s units over `(since, until)` seconds of its window. `None` when it
    /// has none, or was recorded by an oprobe-trace that did not say what they waited for.
    pub fn of(run: &Run, (since, until): (f64, f64)) -> Option<Self> {
        let window = until - since;
        let mut units: Vec<(u64, u64, [f64; 3])> = (run.units.iter())
            .filter(|u| !u.inner)
            .map(|u| {
                let storage = u.storage_us?;
                let part = |us: u64| us as f64 / u.latency_us.max(1) as f64;
                Some((
                    u.t_us.saturating_sub(u.latency_us),
                    u.latency_us,
                    [
                        part(storage.saturating_sub(u.retry_us)),
                        part(u.retry_us),
                        part(u.latency_us.saturating_sub(storage)),
                    ],
                ))
            })
            .collect::<Option<_>>()?;
        if units.is_empty() || window <= 0.0 {
            return None;
        }
        units.sort_by_key(|u| u.0);
        // Of a long recording the rows are a sample.
        let all: u64 = run.report.units.iter().map(|u| u.units_count).sum();
        let each = (all as f64 / run.units.len() as f64).max(1.0);
        let follow = (each < 1.01 && units.len() >= crate::replay::MIN_UNITS).then(|| {
            let spans: Vec<(u64, u64)> = units.iter().map(|u| (u.0, u.1)).collect();
            crate::replay::follows(&spans).is_some()
        });
        let step = super::insight::readable_step(window);
        let n = crate::model::normalize::columns(window, step);
        let mut sum = vec![[0.0f64; 3]; n];
        for (at, us, parts) in &units {
            let from = *at as f64 / 1e6 - since;
            let to = from + *us as f64 / 1e6;
            let first = (from / step).floor().max(0.0) as usize;
            for (i, acc) in sum.iter_mut().enumerate().skip(first) {
                let lo = i as f64 * step;
                let hi = if i + 1 == n { window } else { lo + step };
                if lo >= to {
                    break;
                }
                let s = (to.min(hi) - from.max(lo)).max(0.0) * each;
                for (x, part) in acc.iter_mut().zip(parts) {
                    *x += s * part;
                }
            }
        }
        let total = sum.iter().fold([0.0; 3], |mut t, s| {
            t.iter_mut().zip(s).for_each(|(t, s)| *t += s);
            t
        });
        let spent: f64 = total.iter().sum();
        if spent <= 0.0 {
            return None;
        }
        let intervals = (sum.iter().enumerate())
            .map(|(i, s)| {
                let lo = i as f64 * step;
                let len = if i + 1 == n { window - lo } else { step };
                PaceInterval {
                    t_s: since + lo,
                    len_s: len,
                    storage_count: s[0] / len,
                    retry_count: s[1] / len,
                    own_count: s[2] / len,
                }
            })
            .collect();
        Some(Self {
            intervals,
            units_mean_count: spent / window,
            storage_ratio: total[0] / spent,
            retry_ratio: total[1] / spent,
            own_ratio: total[2] / spent,
            follow,
        })
    }

    /// The pace on one line.
    pub fn line(&self) -> String {
        let pct = |x: f64| crate::util::percent(x, 0);
        format!(
            "{:.1} in progress on average: {} of their time with the storage, {} waiting for a retry, {} the application's own{}",
            self.units_mean_count,
            pct(self.storage_ratio),
            pct(self.retry_ratio),
            pct(self.own_ratio),
            match self.follow {
                Some(true) =>
                    "; each starts when another is done, so a faster one brings the next sooner",
                Some(false) => "; they start at times of their own",
                None => "",
            }
        )
    }
}

/// The labels whose units spend the most time first.
pub fn busiest(units: &[UnitStats]) -> Vec<&UnitStats> {
    let mut v: Vec<&UnitStats> = units.iter().collect();
    let spent = |u: &UnitStats| u.mean_ms * u.units_count as f64;
    v.sort_by(|a, b| spent(b).total_cmp(&spent(a)));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lane(verb: &str, start_ms: f64, duration_ms: f64) -> StepLane {
        StepLane {
            verb: verb.into(),
            object: 1,
            start_ms,
            duration_ms,
            bytes: 0,
            waited: false,
            slow: false,
        }
    }

    /// Two workers, each unit after its last: half its time backing off, a tenth its own.
    #[test]
    fn the_pace_says_how_many_run_and_what_they_wait_for() {
        let mut run = crate::store::runs::tests::sample_run("20261120-143005-a1b2", None);
        run.report.units.clear();
        run.units = (0..40u64)
            .map(|i| crate::trace::UnitRow {
                label: "scan".into(),
                t_us: (i / 2 + 1) * 100_000,
                latency_us: 100_000,
                slowest_op_us: 0,
                storage_us: Some(90_000),
                retry_us: 50_000,
                inner: false,
            })
            .collect();
        let p = UnitPace::of(&run, (0.0, 4.0)).unwrap();
        assert!(
            (p.units_mean_count - 1.0).abs() < 1e-6,
            "2 at once, half of 4 s"
        );
        assert_eq!(p.intervals.len(), 80);
        let first = &p.intervals[0];
        let near = |a: f64, b: f64| (a - b).abs() < 1e-6;
        assert!(near(first.storage_count, 0.8) && near(first.retry_count, 1.0));
        assert!(near(first.own_count, 0.2) && near(p.intervals[79].own_count, 0.0));
        assert!(near(p.retry_ratio, 0.5) && near(p.own_ratio, 0.1));
        assert_eq!(p.follow, Some(true));
        let part = UnitPace::of(&run, (1.0, 3.0)).unwrap();
        assert!(near(part.units_mean_count, 1.0) && near(part.intervals[0].t_s, 1.0));
        // One inside another is not one more at once; a file that does not say is none.
        run.units[0].inner = true;
        assert!(UnitPace::of(&run, (0.0, 4.0)).unwrap().units_mean_count < 0.99);
        run.units[1].storage_us = None;
        assert_eq!(UnitPace::of(&run, (0.0, 4.0)), None);
    }

    #[test]
    fn a_read_after_a_read_waited_and_reads_at_once_did_not() {
        let mut v = [
            lane("stat", 0.0, 10.0),
            lane("read.range", 10.1, 10.0),
            lane("read.range", 20.2, 10.0),
            lane("read.range", 20.2, 12.0),
            lane("write", 33.0, 5.0),
            lane("read.full", 39.0, 5.0),
        ];
        mark_waited(&mut v);
        let waited: Vec<bool> = v.iter().map(|l| l.waited).collect();
        assert_eq!(waited, [false, false, true, false, false, false]);
    }
}
