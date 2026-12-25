//! The recorded workload of a trace ([`crate::Config::record_workload`]): what the application
//! asked for, in order, so `oprobe run OPERATOR --replay FILE` can ask for it again. The rows
//! of a trace are a sample and carry no offsets; this is every operation from the window's
//! start, up to a bound.
//!
//! Off by default: the order, sizes and offsets of an application's reads describe its data.
//! Keys are numbered by first use, never named or hashed.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// One range of a read as the caller asked for it: `[offset, length]`. No offset: the last
/// `length` bytes; no length: to the end of the object, by a read whose end only its bytes
/// tell (a stream, or one that failed).
pub type RangeAsked = (Option<u64>, Option<u64>);

/// The most ranges one operation records; a read of more is replayed without the rest, and
/// says so ([`WorkloadOp::truncated`]).
pub const MAX_RANGES_PER_OP: usize = 1024;

/// One operation of a [`WorkloadLog`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(not(feature = "__internal"), non_exhaustive)]
pub struct WorkloadOp {
    /// Start, µs from the window start.
    pub t_us: u64,
    /// `read.full`, `read.range`, `write`, `write.multipart`, `stat`, `list`, …
    pub verb: String,
    /// The object, numbered by first use in this file.
    pub key: u32,
    /// Logical bytes read and written.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub bytes: u64,
    pub latency_us: u64,
    /// Backend requests issued.
    pub requests_count: u64,
    /// The error class of a failed operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// What a read asked for: adjacent ranges (the chunks of one read) are joined.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ranges: Vec<RangeAsked>,
    /// The read asked for more than [`MAX_RANGES_PER_OP`] ranges.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// The unit of the application's work it was part of ([`WorkloadLog::units`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<u32>,
}

/// One unit of the application's work ([`crate::label`]): the outermost, with all it did.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(not(feature = "__internal"), non_exhaustive)]
pub struct WorkloadUnit {
    pub label: String,
    /// Start, µs from the window start.
    pub t_us: u64,
    pub latency_us: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Every operation from the window's start, up to a bound.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(not(feature = "__internal"), non_exhaustive)]
pub struct WorkloadLog {
    /// The log is complete up to here (µs from the window start): the window's length, or the
    /// start of the first operation it misses (past the bound, or still running at the save).
    pub complete_us: u64,
    /// Operations that started in the window and were still running when the file was saved
    /// (they are not in `ops`).
    #[serde(default)]
    pub unfinished_count: u64,
    /// In order of their start.
    pub ops: Vec<WorkloadOp>,
    /// The units that ran whole within `complete_us`, in order of their start.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub units: Vec<WorkloadUnit>,
}

/// Records a [`WorkloadLog`].
#[derive(Debug)]
pub(crate) struct WorkloadRecorder {
    max_ops: usize,
    keys: HashMap<String, u32>,
    ops: Vec<WorkloadOp>,
    /// The unit of each operation, by its id (0: none).
    unit_of: Vec<u64>,
    units: Vec<(u64, WorkloadUnit)>,
    ranges: usize,
    /// The earliest start of an operation the bound left out.
    left_out_us: Option<u64>,
}

impl WorkloadRecorder {
    pub(crate) fn new(max_ops: usize) -> Self {
        Self {
            max_ops,
            keys: HashMap::new(),
            ops: Vec::new(),
            unit_of: Vec::new(),
            units: Vec::new(),
            ranges: 0,
            left_out_us: None,
        }
    }

    /// An operation completed. `key` is the trace's hashed key: only its number is kept.
    pub(crate) fn push(&mut self, mut op: WorkloadOp, key: &str, unit: Option<u64>) {
        if self.ops.len() >= self.max_ops {
            self.left_out_us = Some(self.left_out_us.map_or(op.t_us, |t| t.min(op.t_us)));
            return;
        }
        let next = self.keys.len() as u32;
        op.key = match self.keys.get(key) {
            Some(k) => *k,
            None => {
                self.keys.insert(key.to_owned(), next);
                next
            }
        };
        op.ranges = joined(op.ranges);
        self.ranges += op.ranges.len();
        self.ops.push(op);
        self.unit_of.push(unit.unwrap_or(0));
    }

    /// Unit `id` ran to its end.
    pub(crate) fn push_unit(&mut self, id: u64, label: &str, t_us: u64, latency_us: u64) {
        if self.units.len() < self.max_ops {
            let label = label.to_owned();
            let unit = WorkloadUnit {
                label,
                t_us,
                latency_us,
            };
            self.units.push((id, unit));
        }
    }

    /// An upper bound of the log's size in a file, from its counts.
    pub(crate) fn json_len(&self) -> u64 {
        128 + self.ops.len() as u64 * 165
            + self.ranges as u64 * 32
            + self.units.len() as u64 * 340
    }

