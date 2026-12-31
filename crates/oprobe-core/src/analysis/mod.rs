//! Interpretation of measurements: findings and their remedies, the limit models they rest on
//! (capacity, hypotheses, limit fitting), outlier attribution, trace replays, time segments,
//! re-slicing (`show --by`) and the statistics prove decides with.

pub mod capacity;
pub mod catalog;
pub(crate) mod censoring;
pub mod change;
pub mod diagnosis;
pub mod findings;
pub mod hints;
pub(crate) mod hypothesis;
pub(crate) mod limits;
pub(crate) mod outliers;
pub(crate) mod segments;
pub(crate) mod simulate;
pub mod slice;
pub(crate) mod stats;
pub mod steady;
pub(crate) mod verdict;
