//! The units of the application's work, as the CLI and the app show them (15.0): how long each
//! takes, what it waits for, and the order of the operations in one of them.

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