    /// The log of a window of `window_us`; `unfinished_us` holds the starts of its operations
    /// still running. The slowest are the likeliest to be among them: past the first of them,
    /// a replay would be of the fast ones alone.
    pub(crate) fn log(&self, window_us: u64, unfinished_us: &[u64]) -> WorkloadLog {
        let missed = self.left_out_us.iter().chain(unfinished_us).min();
        let complete_us = missed.map_or(window_us, |t| window_us.min(*t));
        // A unit the log holds a part of is none: its operations stand on their own.
        let mut units: Vec<&(u64, WorkloadUnit)> = self
            .units
            .iter()
            .filter(|(_, u)| u.t_us.saturating_add(u.latency_us) <= complete_us)
            .collect();
        units.sort_by_key(|(id, u)| (u.t_us, *id));
        let number: HashMap<u64, u32> = units.iter().map(|(id, _)| *id).zip(0..).collect();
        let mut ops: Vec<WorkloadOp> = self
            .ops
            .iter()
            .zip(&self.unit_of)
            .filter(|(o, _)| o.t_us <= complete_us)
            .map(|(o, unit)| WorkloadOp {
                unit: number.get(unit).copied(),
                ..o.clone()
            })
            .collect();
        ops.sort_by_key(|o| o.t_us);
        WorkloadLog {
            complete_us,
            unfinished_count: unfinished_us.len() as u64,
            ops,
            units: units.into_iter().map(|(_, u)| u.clone()).collect(),
        }
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::new(self.max_ops);
    }
}

/// The ranges in offset order, adjacent and overlapping ones joined: a read OpenDAL split into
/// chunks is the one range its caller asked for.
fn joined(mut ranges: Vec<RangeAsked>) -> Vec<RangeAsked> {
    ranges.sort_unstable();
    let mut out: Vec<RangeAsked> = Vec::with_capacity(ranges.len());
    for r in ranges {
        let last = out.last_mut();
        match (last, r) {
            (Some((Some(o), len)), (Some(at), n))
                if len.is_none_or(|l| at <= o.saturating_add(l)) =>
            {
                let end = |at: u64, n: Option<u64>| n.map(|n| at.saturating_add(n));
                *len = match (end(*o, *len), end(at, n)) {
                    (Some(a), Some(b)) => Some(a.max(b) - *o),
                    _ => None,
                };
            }
            (Some(last), r) if *last == r => {}
            _ => out.push(r),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chunks_of_one_read_are_one_range() {
        let r = |o, n| (Some(o), Some(n));
        assert_eq!(joined(vec![r(8, 8), r(0, 8), r(16, 4)]), [r(0, 20)]);
        assert_eq!(joined(vec![r(0, 8), r(64, 8)]), [r(0, 8), r(64, 8)]);
        // The retry of a chunk asks for it again.
        assert_eq!(joined(vec![r(0, 8), r(0, 8)]), [r(0, 8)]);
        assert_eq!(joined(vec![r(0, 8), (Some(8), None)]), [(Some(0), None)]);
        assert_eq!(joined(vec![(None, Some(8))]), [(None, Some(8))]);
    }

    #[test]
    fn a_full_log_says_up_to_when_it_is_complete() {
        let mut w = WorkloadRecorder::new(2);
        let op = |t_us| WorkloadOp {
            t_us,
            verb: "stat".into(),
            key: 0,
            bytes: 0,
            latency_us: 1,
            requests_count: 1,
            error: None,
            ranges: Vec::new(),
            truncated: false,
            unit: None,
        };
        // Completion order: the one started at 5 is left out, so 9 is past the complete part.
        for (t, key) in [(9, "b"), (1, "a"), (5, "a"), (20, "a")] {
            w.push(op(t), key, None);
        }
        let log = w.log(100, &[]);
        assert_eq!(log.complete_us, 5);
        assert_eq!(log.ops.iter().map(|o| o.t_us).collect::<Vec<_>>(), [1]);
        assert_eq!(log.ops[0].key, 1, "numbered by first use");
        // An operation still running at the save is missing too.
        let log = w.log(100, &[3, 0]);
        assert_eq!((log.complete_us, log.unfinished_count), (0, 2));
        assert!(log.ops.is_empty());
        assert_eq!(w.log(100, &[50]).complete_us, 5);
        w.reset();
        assert_eq!(w.log(100, &[]).complete_us, 100);
        // A unit is whole or none: 8 ends past what the log holds, 9 never ended.
        let mut w = WorkloadRecorder::new(10);
        for (t, unit) in [(1, Some(7)), (2, Some(8)), (3, Some(9)), (4, None), (5, Some(7))] {
            w.push(op(t), "a", unit);
        }
        w.push_unit(8, "scan", 2, 60);
        w.push_unit(7, "scan", 0, 20);
        let log = w.log(100, &[50]);
        assert_eq!((log.units.len(), log.units[0].t_us), (1, 0));
        let units: Vec<_> = log.ops.iter().map(|o| o.unit).collect();
        assert_eq!(units, [Some(0), None, None, None, Some(0)]);
    }
}
