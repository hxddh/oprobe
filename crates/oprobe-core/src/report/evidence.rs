//! The rows behind a number: the operations or the requests of a run a [`Query`] names, in the
//! order it asks for. The app's evidence table shows them, whichever number was pressed: a
//! finding ([`Query::of_finding`]), a heatmap cell, an API, a selected time range, or none (every
//! row).
//!
//! Only rows are listed: when the run kept a share of its rows, these are the kept ones
//! ([`Found::sampled`]).

use std::collections::HashMap;

use crate::model::{OpRow, ReqRow, Run};

/// What a table lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Of {
    #[default]
    Operations,
    Requests,
}

/// Which rows of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Only {
    #[default]
    All,
    /// Failed: an operation that returned an error, a request without a good answer.
    Failed,
    /// Answered 429 or 503 (an operation: at least one of its requests).
    Throttled,
    /// An operation sent again; a request that is a later attempt.
    Retried,
    /// Requests that opened a connection, the warm-up's too, as `cold_connections` counts them
    /// (operations: none).
    Dialed,
}

/// What the rows are sorted by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Sort {
    Start,
    Key,
    /// The verb of an operation, the API of a request.
    Kind,
    /// An operation's latency, a request's time from sent to done.
    #[default]
    Time,
    /// A request's time to first byte (an operation: its latency).
    Ttfb,
    Bytes,
    Attempts,
    /// A request's HTTP status (an operation: failed ones apart).
    Status,
}

/// The rows to list, and their order.
#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub of: Of,
    /// The verb of the operations, or the API of the requests (`None`: every one).
    pub kind: Option<String>,
    pub only: Only,
    /// Part of the key, in any case (empty: every key).
    pub key: String,
    /// Started in `[a, b)`, seconds into the window (`None`: the window).
    pub range_s: Option<(f64, f64)>,
    /// Took `[a, b)` milliseconds.
    pub took_ms: Option<(f64, f64)>,
    pub sort: Sort,
    pub descending: bool,
}

impl Default for Query {
    /// Every operation, slowest first.
    fn default() -> Self {
        Self {
            of: Of::Operations,
            kind: None,
            only: Only::All,
            key: String::new(),
            range_s: None,
            took_ms: None,
            sort: Sort::Time,
            descending: true,
        }
    }
}

impl Query {
    /// The rows a finding was made from, those that show it best first: `None` when no set of
    /// rows does (a finding about the order of reads, the client, or the run itself). `op_ids`
    /// are its examples.
    pub fn of_finding(run: &Run, code: &str, op_ids: &[u64]) -> Option<Self> {
        let requests = |only, sort| Self {
            of: Of::Requests,
            only,
            sort,
            ..Self::default()
        };
        // The verb of its slowest example.
        let verb = || {
            op_ids
                .iter()
                .find_map(|id| run.op(*id))
                .map(|o| o.verb().to_string())
        };
        let q = match code {
            // Retries may have recovered every operation: then only requests failed.
            "errors" => {
                if run.ops.iter().all(OpRow::ok) {
                    requests(Only::Failed, Sort::Time)
                } else {
                    Self {
                        only: Only::Failed,
                        ..Self::default()
                    }
                }
            }
            // Also raised for a service that queues without refusing: then what waited longest
            // for its first byte shows it.
            "throttling" | "rate_limit" | "key_limit" => {
                if run.reqs.iter().any(ReqRow::is_throttle) {
                    requests(Only::Throttled, Sort::Time)
                } else {
                    requests(Only::All, Sort::Ttfb)
                }
            }
            "tail_stragglers" => requests(Only::All, Sort::Ttfb),
            "hung_requests" => requests(Only::All, Sort::Time),
            "cold_connections" => requests(Only::Dialed, Sort::Time),
            "bandwidth_cap" => requests(Only::All, Sort::Bytes),
            "slow_multipart" | "metadata_cost" | "small_ranges" => Self {
                kind: Some(verb()?),
                ..Self::default()
            },
            "repeated_reads" => Self {
                kind: Some(verb()?),
                sort: Sort::Key,
                descending: false,
                ..Self::default()
            },
            _ => return None,
        };
        Some(q)
    }

