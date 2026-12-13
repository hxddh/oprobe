//! Competing limit models (design v5 §4): `capacity.hypotheses`.
//!
//! [`super::limits::fit`] fits the limit models side by side and selects one by penalised
//! likelihood; this module holds their shape and the helpers advice reads them with
//! ([`selected`], [`asserted`]).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::capacity::Confidence;

/// The kind of limit a hypothesis asserts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HypothesisKind {
    /// The service accepts a number of requests in flight (`ceiling`).
    InflightLimit,
    /// A token bucket: requests per second (`rps`, `burst`).
    RateLimit,
    /// A per-key or per-prefix rate (`key`, `rps`).
    KeyLimit,
    /// Latency grows with in-flight requests (`service_ms`, `servers`).
    Queueing,
    /// Aggregate bytes per second flat across streams (`bytes_per_s`).
    BandwidthCap,
    /// The client itself is saturated (CPU, scheduling lag).
    ClientBound,
    /// The limit changes over the run (change points).
    TimeVarying,
    /// No limit was reached.
    #[default]
    None,
}

impl HypothesisKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::InflightLimit => "in-flight limit",
            Self::RateLimit => "rate limit",
            Self::KeyLimit => "per-key limit",
            Self::Queueing => "queueing",
            Self::BandwidthCap => "bandwidth cap",
            Self::ClientBound => "client-bound",
            Self::TimeVarying => "time-varying limit",
            Self::None => "no limit",
        }
    }
}

/// The direction of the bodies a [`HypothesisKind::BandwidthCap`] was fitted on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// Response bodies (`bytes_down` over the body stage).
    Download,
    /// Request bodies (`bytes_up` over the send stage): an uplink at its capacity.
    Upload,
}

/// The parameters of a limit model (the ones its kind uses are set).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HypothesisParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ceiling_inflight_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests_per_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_count: Option<u64>,
    /// The key or prefix of a [`HypothesisKind::KeyLimit`] (the hottest one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Share of the requests that went to `key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_share_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub servers_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_per_s: Option<f64>,
    /// Which bodies share `bytes_per_s` (a bandwidth cap).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<Direction>,
    /// Seconds into the window where a [`HypothesisKind::TimeVarying`] limit changed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub change_points_s: Vec<f64>,
    /// The rate of each segment between change points (requests per second).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segment_requests_per_s: Vec<f64>,
}

/// One fitted limit model.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Hypothesis {
    pub kind: HypothesisKind,
    pub params: HypothesisParams,
    /// Log-likelihood of the data under the model (absent until fitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_likelihood: Option<f64>,
    /// Bayesian information criterion `−2·LL + k·ln n` (lower is better; selection score).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bic: Option<f64>,
    /// Why the model fits, in words.
    #[serde(default)]
    pub evidence: Vec<String>,
    pub confidence: Confidence,
    /// Share of the throttled (or slowed) requests the model explains.
    pub explains_ratio: f64,
    /// The chosen hypothesis (at most one).
    pub selected: bool,
}

/// The selected hypothesis, if any.
pub(crate) fn selected(hs: &[Hypothesis]) -> Option<&Hypothesis> {
    hs.iter().find(|h| h.selected)
}

/// The selected hypothesis when it is confident enough to act on (medium or high): no limit
/// is asserted below medium confidence (design v5 §4).
pub(crate) fn asserted(hs: &[Hypothesis]) -> Option<&Hypothesis> {
    selected(hs).filter(|h| h.confidence >= Confidence::Medium)
}
