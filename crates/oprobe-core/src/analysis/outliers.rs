//! The stages of one backend request: the one name of each stage, shared by the findings,
//! `show --by stage` and the tail split.

use crate::model::ReqRow;

/// A stage of one backend request, in the order a request goes through them
/// (docs/concepts.md). Every consumer names a stage through this type: the findings, the
/// attribution, `show --by stage` and the tail split.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Stage {
    /// Waiting for an in-flight permit or a connection.
    Queue,
    /// DNS, TCP, proxy CONNECT and TLS of a new connection.
    Connect,
    /// Sending the request (its body included).
    Send,
    /// Waiting for the first byte of the response.
    Ttfb,
    /// Receiving the response body.
    Body,
    /// The body waiting for the caller to consume it.
    Stall,
}

impl Stage {
    pub(crate) const ALL: [Stage; 6] = [
        Stage::Queue,
        Stage::Connect,
        Stage::Send,
        Stage::Ttfb,
        Stage::Body,
        Stage::Stall,
    ];

    /// The stage's one name: a `--by stage` group, a `stage` attribution value, a tail-split
    /// key. It is the name of the stage's field in the report (`stages.body`).
    pub(crate) fn name(self) -> &'static str {
        match self {
            Stage::Queue => "queue",
            Stage::Connect => "connect",
            Stage::Send => "send",
            Stage::Ttfb => "ttfb",
            Stage::Body => "body",
            Stage::Stall => "stall",
        }
    }

    /// The time `r` spent in this stage (µs).
    pub(crate) fn us(self, r: &ReqRow) -> u64 {
        match self {
            Stage::Queue => r.queue_us(),
            Stage::Connect => r.connect_us(),
            Stage::Send => r.send_us(),
            Stage::Ttfb => r.ttfb_us(),
            Stage::Body => r.body_us(),
            Stage::Stall => r.stall_us(),
        }
    }

    /// The stage that dominated a request's time (the later stage of equals; the time to
    /// first byte for a request that recorded no stage).
    pub(crate) fn dominant(r: &ReqRow) -> Stage {
        Stage::ALL
            .into_iter()
            .filter(|s| s.us(r) > 0)
            .max_by_key(|s| s.us(r))
            .unwrap_or(Stage::Ttfb)
    }
}

/// A request row for tests (GetObject, 200, warm, 1 KiB down).
#[cfg(test)]
pub(crate) fn test_req(t_us: i64, total_us: u64) -> ReqRow {
    use std::borrow::Cow;
    ReqRow {
        t_us,
        op_id: 1,
        attempt: 1,
        api: crate::trace::Api::GetObject,
        service_op: None,
        method: Cow::Borrowed("GET"),
        status: 200,
        protocol: crate::model::WireProtocol::H1,
        reused: true,
        conn_id: 1,
        remote: Some("10.0.0.1:443".parse().unwrap()),
        queue_us: 0,
        dns_us: 0,
        tcp_us: 0,
        proxy_us: 0,
        tls_us: 0,
        send_us: 10,
        ttfb_us: total_us.saturating_sub(10),
        body_us: 0,
        stall_us: 0,
        total_us,
        bytes_up: 0,
        bytes_down: 1024,
        request_id: None,
        retry_after_ms: None,
        error_code: None,
        error: None,
        tls: None,
        tcp: None,
        detail: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// K2-3: one name per stage for every consumer.
    #[test]
    fn a_stage_has_one_name() {
        let names: Vec<&str> = Stage::ALL.iter().map(|s| s.name()).collect();
        assert_eq!(names, ["queue", "connect", "send", "ttfb", "body", "stall"]);
        let mut r = test_req(0, 9_000);
        assert_eq!(Stage::dominant(&r), Stage::Ttfb);
        (r.ttfb_us, r.body_us) = (1_000, 7_990);
        assert_eq!(Stage::dominant(&r), Stage::Body);
        assert_eq!(Stage::Body.us(&r), 7_990);
        (r.tcp_us, r.tls_us) = (5_000, 4_000);
        assert_eq!(Stage::dominant(&r), Stage::Connect);
        // A request that recorded no stage waited for its answer.
        let mut none = test_req(0, 0);
        (none.send_us, none.ttfb_us) = (0, 0);
        assert_eq!(Stage::dominant(&none), Stage::Ttfb);
    }
}