    /// The rows of `run` it names, in its order (equal rows by their start).
    pub fn find(&self, run: &Run) -> Found {
        let op_at: HashMap<u64, u32> = match self.of {
            Of::Operations => HashMap::new(),
            Of::Requests => run
                .ops
                .iter()
                .enumerate()
                .map(|(i, o)| (o.op_id(), i as u32))
                .collect(),
        };
        let text = self.key.trim().to_lowercase();
        let s = &run.report.sampling;
        let mut found = Found {
            of: self.of,
            rows: Vec::new(),
            op_at,
            sampled: s.seen_ops_count > 0 && s.kept_ops_count < s.seen_ops_count,
        };
        let has_text = |key: &str| text.is_empty() || key.to_lowercase().contains(&text);
        match self.of {
            Of::Operations => {
                found.rows = pick(&run.ops, |o| {
                    self.started(o.t_us())
                        && self.took(o.latency_us())
                        && self.kind.as_deref().is_none_or(|k| o.verb() == k)
                        && match self.only {
                            Only::All => true,
                            Only::Failed => !o.ok(),
                            Only::Throttled => o.throttled(),
                            Only::Retried => o.attempts() > 1,
                            Only::Dialed => false,
                        }
                        && has_text(o.key())
                });
                let at = |i: &u32| &run.ops[*i as usize];
                self.order(
                    &mut found.rows,
                    |i| at(i).t_us(),
                    |i| {
                        let o = at(i);
                        match self.sort {
                            Sort::Start => By::Num(o.t_us()),
                            Sort::Key => By::Text(o.key()),
                            Sort::Kind => By::Text(o.verb()),
                            Sort::Time | Sort::Ttfb => By::Num(o.latency_us() as i64),
                            Sort::Bytes => By::Num(o.bytes() as i64),
                            Sort::Attempts => By::Num(i64::from(o.attempts())),
                            Sort::Status => By::Num(i64::from(!o.ok())),
                        }
                    },
                );
            }
            Of::Requests => {
                let key = |q: &ReqRow| found.key(run, q);
                let rows = pick(&run.reqs, |q| {
                    self.started(q.t_us())
                        && self.took(q.total_us())
                        && self
                            .kind
                            .as_deref()
                            .is_none_or(|k| q.api().label() == k || q.api_name() == k)
                        && match self.only {
                            Only::All => true,
                            Only::Failed => q.is_error(),
                            Only::Throttled => q.is_throttle(),
                            Only::Retried => q.attempt() > 1,
                            Only::Dialed => dialed(q),
                        }
                        && has_text(key(q))
                });
                let mut rows = rows;
                let at = |i: &u32| &run.reqs[*i as usize];
                self.order(
                    &mut rows,
                    |i| at(i).t_us(),
                    |i| {
                        let q = at(i);
                        match self.sort {
                            Sort::Start => By::Num(q.t_us()),
                            Sort::Key => By::Text(key(q)),
                            Sort::Kind => By::Text(q.api().label()),
                            Sort::Time => By::Num(q.total_us() as i64),
                            Sort::Ttfb => By::Num(q.ttfb_us() as i64),
                            Sort::Bytes => By::Num((q.bytes_up() + q.bytes_down()) as i64),
                            Sort::Attempts => By::Num(i64::from(q.attempt())),
                            Sort::Status => By::Num(i64::from(q.status())),
                        }
                    },
                );
                found.rows = rows;
            }
        }
        found
    }

    /// Started in the range. Without one, a request of the warm-up (before the window) is not
    /// listed, as no number of the report counts it, but for the connections opened then.
    fn started(&self, t_us: i64) -> bool {
        match self.range_s {
            Some((a, b)) => t_us >= (a * 1e6) as i64 && t_us < (b * 1e6) as i64,
            None => self.of == Of::Operations || t_us >= 0 || self.only == Only::Dialed,
        }
    }

    fn took(&self, us: u64) -> bool {
        self.took_ms
            .is_none_or(|(a, b)| us as f64 >= a * 1000.0 && (us as f64) < b * 1000.0)
    }

    fn order<'a>(
        &self,
        rows: &mut [u32],
        start: impl Fn(&u32) -> i64,
        by: impl Fn(&u32) -> By<'a>,
    ) {
        rows.sort_by(|a, b| {
            let o = by(a).cmp(&by(b));
            let o = if self.descending { o.reverse() } else { o };
            o.then_with(|| start(a).cmp(&start(b)))
        });
    }
}

/// A sort key: numbers, or text.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum By<'a> {
    Num(i64),
    Text(&'a str),
}

fn pick<T>(rows: &[T], keep: impl Fn(&T) -> bool) -> Vec<u32> {
    rows.iter()
        .enumerate()
        .filter(|(_, r)| keep(r))
        .map(|(i, _)| i as u32)
        .collect()
}

/// The request opened its connection (unknown through a transport the layer only wraps).
fn dialed(q: &ReqRow) -> bool {
    !q.reused() && !q.connection_unobserved() && q.connect_us() > 0
}

/// The rows a [`Query`] found: positions in the run's rows, so a table of all of a big run's
/// makes only the lines in view ([`Found::lines`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    of: Of,
    rows: Vec<u32>,
    /// Where each operation is (requests show their operation's key).
    op_at: HashMap<u64, u32>,
    /// The run kept only a share of its rows: these are the kept ones.
    pub sampled: bool,
}

impl Found {
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The operation of row `i` (0: a request sent outside any).
    pub fn op_id(&self, run: &Run, i: usize) -> Option<u64> {
        let at = *self.rows.get(i)? as usize;
        Some(match self.of {
            Of::Operations => run.ops.get(at)?.op_id(),
            Of::Requests => run.reqs.get(at)?.op_id(),
        })
    }

    /// The lines of rows `[from, to)`.
    pub fn lines(&self, run: &Run, from: usize, to: usize) -> Vec<Line> {
        let to = to.min(self.rows.len());
        self.rows[from.min(to)..to]
            .iter()
            .map(|i| match self.of {
                Of::Operations => Line::of_op(&run.ops[*i as usize]),
                Of::Requests => {
                    let q = &run.reqs[*i as usize];
                    Line::of_req(q, self.key(run, q))
                }
            })
            .collect()
    }

    /// The key of the operation that sent `q` (empty when its row was not kept).
    fn key<'a>(&self, run: &'a Run, q: &ReqRow) -> &'a str {
        self.op_at
            .get(&q.op_id())
            .map_or("", |i| run.ops[*i as usize].key())
    }
}

/// One operation or request as the table shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub op_id: u64,
    pub key: String,
    /// The verb, or the API.
    pub kind: String,
    /// Start, µs from the window start.
    pub t_us: i64,
    /// An operation's latency, a request's total time.
    pub took_us: u64,
    /// Requests only.
    pub ttfb_us: Option<u64>,
    /// Logical bytes of an operation, the bodies of a request, both ways.
    pub bytes: u64,
    /// 1 + an operation's retries, or which attempt the request was.
    pub attempts: u32,
    /// An operation's requests.
    pub requests: Option<u32>,
    /// A request's HTTP status (0: no response).
    pub status: Option<u16>,
    pub ok: bool,
    /// Why it failed: the provider's code (`SlowDown`), else oprobe's (`net.timeout`).
    pub error: Option<String>,
}

impl Line {
    fn of_op(o: &OpRow) -> Self {
        Self {
            op_id: o.op_id(),
            key: o.key().to_owned(),
            kind: o.verb().to_string(),
            t_us: o.t_us(),
            took_us: o.latency_us(),
            ttfb_us: None,
            bytes: o.bytes(),
            attempts: o.attempts(),
            requests: Some(o.requests()),
            status: None,
            ok: o.ok(),
            error: o.error_code().map(|c| c.as_str().to_owned()),
        }
    }

    fn of_req(q: &ReqRow, key: &str) -> Self {
        Self {
            op_id: q.op_id(),
            key: key.to_owned(),
            kind: q.api().label().to_owned(),
            t_us: q.t_us(),
            took_us: q.total_us(),
            ttfb_us: Some(q.ttfb_us()),
            bytes: q.bytes_up() + q.bytes_down(),
            attempts: q.attempt(),
            requests: None,
            status: Some(q.status()),
            ok: !q.is_error(),
            error: q
                .detail()
                .and_then(|d| d.error_code.clone())
                .or_else(|| q.error_code().map(|c| c.as_str().to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::range::tests::run;
    use super::*;

    fn found(q: &Query) -> (Run, Found) {
        let run = run();
        let f = q.find(&run);
        (run, f)
    }

    fn requests(only: Only) -> Query {
        Query {
            of: Of::Requests,
            only,
            ..Query::default()
        }
    }

    #[test]
    fn every_row_is_listed_and_filters_narrow_them() {
        let (run, all) = found(&Query::default());
        assert_eq!(all.len(), run.ops.len());
        assert_eq!(requests(Only::All).find(&run).len(), run.reqs.len());
        let only = |only| {
            let q = Query {
                only,
                ..Query::default()
            };
            q.find(&run).len()
        };
        assert_eq!(only(Only::Failed), 1);
        assert_eq!(only(Only::Throttled), 20);
        assert_eq!(only(Only::Retried), 20);
        assert_eq!(only(Only::Dialed), 0);
        assert_eq!(requests(Only::Throttled).find(&run).len(), 20);
        assert_eq!(requests(Only::Retried).find(&run).len(), 20);
        let q = Query {
            key: " K9 ".into(),
            ..requests(Only::All)
        };
        // k9 and k90 to k99, the two throttled ones (k90, k95) twice.
        assert_eq!(q.find(&run).len(), 13);
    }

    #[test]
    fn rows_sort_both_ways_and_equal_ones_by_their_start() {
        for sort in [
            Sort::Start,
            Sort::Key,
            Sort::Kind,
            Sort::Time,
            Sort::Ttfb,
            Sort::Bytes,
            Sort::Attempts,
            Sort::Status,
        ] {
            for of in [Of::Operations, Of::Requests] {
                let q = |descending| Query {
                    of,
                    sort,
                    descending,
                    ..Query::default()
                };
                let (run, up) = found(&q(false));
                let down = q(true).find(&run);
                assert_eq!(up.len(), down.len());
                let key = |l: &Line| match sort {
                    Sort::Start => (l.t_us, String::new()),
                    Sort::Key => (0, l.key.clone()),
                    Sort::Kind => (0, l.kind.clone()),
                    Sort::Ttfb if of == Of::Requests => (l.ttfb_us.unwrap() as i64, String::new()),
                    Sort::Time | Sort::Ttfb => (l.took_us as i64, String::new()),
                    Sort::Bytes => (l.bytes as i64, String::new()),
                    Sort::Attempts => (i64::from(l.attempts), String::new()),
                    Sort::Status => (l.status.map_or(i64::from(!l.ok), i64::from), String::new()),
                };
                for (f, up) in [(&up, true), (&down, false)] {
                    let lines = f.lines(&run, 0, usize::MAX);
                    for w in lines.windows(2) {
                        let (a, b) = (key(&w[0]), key(&w[1]));
                        assert!(if up { a <= b } else { a >= b }, "{sort:?} {of:?} {up}");
                        if a == b {
                            assert!(w[0].t_us <= w[1].t_us, "{sort:?} {of:?} {up}");
                        }
                    }
                }
            }
        }
    }

    /// Every finding either names the rows it was made from or has none: a new code is decided
    /// here.
    #[test]
    fn every_finding_says_which_rows_show_it() {
        let run = run();
        for code in crate::analysis::catalog::codes() {
            let q = Query::of_finding(&run, code, &[61, 62]);
            let none = matches!(code, "serial_reads" | "client_bound" | "invalid_run");
            assert_eq!(q.is_none(), none, "{code}");
        }
        let failed = Query::of_finding(&run, "errors", &[]).unwrap().find(&run);
        assert_eq!(failed.lines(&run, 0, 9)[0].key, "k61");
        let refused = Query::of_finding(&run, "rate_limit", &[]).unwrap();
        assert!(
            refused
                .find(&run)
                .lines(&run, 0, 99)
                .iter()
                .all(|l| l.status == Some(503))
        );
        // Every operation succeeded after retries: the requests that failed show it.
        let mut recovered = run.clone();
        recovered.ops.iter_mut().for_each(|o| o.ok = true);
        recovered.reqs[7].status = 500;
        let q = Query::of_finding(&recovered, "errors", &[]).unwrap();
        assert_eq!((q.of, q.only), (Of::Requests, Only::Failed));
        let lines = q.find(&recovered).lines(&recovered, 0, 99);
        assert!(lines.iter().any(|l| l.status == Some(500)));
        // Connections opened during the warm-up are the finding's too; its other requests are
        // no number's.
        let mut dialed = run.clone();
        let q = &mut dialed.reqs[0];
        (q.t_us, q.reused, q.tcp_us) = (-500_000, false, 900);
        let q = Query::of_finding(&dialed, "cold_connections", &[]).unwrap();
        assert_eq!(q.find(&dialed).len(), 1);
        assert_eq!(
            requests(Only::All).find(&dialed).len(),
            dialed.reqs.len() - 1
        );
        // Nothing was refused: the service queues, and the longest waits show it.
        let mut queued = run.clone();
        queued.reqs.iter_mut().for_each(|q| q.status = 200);
        let q = Query::of_finding(&queued, "throttling", &[]).unwrap();
        assert_eq!((q.only, q.sort), (Only::All, Sort::Ttfb));
    }
}
