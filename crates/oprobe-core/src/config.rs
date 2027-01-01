//! The profile of a run: the operator under test ([`crate::operator::OperatorSpec`]), the
//! workload and the SLA; and the service targets an operator URL resolves to ([`TargetSpec`]).

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};

pub(crate) use crate::engine::schedule::{Arrivals, RateShape, SizeDist};
use crate::net::HttpVersion;
use crate::util::{ByteSize, HumanDuration};

/// A typed `usage.invalid_argument` error (values given as flags, tool arguments or in a
/// profile; [`Profile::load`] re-codes them `config.invalid`).
fn invalid(msg: impl Into<String>) -> anyhow::Error {
    crate::input::invalid(msg).into()
}

/// Defaults of `oprobe prove` (design v6 §8 "Prove").
pub mod prove_defaults {
    /// Measurement window of one trial (sizing and A/B).
    pub(crate) const TRIAL_DURATION: &str = "1s";
    /// Warmup of one trial.
    pub(crate) const TRIAL_WARMUP: &str = "300ms";
    /// Share of throttled requests a sized value may cause (`--max-throttle`).
    pub(crate) const MAX_THROTTLE_RATIO: f64 = 0.001;
    /// A/B pairs at most (the sequential test usually stops earlier).
    pub const MAX_PAIRS: usize = 12;
    /// A/B pairs at least before a decision (fewer give `inconclusive`).
    pub(crate) const MIN_PAIRS: usize = 3;
    /// Sizing trials at most (the bracket search).
    pub(crate) const MAX_SIZING_TRIALS: usize = 8;
}

/// The built-in defaults of `oprobe prove`, parsed.
#[derive(Clone, Debug, PartialEq, Serialize, schemars::JsonSchema)]
pub(crate) struct ProveDefaults {
    pub trial_duration: HumanDuration,
    pub trial_warmup: HumanDuration,
    pub max_throttle_ratio: f64,
    pub max_pairs: usize,
    pub min_pairs: usize,
    pub max_sizing_trials: usize,
}

/// Every built-in default in one place (design v4 §1): the CLI, the App and prove read these
/// instead of hard-coding their own. A profile's defaults are `Profile::from_target`'s
/// (the same values); `[defaults]` in the config file and flags override them.
#[derive(Clone, Debug, PartialEq, Serialize, schemars::JsonSchema)]
pub(crate) struct BuiltinDefaults {
    pub workload: WorkloadSpec,
    pub prove: ProveDefaults,
    /// The demo target (`oprobe demo`, the App's Demo button).
    pub demo_target: String,
    /// The demo's measurement window.
    pub demo_duration: HumanDuration,
}

/// The built-in defaults (see [`BuiltinDefaults`]).
pub(crate) fn defaults() -> BuiltinDefaults {
    let d = |s: &str| HumanDuration(crate::util::parse_duration(s).unwrap_or_default());
    BuiltinDefaults {
        workload: WorkloadSpec::default(),
        prove: ProveDefaults {
            trial_duration: d(prove_defaults::TRIAL_DURATION),
            trial_warmup: d(prove_defaults::TRIAL_WARMUP),
            max_throttle_ratio: prove_defaults::MAX_THROTTLE_RATIO,
            max_pairs: prove_defaults::MAX_PAIRS,
            min_pairs: prove_defaults::MIN_PAIRS,
            max_sizing_trials: prove_defaults::MAX_SIZING_TRIALS,
        },
        demo_target: "lab://demo".into(),
        demo_duration: HumanDuration::secs(8),
    }
}

/// Complete, round-trippable profile of a run: the operator and the workload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub operator: crate::operator::OperatorSpec,
    #[serde(default)]
    pub workload: WorkloadSpec,
}

/// The service an operator URL resolves to (`url` plus `options`, or explicit `scheme` +
/// `options`): the internal form OpenDAL's service builders take.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TargetSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// OpenDAL scheme; derived from `url` when empty (and then not written back).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scheme: String,
    /// OpenDAL service options. Values may reference environment variables as `${NAME}`.
    #[serde(default)]
    pub options: BTreeMap<String, String>,
    /// Skip TLS certificate verification (self-signed dev endpoints only).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub insecure: bool,
    /// Extra PEM CA bundle to trust.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert: Option<PathBuf>,
    /// Egress proxy URL; `"none"` disables proxies; unset = `HTTPS_PROXY`/`HTTP_PROXY` env.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
}

/// The workload presets: OpenDAL access patterns (design v6 §8).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum Preset {
    /// Many small objects: whole-object reads and writes, some stats.
    #[default]
    SmallFiles,
    /// Large objects: multipart writes and full reads.
    LargeObjects,
    /// Range reads (parquet-like): a stat, the footer, then vectored column-chunk ranges.
    RangeReads,
    /// Metadata: list and stat over a partitioned prefix.
    ListStat,
    /// A table in a lake: parquet scans (footer by suffix range, column chunks), manifest
    /// stats and small manifest reads.
    Lake,
    /// A training dataset: whole reads of medium files, each read once per epoch in a shuffled
    /// order (`access = shuffle` unless another is given).
    Dataset,
}

impl Preset {
    pub const ALL: [Preset; 6] = [
        Preset::SmallFiles,
        Preset::LargeObjects,
        Preset::RangeReads,
        Preset::ListStat,
        Preset::Lake,
        Preset::Dataset,
    ];

    pub fn slug(&self) -> &'static str {
        match self {
            Preset::SmallFiles => "small-files",
            Preset::LargeObjects => "large-objects",
            Preset::RangeReads => "range-reads",
            Preset::ListStat => "list-stat",
            Preset::Lake => "lake",
            Preset::Dataset => "dataset",
        }
    }

    /// Typed: see [`crate::input::preset`].
    pub(crate) fn parse(s: &str) -> Result<Self> {
        Ok(crate::input::preset(s)?)
    }

    /// Default dataset shape and operation mix for the preset.
    pub fn defaults(&self) -> (DatasetSpec, Vec<OpSpec>) {
        let ds = |objects, size| DatasetSpec {
            objects,
            object_size: size,
            ..DatasetSpec::default()
        };
        match self {
            Preset::RangeReads => (
                ds(8, ByteSize::mib(16)),
                vec![OpSpec {
                    weight: 100,
                    op: OpKind::ParquetScan {
                        columns: 4,
                        column_size: ByteSize::kib(512),
                        footer_size: ByteSize::kib(64),
                        suffix: false,
                    },
                }],
            ),
            Preset::LargeObjects => (
                ds(2, ByteSize::mib(32)),
                vec![
                    OpSpec {
                        weight: 80,
                        op: OpKind::MultipartWrite {
                            size: ByteSize::mib(32),
                        },
                    },
                    OpSpec {
                        weight: 20,
                        op: OpKind::Read { size: None },
                    },
                ],
            ),
            Preset::SmallFiles => (
                ds(256, ByteSize::kib(64)),
                vec![
                    OpSpec {
                        weight: 60,
                        op: OpKind::Read { size: None },
                    },
                    OpSpec {
                        weight: 30,
                        op: OpKind::Write {
                            size: ByteSize::kib(64),
                        },
                    },
                    OpSpec {
                        weight: 10,
                        op: OpKind::Stat,
                    },
                ],
            ),
            Preset::ListStat => (
                DatasetSpec {
                    objects: 512,
                    object_size: ByteSize::kib(4),
                    partitions: 16,
                    ..DatasetSpec::default()
                },
                vec![
                    OpSpec {
                        weight: 40,
                        op: OpKind::List { recursive: false },
                    },
                    OpSpec {
                        weight: 60,
                        op: OpKind::Stat,
                    },
                ],
            ),
            Preset::Lake => (
                DatasetSpec {
                    objects: 16,
                    object_size: ByteSize::mib(16),
                    partitions: 4,
                    ..DatasetSpec::default()
                },
                vec![
                    OpSpec {
                        weight: 60,
                        op: OpKind::ParquetScan {
                            columns: 4,
                            column_size: ByteSize::kib(256),
                            footer_size: ByteSize::kib(32),
                            suffix: true,
                        },
                    },
                    OpSpec {
                        weight: 25,
                        op: OpKind::Stat,
                    },
                    OpSpec {
                        weight: 15,
                        op: OpKind::Read {
                            size: Some(ByteSize::kib(16)),
                        },
                    },
                ],
            ),
            Preset::Dataset => (
                ds(128, ByteSize::mib(2)),
                vec![OpSpec {
                    weight: 100,
                    op: OpKind::Read { size: None },
                }],
            ),
        }
    }
}

/// One weighted operation in the workload mix.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct OpSpec {
    #[serde(default = "default_weight")]
    pub weight: u32,
    #[serde(flatten)]
    pub op: OpKind,
}

fn default_weight() -> u32 {
    1
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum OpKind {
    /// Read a random range of `size` bytes, or the whole object when `size` is omitted.
    Read {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<ByteSize>,
    },
    /// `stat` + footer read + `columns` random column chunks fetched as one vectored read.
    /// With `suffix`, the footer is read with a suffix range (`bytes=-N`) and no `stat`: one
    /// request fewer per file.
    ParquetScan {
        columns: u32,
        column_size: ByteSize,
        footer_size: ByteSize,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        suffix: bool,
    },
    /// Single PUT of `size` bytes.
    Write { size: ByteSize },
    /// Streaming multipart write of `size` bytes (chunked by the operator's `write.chunk`).
    MultipartWrite { size: ByteSize },
    /// HEAD a dataset object.
    Stat,
    /// LIST one dataset partition, the operator's `list.limit` keys per page (each page is a
    /// billed request).
    List {
        #[serde(default)]
        recursive: bool,
    },
    /// Delete up to `batch` objects the workload wrote, in one batch (OpenDAL `Deleter`:
    /// `DeleteObjects` where the service batches).
    Delete {
        #[serde(default = "default_delete_batch")]
        batch: u32,
    },
    /// Server-side copy of a dataset object to a scratch key.
    Copy,
    /// GET a dataset object through a presigned URL.
    PresignedRead,
    /// Optimistic-concurrency write of `size` bytes: create with `If-None-Match: *`, then
    /// overwrite with `If-Match: <etag of the previous write>`.
    ConditionalWrite { size: ByteSize },
    /// Small write carrying `entries` user-metadata pairs and a content type.
    MetadataWrite {
        size: ByteSize,
        #[serde(default = "default_meta_entries")]
        entries: u32,
    },
}

fn default_delete_batch() -> u32 {
    100
}
fn default_meta_entries() -> u32 {
    4
}

impl OpKind {
    /// The operation writes or deletes (refused on read-only datasets).
    pub(crate) fn is_write(&self) -> bool {
        matches!(
            self,
            OpKind::Write { .. }
                | OpKind::MultipartWrite { .. }
                | OpKind::Delete { .. }
                | OpKind::Copy
                | OpKind::ConditionalWrite { .. }
                | OpKind::MetadataWrite { .. }
        )
    }

    /// The operation works on dataset objects (the dataset must be prepared).
    pub(crate) fn needs_dataset(&self) -> bool {
        matches!(
            self,
            OpKind::Read { .. }
                | OpKind::ParquetScan { .. }
                | OpKind::Stat
                | OpKind::List { .. }
                | OpKind::Copy
                | OpKind::PresignedRead
        )
    }
}

/// Key popularity distribution.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Access {
    #[default]
    Uniform,
    /// Zipfian with exponent `s` (1.0–1.3 is typical for hot partitions).
    Zipf(f64),
    /// `fraction` of keys receive `probability` of accesses (e.g. 0.2/0.8).
    Hotset { fraction: f64, probability: f64 },
    /// Every key once per epoch, in a shuffled order shared by the workers (a training scan).
    Shuffle,
}

impl std::str::FromStr for Access {
    type Err = anyhow::Error;
    /// Typed: see `crate::input::access`.
    fn from_str(s: &str) -> Result<Self> {
        Ok(crate::input::access(s)?)
    }
}

impl std::fmt::Display for Access {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Access::Uniform => write!(f, "uniform"),
            Access::Shuffle => write!(f, "shuffle"),
            Access::Zipf(s) => write!(f, "zipf:{s}"),
            Access::Hotset {
                fraction,
                probability,
            } => write!(f, "hotset:{fraction}/{probability}"),
        }
    }
}

impl schemars::JsonSchema for Access {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Access".into()
    }
    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "description": "Key popularity: `uniform`, `zipf:S` (e.g. `zipf:1.1`), `hotset:F/P` (e.g. `hotset:0.2/0.8`) or `shuffle` (every key once per epoch)."
        })
    }
}

impl Serialize for Access {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Access {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// Objects the workload reads from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DatasetSpec {
    #[serde(default = "default_objects")]
    pub objects: usize,
    #[serde(default = "default_object_size")]
    pub object_size: ByteSize,
    /// Object sizes drawn from a distribution (`object_size` is then its median).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_dist: Option<SizeDist>,
    /// Spread objects across this many `part=NN/` prefixes.
    #[serde(default = "default_partitions")]
    pub partitions: usize,
    /// Benchmark **existing** objects under this prefix (read-only; nothing is written).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_prefix: Option<String>,
    /// Keep the generated dataset between runs (`oprobe-dataset/<fingerprint>/`) to avoid
    /// re-uploading it every time (remove it with your storage tools).
    #[serde(default)]
    pub persist: bool,
    /// The size of each object of a replay (it follows from the replay's file).
    #[serde(skip)]
    #[schemars(skip)]
    pub sizes: Option<std::sync::Arc<[u64]>>,
}

impl DatasetSpec {
    /// The size of generated object `i`.
    pub(crate) fn size_at(&self, seed: u64, i: usize) -> u64 {
        match (&self.sizes, &self.size_dist) {
            (Some(sizes), _) => sizes.get(i).copied().unwrap_or(1),
            (None, Some(d)) => d.size_of(seed, i),
            (None, None) => self.object_size.0.max(1),
        }
    }
}

fn default_objects() -> usize {
    16
}
fn default_object_size() -> ByteSize {
    ByteSize::mib(4)
}
fn default_partitions() -> usize {
    4
}

impl Default for DatasetSpec {
    fn default() -> Self {
        Self {
            objects: default_objects(),
            object_size: default_object_size(),
            size_dist: None,
            partitions: default_partitions(),
            existing_prefix: None,
            persist: false,
            sizes: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkloadSpec {
    #[serde(default)]
    pub preset: Preset,
    /// Concurrent logical operations (closed-loop workers, or the open-loop in-flight cap).
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,
    #[serde(default = "default_duration")]
    pub duration: HumanDuration,
    #[serde(default = "default_warmup")]
    pub warmup: HumanDuration,
    /// Stop after this many measured operations (deterministic CI runs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ops: Option<u64>,
    /// Open-loop arrival rate in ops/s. Unset = closed loop (`concurrency` workers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate: Option<f64>,
    /// Open-loop arrival process: `constant` (evenly spaced) or `poisson` (design v5 §3).
    #[serde(default, skip_serializing_if = "Arrivals::is_constant")]
    pub arrivals: Arrivals,
    /// Time-varying open-loop rate: `ramp:FROM..TO/D`, `step:R1,R2,…/D` or
    /// `diurnal[:MIN..MAX/PERIOD]` (makes the run open-loop; `rate` is then the diurnal peak).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<RateShape>,
    #[serde(default)]
    pub access: Access,
    /// Dataset override (defaults come from the preset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset: Option<DatasetSpec>,
    /// Operation mix override (defaults come from the preset).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mix: Vec<OpSpec>,
    /// Verify CRC32C of whole-object reads and sampled writes.
    #[serde(default = "default_true")]
    pub verify: bool,
    /// Delete everything written under the run prefix when the run ends.
    #[serde(default = "default_true")]
    pub cleanup: bool,
    #[serde(default = "default_seed")]
    pub seed: u64,
    /// Replay a recorded workload: its operations at their times (`mix`, `rate` and `dataset`
    /// then describe it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay: Option<crate::replay::ReplaySpec>,
}

fn default_duration() -> HumanDuration {
    HumanDuration::secs(10)
}
fn default_warmup() -> HumanDuration {
    HumanDuration::secs(2)
}
fn default_true() -> bool {
    true
}
fn default_seed() -> u64 {
    42
}

impl Default for WorkloadSpec {
    fn default() -> Self {
        Self {
            preset: Preset::default(),
            concurrency: default_concurrency(),
            duration: default_duration(),
            warmup: default_warmup(),
            max_ops: None,
            rate: None,
            arrivals: Arrivals::Constant,
            shape: None,
            access: Access::Uniform,
            dataset: None,
            mix: Vec::new(),
            verify: true,
            cleanup: true,
            seed: default_seed(),
            replay: None,
        }
    }
}

impl WorkloadSpec {
    /// What two runs' workloads are compared by. Whether the application declared its operator
    /// says nothing of the workload: a URL's run and that of the operator saved from its proof
    /// replay the same.
    pub(crate) fn compared(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut w = self.clone();
        if let Some(r) = &mut w.replay {
            r.undeclared = false;
            r.opendal = None;
        }
        match serde_json::to_value(&w) {
            Ok(serde_json::Value::Object(m)) => m,
            _ => serde_json::Map::new(),
        }
    }

    /// Expected open-loop arrivals over `window` (`None`: closed loop). The plan's estimate.
    pub(crate) fn expected_arrivals(&self, window: std::time::Duration) -> Option<f64> {
        match &self.shape {
            Some(s) => Some(s.expected_arrivals(self.rate.unwrap_or(0.0), window)),
            None => self.rate.map(|r| r * window.as_secs_f64()),
        }
    }

    /// The highest open-loop arrival rate of the run (ops/s), when it is open-loop.
    pub(crate) fn peak_rate(&self) -> Option<f64> {
        match &self.shape {
            Some(s) => Some(s.peak(self.rate.unwrap_or(0.0))),
            None => self.rate,
        }
    }

    pub(crate) fn effective_dataset(&self) -> DatasetSpec {
        self.dataset
            .clone()
            .unwrap_or_else(|| self.preset.defaults().0)
    }

    /// The access order: the `dataset` preset scans in a shuffled order unless another is given.
    pub(crate) fn effective_access(&self) -> Access {
        if self.preset == Preset::Dataset && self.access == Access::Uniform {
            Access::Shuffle
        } else {
            self.access
        }
    }

    pub(crate) fn effective_mix(&self) -> Vec<OpSpec> {
        if self.mix.is_empty() {
            self.preset.defaults().1
        } else {
            self.mix.clone()
        }
    }
}

/// The tuner's search vector (transitional, until `prove` replaces the tuner): the workload's
/// concurrency and the operator values the tuner varies, flattened. Derived from a profile
/// ([`Knobs::of`]); never stored in a profile.
/// `chunk_size` and `range_gap` are 0 when unset (OpenDAL's default).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Knobs {
    /// Concurrent logical operations (closed-loop workers, or open-loop in-flight cap).
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,
    /// Per-operation reader/writer concurrency (`.concurrent(n)`).
    #[serde(default = "default_io_concurrency")]
    pub io_concurrency: usize,
    /// Reader/writer chunk size (`.chunk(n)`), also the multipart part size.
    #[serde(default = "default_chunk")]
    pub chunk_size: ByteSize,
    /// Merge vectored ranges closer than this (`.gap(n)`).
    #[serde(default = "default_gap")]
    pub range_gap: ByteSize,
    /// Cap on in-flight HTTP requests across the client (0 = unlimited).
    #[serde(default)]
    pub max_inflight_requests: usize,
    #[serde(default)]
    pub http_version: HttpVersion,
    #[serde(default = "default_true")]
    pub keep_alive: bool,
    /// In-memory read cache.
    #[serde(default)]
    pub cache: bool,
    #[serde(default = "default_cache_size")]
    pub cache_size: ByteSize,
    /// Retry attempts on temporary errors (OpenDAL `RetryLayer`).
    #[serde(default = "default_retries")]
    pub retries: usize,
    /// Cancel & retry straggler requests above the adaptive p95 deadline (`TailCutLayer`).
    #[serde(default)]
    pub tail_cut: bool,
    /// Per-operation timeout.
    #[serde(default = "default_timeout")]
    pub timeout: HumanDuration,
}

fn default_concurrency() -> usize {
    16
}
fn default_io_concurrency() -> usize {
    1
}
fn default_chunk() -> ByteSize {
    ByteSize(0)
}
fn default_gap() -> ByteSize {
    ByteSize(0)
}
fn default_cache_size() -> ByteSize {
    ByteSize::mib(256)
}
fn default_retries() -> usize {
    3
}
fn default_timeout() -> HumanDuration {
    HumanDuration::secs(60)
}

fn optional(b: ByteSize) -> Option<ByteSize> {
    (b.0 > 0).then_some(b)
}

impl Default for Knobs {
    fn default() -> Self {
        Self {
            concurrency: default_concurrency(),
            io_concurrency: default_io_concurrency(),
            chunk_size: default_chunk(),
            range_gap: default_gap(),
            max_inflight_requests: 0,
            http_version: HttpVersion::Auto,
            keep_alive: true,
            cache: false,
            cache_size: default_cache_size(),
            retries: default_retries(),
            tail_cut: false,
            timeout: default_timeout(),
        }
    }
}

impl Knobs {
    /// The knobs of `p`: its workload's concurrency and its operator's values.
    pub fn of(p: &Profile) -> Self {
        Self::of_spec(&p.operator, p.workload.concurrency)
    }

    /// The knobs of operator `o` at `concurrency`.
    pub(crate) fn of_spec(o: &crate::operator::OperatorSpec, concurrency: usize) -> Self {
        let cache = o.layers.cache.as_ref();
        Self {
            concurrency,
            io_concurrency: o.read_concurrent(),
            chunk_size: o.read.chunk.or(o.write.chunk).unwrap_or_default(),
            range_gap: o.read.gap.unwrap_or_default(),
            max_inflight_requests: o.http_limit().unwrap_or(0),
            http_version: o.http.version,
            keep_alive: o.http.keep_alive,
            cache: cache.is_some(),
            cache_size: cache.map_or_else(default_cache_size, |c| c.memory),
            retries: o.retries(),
            tail_cut: o.layers.tail_cut.is_some(),
            timeout: HumanDuration(o.op_timeout()),
        }
    }

    /// Write every knob but the concurrency to operator `o` (only the values that differ).
    pub(crate) fn apply_to(&self, o: &mut crate::operator::OperatorSpec) {
        use crate::operator::{Cache, ConcurrentLimit, Retry, TailCut, Timeout};
        let cur = Self::of_spec(o, self.concurrency);
        if self.io_concurrency != cur.io_concurrency {
            o.read.concurrent = Some(self.io_concurrency.max(1));
            o.write.concurrent = Some(self.io_concurrency.max(1));
        }
        if self.chunk_size != cur.chunk_size {
            o.read.chunk = optional(self.chunk_size);
            o.write.chunk = optional(self.chunk_size);
        }
        if self.range_gap != cur.range_gap {
            o.read.gap = optional(self.range_gap);
        }
        if self.max_inflight_requests != cur.max_inflight_requests {
            let ops = o
                .layers
                .concurrent_limit
                .as_ref()
                .and_then(|c| c.operations);
            o.layers.concurrent_limit = match (self.max_inflight_requests, ops) {
                (0, None) => None,
                (0, Some(n)) => Some(ConcurrentLimit {
                    http: None,
                    operations: Some(n),
                }),
                (h, ops) => Some(ConcurrentLimit {
                    http: Some(h),
                    operations: ops,
                }),
            };
        }
        o.http.version = self.http_version;
        o.http.keep_alive = self.keep_alive;
        if self.cache != cur.cache || (self.cache && self.cache_size != cur.cache_size) {
            o.layers.cache = self.cache.then_some(Cache {
                memory: self.cache_size,
            });
        }
        if self.retries != cur.retries {
            o.layers.retry = (self.retries > 0).then(|| Retry {
                max_times: self.retries,
                ..o.layers.retry.clone().unwrap_or_default()
            });
        }
        if self.tail_cut != cur.tail_cut {
            o.layers.tail_cut = self.tail_cut.then(TailCut::default);
        }
        if self.timeout != cur.timeout {
            let io = o
                .layers
                .timeout
                .as_ref()
                .map_or(Timeout::default().io, |t| t.io);
            o.layers.timeout = Some(Timeout {
                op: self.timeout,
                io: io.min(self.timeout),
            });
        }
    }
}

/// The lowest open-loop rate (operations per second): one arrival in under 17 minutes. Below
/// it the gap between arrivals no longer fits a run (9.3.3 panicked on `--rate 1e-20`, after
/// the dataset was uploaded, and left it on the target).
pub(crate) const MIN_RATE: f64 = 1e-3;
/// The highest open-loop rate (operations per second): one arrival a microsecond. Far above
/// what one client sends, and far from the nanosecond at which the arrival clock could no
/// longer advance (9.3.3 spun for ever on `--rate 1e9`, deaf to Ctrl-C and SIGTERM).
pub(crate) const MAX_RATE: f64 = 1e6;

/// `path` with its `%XX` escapes decoded (invalid UTF-8 stays escaped: the path is kept as
/// given). `+` is a plus sign in a path, not a space.
fn decode_path(path: &str) -> String {
    percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .map_or_else(|_| path.to_owned(), |p| p.into_owned())
}

/// The options a target URL names: its bucket or container, and its root.
const NAMED_BY_URL: [&str; 5] = ["bucket", "container", "filesystem", "share_name", "root"];

/// Whether two values of a bucket or a root name the same place (`/x` is `x/`; `/` is none).
fn same_place(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.trim_matches('/').to_owned();
    norm(a).is_empty() || norm(a) == norm(b)
}

fn root_twice(raw: &str) -> anyhow::Error {
    crate::input::invalid(format!(
        "`{raw}` names its root twice: in its path and in `?root=`"
    ))
    .with_hint("give the root in the path only, e.g. `s3://bucket/prefix`")
    .into()
}

impl TargetSpec {
    /// `fs://PATH` / `file://PATH`: the path is taken verbatim (not parsed as a URL), so Windows
    /// paths keep their drive and separators: `fs://C:\\bench`, `fs:///C:/bench`, `fs:///tmp/x`,
    /// `fs://relative/dir`. Empty → a directory under the temp dir. Query parameters become
    /// options like for other schemes.
    fn from_fs_url(raw: &str) -> Option<Result<Self>> {
        let lower = raw.to_ascii_lowercase();
        let rest = ["fs://", "file://"]
            .iter()
            .find_map(|p| lower.starts_with(p).then(|| &raw[p.len()..]))?;
        let (path, query) = match rest.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (rest, None),
        };
        let mut options = BTreeMap::new();
        if let Some(q) = query {
            for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
                options.insert(k.into_owned(), v.into_owned());
            }
        }
        // `/C:/x` (a file URL's form of a Windows path) → `C:/x`.
        let b = path.as_bytes();
        let path = if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
            &path[1..]
        } else {
            path
        };
        // Percent-decoded where it holds an escape (`fs:///x/a%20b` is `/x/a b`, as every other
        // tool reads it); a plain path stays verbatim, Windows separators and all.
        let decoded = decode_path(path);
        let path = decoded.as_str();
        let trimmed = path.trim_end_matches(['/', '\\']);
        let root = if trimmed.is_empty() {
            // `fs://` or `fs:///`: never the filesystem root.
            std::env::temp_dir()
                .join("oprobe")
                .to_string_lossy()
                .into_owned()
        } else if trimmed.ends_with(':') {
            // `C:/`: keep the drive's root separator.
            path.to_owned()
        } else {
            trimmed.to_owned()
        };
        if options.contains_key("root") && !trimmed.is_empty() {
            return Some(Err(root_twice(raw)));
        }
        options.entry("root".into()).or_insert(root);
        Some(Ok(Self {
            url: Some(raw.to_owned()),
            scheme: "fs".into(),
            options,
            ..Default::default()
        }))
    }

    /// Build a target from a storage URL such as `s3://bucket/prefix`, `gcs://bucket`,
    /// `azblob://container/prefix`, `fs:///tmp/bench`, `memory://`, `lab://demo` (an in-process
    /// lab server, see [`crate::lab::Scenario`]) or any other OpenDAL scheme compiled in
    /// (`azdls://`, `obs://`, `swift://`, `tos://`, ... via the service's `Config::from_uri`).
    /// Query parameters become service options: `s3://b/p?region=eu-west-1`.
    pub fn from_url(raw: &str) -> Result<Self> {
        if let Some(t) = Self::from_fs_url(raw) {
            return t;
        }
        crate::input::storage_url(raw)?;
        // A pasted `https://` address of a cloud bucket is that bucket's storage URL.
        if let Some(url) = crate::input::cloud_url(raw) {
            return Self::from_url(&url);
        }
        let u = url::Url::parse(raw).map_err(|e| {
            crate::input::invalid(format!("invalid storage URL `{raw}`: {e}"))
                .with_hint(crate::input::URL_EXAMPLES)
        })?;
        let scheme = u.scheme().to_ascii_lowercase();
        let mut options = BTreeMap::new();
        for (k, v) in u.query_pairs() {
            options.insert(k.into_owned(), v.into_owned());
        }
        let raw_no_query = match raw.split_once('?') {
            Some((base, _)) => base,
            None => raw,
        };
        // Percent-decoded (9.5 C7): `url` keeps the escapes, and even adds them (`s3://b/a b`
        // was the prefix `a%20b`). Every SDK and console reads `a%20b` in a URL as `a b`.
        let decoded = decode_path(u.path());
        let path = decoded.trim_end_matches('/');
        let root = if path.is_empty() {
            None
        } else {
            Some(path.to_owned())
        };
        // A `?root=` and a path both name the root: the path silently won.
        if root.is_some() && options.contains_key("root") {
            return Err(root_twice(raw));
        }
        let host = u.host_str().map(str::to_owned).filter(|h| !h.is_empty());
        let need = |h: Option<String>, what: &str| -> Result<String> {
            h.ok_or_else(|| crate::input::missing_bucket(&scheme, what).into())
        };
        let scheme = match scheme.as_str() {
            "memory" | "mem" => "memory",
            "fs" | "file" => {
                let p = match (&host, path) {
                    (Some(h), p) if !h.is_empty() => format!("{h}{p}"),
                    (_, "") => std::env::temp_dir()
                        .join("oprobe")
                        .to_string_lossy()
                        .into_owned(),
                    (_, p) => p.to_owned(),
                };
                options.insert("root".into(), p);
                "fs"
            }
            "s3" | "s3a" | "r2" | "minio" => {
                let bucket = need(host, "bucket")?;
                options.insert("bucket".into(), bucket);
                if let Some(r) = root {
                    options.insert("root".into(), r);
                }
                "s3"
            }
            "gs" | "gcs" => {
                options.insert("bucket".into(), need(host, "bucket")?);
                if let Some(r) = root {
                    options.insert("root".into(), r);
                }
                "gcs"
            }
            "oss" | "cos" | "b2" | "obs" | "tos" => {
                options.insert("bucket".into(), need(host, "bucket")?);
                if let Some(r) = root {
                    options.insert("root".into(), r);
                }
                match scheme.as_str() {
                    "oss" => "oss",
                    "cos" => "cos",
                    "obs" => "obs",
                    "tos" => "tos",
                    _ => "b2",
                }
            }
            "azblob" | "az" | "azure" => {
                options.insert("container".into(), need(host, "container")?);
                if let Some(r) = root {
                    options.insert("root".into(), r);
                }
                "azblob"
            }
            "webdav" | "webdavs" => {
                let s = if scheme == "webdavs" { "https" } else { "http" };
                let h = need(host, "host")?;
                let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
                options.insert("endpoint".into(), format!("{s}://{h}{port}"));
                // Credentials in the URL become backend options (redacted in every output)
                // instead of leaking through `endpoint`.
                if !u.username().is_empty() {
                    options.insert("username".into(), u.username().to_owned());
                }
                if let Some(pw) = u.password() {
                    options.insert("password".into(), pw.to_owned());
                }
                if let Some(r) = root {
                    options.insert("root".into(), r);
                }
                "webdav"
            }
            "lab" => {
                let scenario = crate::input::lab_scenario(host.as_deref().unwrap_or_default())?;
                let proto = match options.remove("proto") {
                    Some(p) => crate::lab::LabProto::parse(&p)?,
                    None => crate::lab::LabProto::default(),
                };
                let lab = crate::lab::shared_with(scenario, proto)?;
                if proto.tls() {
                    options.insert("ca_cert_pem".into(), crate::lab::lab_ca_pem().into());
                }
                options.insert("bucket".into(), crate::lab::LAB_BUCKET.into());
                options.insert("region".into(), "us-east-1".into());
                options.insert("endpoint".into(), lab.endpoint_url.clone());
                options.insert("access_key_id".into(), "oprobe-lab".into());
                options.insert("secret_access_key".into(), "oprobe-lab-secret".into());
                options.insert("disable_config_load".into(), "true".into());
                // `?root=` is kept: 9.8 overwrote it with `/` (9.9 U2).
                match root {
                    Some(r) => {
                        options.insert("root".into(), r);
                    }
                    None => {
                        options.entry("root".into()).or_insert_with(|| "/".into());
                    }
                }
                return Ok(Self {
                    url: Some(raw.to_owned()),
                    scheme: "s3".into(),
                    options,
                    // Local server: never through an egress proxy.
                    proxy: Some("none".into()),
                    ..Default::default()
                });
            }
            other => match uri_options(other, raw_no_query)? {
                Some(o) => {
                    for (k, v) in o {
                        options.entry(k).or_insert(v);
                    }
                    // OpenDAL's service is `http`, for both schemes.
                    if other == "https" { "http" } else { other }
                }
                None => {
                    return Err(crate::input::scheme(other)
                        .err()
                        .unwrap_or_else(|| {
                            crate::input::invalid(format!(
                                "this oprobe was built without the `{other}` service"
                            ))
                            .with_hint(format!(
                                "use one of {}, lab, memory; or install a build with every \
                                 service: `cargo install --locked --git https://github.com/hxddh/oprobe \
                                 oprobe --features all-services`",
                                supported_schemes().join(", ")
                            ))
                        })
                        .into());
                }
            },
        };
        Ok(Self {
            url: Some(raw.to_owned()),
            scheme: scheme.to_owned(),
            options,
            ..Default::default()
        })
    }

    /// Normalize: expand `url` into scheme/options if needed.
    pub fn normalized(&self) -> Result<Self> {
        let mut t = if self.scheme.is_empty() {
            let url = self
                .url
                .as_deref()
                .ok_or_else(|| invalid("target needs either `url` or `scheme`"))?;
            let mut base = Self::from_url(url)?;
            for (k, v) in &self.options {
                // What the URL names (its bucket, container, root) is not named again
                // differently: the run would go where its report says it did not (9.10 F5).
                if let Some(given) = base.options.get(k)
                    && NAMED_BY_URL.contains(&k.as_str())
                    && !same_place(given, v)
                {
                    return Err(crate::input::invalid(format!(
                        "`{}` names {k} `{given}`, and option `{k}` names `{v}`",
                        crate::util::redact_url(url)
                    ))
                    .with_hint(format!("name the {k} once: in the URL, or in `options.{k}` with a URL that names none"))
                    .into());
                }
                base.options.insert(k.clone(), v.clone());
            }
            base.insecure = self.insecure;
            base.ca_cert = self.ca_cert.clone();
            // `lab://` targets bring their own (`none`).
            base.proxy = self.proxy.clone().or(base.proxy);
            base
        } else {
            self.clone()
        };
        // Keep the user's URL but never its credentials (they moved into options above).
        if let Some(u) = &t.url {
            t.url = Some(crate::util::strip_url_credentials(u));
        }
        t.apply_provider_url()?;
        crate::service_options::validate_keys(&t.scheme, t.options.keys())?;
        let missing: Vec<&str> = required_options(&t.scheme)
            .iter()
            .copied()
            .filter(|k| t.options.get(*k).is_none_or(|v| v.trim().is_empty()))
            .collect();
        if !missing.is_empty() {
            return Err(crate::input::invalid(format!(
                "the `{}` service needs {}",
                t.scheme,
                missing
                    .iter()
                    .map(|k| format!("`{k}`"))
                    .collect::<Vec<_>>()
                    .join(" and "),
            ))
            .with_hint(format!(
                "add `--set options.{}=VALUE` (or `?{}=VALUE` in the URL, or under [operators.NAME.options] in the config file)",
                missing[0], missing[0]
            ))
            .into());
        }
        Ok(t)
    }

    /// The OpenDAL scheme, derived from `url` when not set explicitly.
    #[cfg(test)]
    pub(crate) fn service_scheme(&self) -> Result<String> {
        if !self.scheme.is_empty() {
            return Ok(self.scheme.clone());
        }
        let url = self
            .url
            .as_deref()
            .ok_or_else(|| invalid("target needs either `url` or `scheme`"))?;
        Ok(Self::from_url(url)?.scheme)
    }

    /// The scheme as the user wrote it in `url` (`r2`, `minio`, `s3a`, ...).
    pub(crate) fn url_scheme(&self) -> Option<String> {
        self.url
            .as_deref()
            .and_then(|u| u.split_once("://"))
            .map(|(s, _)| s.to_ascii_lowercase())
    }

    /// `r2://` and `minio://` are S3 with a provider-specific endpoint: never let them fall back
    /// to AWS. R2 takes `account_id` (→ `https://<account>.r2.cloudflarestorage.com`, region
    /// `auto`) or an explicit endpoint; MinIO needs its endpoint.
    fn apply_provider_url(&mut self) -> Result<()> {
        let Some(kind) = self.url_scheme() else {
            return Ok(());
        };
        let has_endpoint = self
            .options
            .get("endpoint")
            .is_some_and(|e| !e.trim().is_empty());
        match kind.as_str() {
            "r2" => {
                let account = self.options.remove("account_id");
                if !has_endpoint {
                    let Some(account) = account.filter(|a| !a.trim().is_empty()) else {
                        return Err(crate::input::invalid(
                            "r2:// needs your Cloudflare account_id or an endpoint",
                        )
                        .with_hint(
                            "add `--set options.account_id=<ACCOUNT_ID>` (or `account_id = \"${R2_ACCOUNT_ID}\"` \
                             under [operators.NAME.options]), or pass \
                             `--set options.endpoint=https://<ACCOUNT_ID>.r2.cloudflarestorage.com`",
                        )
                        .into());
                    };
                    self.options.insert(
                        "endpoint".into(),
                        format!("https://{}.r2.cloudflarestorage.com", account.trim()),
                    );
                }
                self.options
                    .entry("region".into())
                    .or_insert_with(|| "auto".into());
            }
            "minio" => {
                if !has_endpoint {
                    return Err(
                        crate::input::invalid("minio:// needs the server's endpoint")
                            .with_hint(
                                "pass `--set options.endpoint=http://<host>:9000` (or `endpoint = ...` \
                             under [operators.NAME.options])",
                            )
                            .into(),
                    );
                }
                self.options
                    .entry("enable_virtual_host_style".into())
                    .or_insert_with(|| "false".into());
            }
            _ => {}
        }
        Ok(())
    }

    /// Options with `${ENV}` references expanded, ready for `Operator::via_iter`.
    /// S3 gets a default region (`AWS_DEFAULT_REGION`, else `us-east-1`) unless one is
    /// configured; the default is applied here so it is never persisted as a user setting.
    pub(crate) fn resolved_options(&self) -> Result<BTreeMap<String, String>> {
        let mut opts: BTreeMap<String, String> = self
            .options
            .iter()
            .map(|(k, v)| Ok((k.clone(), expand_option(k, v)?)))
            .collect::<Result<_>>()?;
        if self.scheme == "s3"
            && !opts.contains_key("region")
            && std::env::var("AWS_REGION").is_err()
        {
            let disable_cfg = opts
                .get("disable_config_load")
                .is_some_and(|v| v.trim() == "true");
            let region = std::env::var("AWS_DEFAULT_REGION")
                .ok()
                .filter(|r| !r.trim().is_empty())
                .or_else(|| {
                    (!disable_cfg)
                        .then(crate::engine::operator::aws_config_region)
                        .flatten()
                })
                .unwrap_or_else(|| "us-east-1".into());
            opts.insert("region".into(), region);
        }
        if self.scheme == "azblob"
            && !opts.contains_key("endpoint")
            && !opts.contains_key("account_name")
            && let Some(acct) = ["AZURE_STORAGE_ACCOUNT_NAME", "AZURE_STORAGE_ACCOUNT"]
                .into_iter()
                .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
        {
            opts.insert("account_name".into(), acct);
        }
        Ok(opts)
    }

    /// Human-readable identity of the target (no secrets).
    pub fn display(&self) -> String {
        if let Some(u) = &self.url {
            return crate::util::display_url(u);
        }
        let o = &self.options;
        let base = o
            .get("bucket")
            .or_else(|| o.get("container"))
            .or_else(|| o.get("root"))
            .cloned()
            .unwrap_or_default();
        format!("{}://{}", self.scheme, base)
    }

    /// Endpoint URL the backend will talk to, when it can be determined.
    pub fn endpoint(&self) -> Option<String> {
        if let Some(e) = self.options.get("endpoint") {
            return expand_env(e)
                .ok()
                .map(|e| crate::util::strip_url_credentials(&e));
        }
        match self.scheme.as_str() {
            "s3" => {
                if let Ok(e) = std::env::var("AWS_ENDPOINT_URL") {
                    return Some(crate::util::strip_url_credentials(&e));
                }
                let region = self
                    .options
                    .get("region")
                    .cloned()
                    .or_else(|| std::env::var("AWS_REGION").ok())
                    .unwrap_or_else(|| "us-east-1".into());
                Some(format!("https://s3.{region}.amazonaws.com"))
            }
            "gcs" => Some("https://storage.googleapis.com".into()),
            "azblob" => self
                .options
                .get("account_name")
                .cloned()
                .or_else(|| {
                    ["AZURE_STORAGE_ACCOUNT_NAME", "AZURE_STORAGE_ACCOUNT"]
                        .into_iter()
                        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
                })
                .map(|a| format!("https://{a}.blob.core.windows.net")),
            "b2" => Some("https://api.backblazeb2.com".into()),
            _ => None,
        }
    }

    pub(crate) fn is_network(&self) -> bool {
        !matches!(self.scheme.as_str(), "memory" | "fs")
    }
}

/// URL schemes this build resolves (aliases included), for messages.
pub(crate) fn supported_schemes() -> Vec<&'static str> {
    [
        ("s3", "s3"),
        ("r2", "s3"),
        ("minio", "s3"),
        ("gcs", "gcs"),
        ("azblob", "azblob"),
        ("azdls", "azdls"),
        ("azfile", "azfile"),
        ("oss", "oss"),
        ("cos", "cos"),
        ("obs", "obs"),
        ("tos", "tos"),
        ("b2", "b2"),
        ("swift", "swift"),
        ("webdav", "webdav"),
        ("webhdfs", "webhdfs"),
        ("upyun", "upyun"),
        ("http", "http"),
        ("fs", "fs"),
    ]
    .into_iter()
    .filter(|(_, svc)| crate::engine::operator::missing_service_feature(svc).is_none())
    .map(|(s, _)| s)
    .collect()
}

/// Service options of `raw` from the OpenDAL service's own `Config::from_uri` (bucket /
/// container / account / endpoint / root, per service), or `None` for a scheme not compiled in.
// Without the optional services (`all-services`), only the `http` arm is compiled.
#[allow(unused_imports, dead_code, unreachable_code)]
fn uri_options(scheme: &str, raw: &str) -> Result<Option<BTreeMap<String, String>>> {
    use opendal::services::*;
    fn opts<C: opendal::Configurator>(raw: &str) -> Result<BTreeMap<String, String>> {
        let uri = opendal::OperatorUri::new(raw, Vec::<(String, String)>::new()).map_err(|e| {
            crate::input::invalid(format!("invalid storage URL `{raw}`: {e}"))
                .with_hint(crate::input::URL_EXAMPLES)
        })?;
        let cfg = C::from_uri(&uri).map_err(|e| {
            crate::input::invalid(format!("cannot read storage URL `{raw}`: {e}"))
                .with_hint(crate::input::URL_EXAMPLES)
        })?;
        let v = serde_json::to_value(&cfg)?;
        let mut out = BTreeMap::new();
        if let serde_json::Value::Object(m) = v {
            for (k, v) in m {
                // Only what the URL set: defaults (null, false, empty) stay unset.
                let s = match v {
                    serde_json::Value::String(s) if !s.is_empty() => s,
                    serde_json::Value::Bool(true) => "true".into(),
                    serde_json::Value::Number(n) => n.to_string(),
                    _ => continue,
                };
                out.insert(k, s);
            }
        }
        Ok(out)
    }
    Ok(Some(match scheme {
        #[cfg(feature = "services-azdls")]
        "azdls" => opts::<AzdlsConfig>(raw)?,
        #[cfg(feature = "services-azfile")]
        "azfile" => opts::<AzfileConfig>(raw)?,
        #[cfg(feature = "services-obs")]
        "obs" => opts::<ObsConfig>(raw)?,
        #[cfg(feature = "services-swift")]
        "swift" => opts::<SwiftConfig>(raw)?,
        #[cfg(feature = "services-tos")]
        "tos" => opts::<TosConfig>(raw)?,
        #[cfg(feature = "services-webhdfs")]
        "webhdfs" => opts::<WebhdfsConfig>(raw)?,
        #[cfg(feature = "services-upyun")]
        "upyun" => opts::<UpyunConfig>(raw)?,
        "http" | "https" => {
            let mut o = BTreeMap::new();
            let u = url::Url::parse(raw)
                .map_err(|e| crate::input::invalid(format!("invalid URL `{raw}`: {e}")))?;
            o.insert(
                "endpoint".into(),
                format!(
                    "{}://{}",
                    u.scheme(),
                    u.host_str().filter(|h| !h.is_empty()).ok_or_else(|| {
                        crate::input::invalid(format!("`{raw}` needs a host"))
                            .with_hint("e.g. https://files.example.com/data")
                    })?
                ) + &u.port().map(|p| format!(":{p}")).unwrap_or_default(),
            );
            // Decoded: the http service encodes the root again (9.9 U1: `my%20dir` was
            // requested as `my%2520dir`).
            let path = decode_path(u.path());
            let path = path.trim_end_matches('/');
            if !path.is_empty() {
                o.insert("root".into(), path.to_owned());
            }
            return Ok(Some(o));
        }
        _ => return Ok(None),
    }))
}

/// Options each service cannot work without (checked before building, for a clear message).
pub(crate) fn required_options(scheme: &str) -> &'static [&'static str] {
    match scheme {
        "s3" | "gcs" | "oss" | "cos" | "b2" | "obs" | "tos" => &["bucket"],
        "azblob" => &["container"],
        "azdls" => &["filesystem", "endpoint"],
        "azfile" => &["share_name", "endpoint"],
        "swift" => &["endpoint", "container"],
        "webdav" | "webhdfs" | "http" => &["endpoint"],
        "upyun" => &["bucket", "operator", "password"],
        _ => &[],
    }
}

/// Expand `${NAME}` references from the environment.
pub(crate) fn expand_env(v: &str) -> Result<String> {
    expand_with(v, |name| std::env::var(name).ok())
}

/// Expand the value of option `key`: an error names the option and never echoes the value (a
/// secret may hold `${`), and names a secret's reference only when it reads as an environment
/// variable's name (9.9 printed the whole value).
pub(crate) fn expand_option(key: &str, v: &str) -> Result<String> {
    expand_named(v, Some(key), |name| std::env::var(name).ok())
}

/// Expand `${NAME}` references with what `lookup` knows of each name.
fn expand_with(v: &str, lookup: impl Fn(&str) -> Option<String>) -> Result<String> {
    expand_named(v, None, lookup)
}

fn expand_named(
    v: &str,
    key: Option<&str>,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<String> {
    let whose = key.map_or_else(|| "a value".to_owned(), |k| format!("option `{k}`"));
    let secret = key.is_none_or(crate::util::is_secret_key);
    let mut out = String::with_capacity(v.len());
    let mut rest = v;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after.find('}').ok_or_else(|| {
            crate::errors::OprobeError::new(
                crate::errors::ErrorCode::ConfigInvalid,
                format!("unterminated `${{` in {whose}"),
            )
            .with_hint(
                "close the reference (`${NAME}`), or set the value from a variable that holds it",
            )
        })?;
        let name = &after[..end];
        let val = lookup(name).ok_or_else(|| {
            let env_like = !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
            if secret && !env_like {
                crate::errors::OprobeError::new(
                    crate::errors::ErrorCode::ConfigInvalid,
                    format!("{whose} references an environment variable that is not set"),
                )
                .with_hint("set the variable, or set the value from a variable that holds it")
            } else {
                crate::errors::OprobeError::new(
                    crate::errors::ErrorCode::ConfigInvalid,
                    format!("environment variable `{name}` referenced by the profile is not set"),
                )
                .with_hint(format!("export {name}=… or edit the reference"))
            }
        })?;
        out.push_str(&val);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

impl Profile {
    /// The default profile of `operator`. A `lab://NAME` operator starts from its scenario's
    /// default workload (`crate::lab::Scenario::defaults`).
    pub fn from_operator(operator: crate::operator::OperatorSpec) -> Self {
        let scenario = crate::lab::Scenario::of_url(&operator.url);
        let mut p = Self {
            name: None,
            operator,
            workload: WorkloadSpec::default(),
        };
        if let Some(sc) = scenario {
            sc.apply_defaults(&mut p);
        }
        p
    }

    /// The default profile of a URL.
    pub fn from_url(url: &str) -> Self {
        Self::from_operator(crate::operator::OperatorSpec::from_url(url))
    }

    /// The service target of the operator, normalized when it resolves (else as written).
    pub(crate) fn target(&self) -> TargetSpec {
        let t = self.operator.target_spec();
        t.normalized().unwrap_or(t)
    }

    /// Check every value; errors are typed (`usage.invalid_argument`, or `config.unknown_option`
    /// for service options the service would ignore).
    pub(crate) fn validate(&self) -> Result<()> {
        self.operator.validate()?;
        let target = self.operator.target()?;
        let w = &self.workload;
        if w.concurrency < 1 {
            return Err(invalid("workload.concurrency must be >= 1"));
        }
        if w.duration.get().is_zero() {
            return Err(invalid(
                "workload.duration must be greater than zero (a run measures nothing in 0s)",
            ));
        }
        if let Some(r) = w.rate
            && !(r.is_finite() && (MIN_RATE..=MAX_RATE).contains(&r))
        {
            return Err(invalid(format!(
                "workload.rate must be between {MIN_RATE} and {MAX_RATE:.0} operations per second"
            )));
        }
        if let Some(peak) = w.peak_rate()
            && !(peak.is_finite() && peak <= MAX_RATE)
        {
            return Err(invalid(format!(
                "the rate shape peaks at {peak} operations per second: at most {MAX_RATE:.0}"
            )));
        }
        let ds = w.effective_dataset();
        let mix = w.effective_mix();
        let reads = mix.iter().any(|m| m.weight > 0 && m.op.needs_dataset());
        if ds.existing_prefix.is_none() && ds.objects < 1 && reads {
            return Err(invalid(
                "workload.dataset.objects must be >= 1 for read workloads",
            ));
        }
        if ds.existing_prefix.is_none() && ds.object_size.0 == 0 && reads {
            return Err(invalid(
                "workload.dataset.object_size must be > 0 for read workloads",
            ));
        }
        if !mix.iter().any(|m| m.weight > 0) {
            return Err(invalid(
                "workload.mix needs at least one op with weight > 0",
            ));
        }
        if let Some(e) = target.options.get("endpoint")
            && !e.contains("${")
        {
            crate::input::endpoint(e)?;
        }
        Ok(())
    }

    /// Serialize to TOML (secrets redacted).
    #[cfg(test)]
    pub(crate) fn to_toml(&self) -> Result<String> {
        let mut p = self.clone();
        p.operator = p.operator.redacted();
        Ok(toml::to_string_pretty(&p)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 9.9 U2: `lab://NAME?root=…` keeps its root (it was overwritten with `/`).
    #[test]
    fn a_lab_url_keeps_its_query_root() {
        let t = TargetSpec::from_url("lab://demo?root=sub/dir").unwrap();
        assert_eq!(t.options.get("root").map(String::as_str), Some("sub/dir"));
        let t = TargetSpec::from_url("lab://demo").unwrap();
        assert_eq!(t.options.get("root").map(String::as_str), Some("/"));
    }

    /// 9.9 U1: an `https://` root is decoded once; the http service encodes it again.
    #[cfg(feature = "services-http")]
    #[test]
    fn an_http_root_is_not_encoded_twice() {
        let t = TargetSpec::from_url("https://files.example.com/my%20dir/").unwrap();
        assert_eq!(t.options.get("root").map(String::as_str), Some("/my dir"));
    }

    /// S2/S3: an open-loop rate the arrival clock cannot represent is refused when the run is
    /// planned, before any dataset is uploaded (9.3.3: `1e9` spun past every stop signal,
    /// `1e-20` panicked after the upload and left the dataset behind).
    #[test]
    fn an_open_loop_rate_is_bounded() {
        let mut p = Profile::from_operator(crate::operator::OperatorSpec::from_url("memory://"));
        for bad in [
            1e9,
            MAX_RATE * 1.01,
            1e-20,
            MIN_RATE / 2.0,
            0.0,
            f64::INFINITY,
        ] {
            p.workload.rate = Some(bad);
            assert!(p.validate().is_err(), "rate {bad} was accepted");
        }
        for good in [MIN_RATE, 1.0, 250.0, MAX_RATE] {
            p.workload.rate = Some(good);
            p.validate().unwrap_or_else(|e| panic!("rate {good}: {e}"));
        }
        p.workload.rate = Some(10.0);
        p.workload.shape = Some(crate::engine::schedule::RateShape::Ramp {
            from: 1.0,
            to: 5e6,
            over: std::time::Duration::from_secs(1),
        });
        assert!(
            p.validate().is_err(),
            "a shape peaking past MAX_RATE was accepted"
        );
    }

    #[test]
    fn url_targets() {
        let t = TargetSpec::from_url("s3://bkt/some/prefix/").unwrap();
        assert_eq!(t.scheme, "s3");
        assert_eq!(t.options["bucket"], "bkt");
        assert_eq!(t.options["root"], "/some/prefix");
        let t = TargetSpec::from_url("fs:///tmp/x").unwrap();
        assert_eq!(t.options["root"], "/tmp/x");
        assert_eq!(TargetSpec::from_url("memory://").unwrap().scheme, "memory");
        assert!(TargetSpec::from_url("ftp://x").is_err());
    }

    #[test]
    fn a_service_scheme_ignores_the_url_spelling() {
        let t = TargetSpec::from_url("gs://b").unwrap();
        assert_eq!(
            TargetSpec {
                scheme: String::new(),
                ..t
            }
            .service_scheme()
            .unwrap(),
            "gcs"
        );
    }

    #[test]
    fn r2_and_minio_never_fall_back_to_aws() {
        let full = |e: anyhow::Error| {
            let b = crate::errors::classify(&e, "s3");
            assert_eq!(b.code, crate::errors::ErrorCode::UsageInvalidArgument);
            format!("{} {}", b.message, b.hint.unwrap_or_default())
        };
        // Hints name only the flag and the config table that exist.
        for url in ["r2://bkt", "minio://bkt"] {
            let e = TargetSpec::from_url(url).unwrap().normalized();
            let text = full(e.unwrap_err());
            assert!(text.contains("--set options.endpoint="), "{text}");
            assert!(text.contains("[operators.NAME.options]"), "{text}");
            assert!(!text.contains("`--endpoint"), "{text}");
            assert!(!text.contains("[targets."), "{text}");
        }
        let e = TargetSpec::from_url("r2://bkt").unwrap().normalized();
        assert!(full(e.unwrap_err()).contains("account_id"));

        let mut r2 = TargetSpec::from_url("r2://bkt/p").unwrap();
        r2.options.insert("account_id".into(), "abc123".into());
        let n = r2.normalized().unwrap();
        assert_eq!(
            n.endpoint().unwrap(),
            "https://abc123.r2.cloudflarestorage.com"
        );
        assert_eq!(n.options["region"], "auto");
        assert!(!n.options.contains_key("account_id"));

        let mut m = TargetSpec::from_url("minio://bkt").unwrap();
        m.options
            .insert("endpoint".into(), "http://127.0.0.1:9000".into());
        let n = m.normalized().unwrap();
        assert_eq!(n.endpoint().unwrap(), "http://127.0.0.1:9000");
        assert_eq!(n.options["enable_virtual_host_style"], "false");
    }

    #[test]
    fn profile_roundtrip_and_presets() {
        let src = r#"
            [operator]
            url = "s3://bucket/bench"
            options = { endpoint = "http://127.0.0.1:9000" }
            read = { chunk = "4MiB" }

            [workload]
            preset = "small-files"
            concurrency = 8
            duration = "5s"
            access = "zipf:1.2"
            [[workload.mix]]
            op = "read"
            size = "256KiB"
            weight = 3
            [[workload.mix]]
            op = "parquet_scan"
            columns = 3
            column_size = "128KiB"
            footer_size = "16KiB"

        "#;
        let p: Profile = toml::from_str(src).unwrap();
        p.validate().unwrap();
        assert_eq!(p.workload.access, Access::Zipf(1.2));
        assert_eq!(p.workload.mix.len(), 2);
        assert_eq!(p.operator.read.chunk, Some(ByteSize::mib(4)));
        assert_eq!(p.workload.concurrency, 8);
        let back: Profile = toml::from_str(&p.to_toml().unwrap()).unwrap();
        assert_eq!(back, p);
        for preset in Preset::ALL {
            let (_, mix) = preset.defaults();
            assert!(!mix.is_empty());
        }
    }

    /// A value that fails to expand is never echoed: a secret may hold `${` (9.9 printed
    /// `unterminated `${` in `wJalr…`` in full). The error names the option instead, and a
    /// secret's reference only when it reads as an environment variable's name.
    #[test]
    fn a_value_that_fails_to_expand_is_not_echoed() {
        let mut p = Profile::from_url("s3://b");
        p.operator
            .options
            .insert("secret_access_key".into(), "wJalrXUtnFEMI${K7MDENG".into());
        let e = crate::errors::classify(
            &p.operator.target().unwrap().resolved_options().unwrap_err(),
            "s3",
        );
        let all = format!("{} {}", e.message, e.hint.unwrap_or_default());
        assert!(!all.contains("wJalr") && !all.contains("K7MDENG"), "{all}");
        assert!(all.contains("`secret_access_key`"), "{all}");
        p.operator
            .options
            .insert("secret_access_key".into(), "wJalr${xK7}MDENG".into());
        let e = crate::errors::classify(
            &p.operator.target().unwrap().resolved_options().unwrap_err(),
            "s3",
        );
        let all = format!("{} {}", e.message, e.hint.unwrap_or_default());
        assert!(!all.contains("xK7") && !all.contains("wJalr"), "{all}");
        p.operator.options.insert(
            "secret_access_key".into(),
            "${OPROBE_TEST_NEVER_SET}".into(),
        );
        let e = crate::errors::classify(
            &p.operator.target().unwrap().resolved_options().unwrap_err(),
            "s3",
        );
        assert!(
            e.message.contains("`OPROBE_TEST_NEVER_SET`"),
            "{}",
            e.message
        );
    }

    #[test]
    fn env_expansion_and_secret_placeholders() {
        // A lookup of its own: setting a variable of the process while the other tests'
        // threads read the environment is undefined behaviour.
        let env = |name: &str| (name == "OPROBE_TEST_SECRET").then(|| "s3cr3t".to_owned());
        assert_eq!(
            expand_with("a-${OPROBE_TEST_SECRET}-b", env).unwrap(),
            "a-s3cr3t-b"
        );
        let e = expand_with("${OPROBE_TEST_UNSET}", env).unwrap_err();
        let b = crate::errors::classify(&e, "s3");
        assert_eq!(b.code, crate::errors::ErrorCode::ConfigInvalid);
        assert!(b.message.contains("`OPROBE_TEST_UNSET`"), "{}", b.message);
        assert!(expand_with("${OPEN", env).is_err());
        let mut p = Profile::from_url("s3://b");
        p.operator
            .options
            .insert("secret_access_key".into(), "plain".into());
        let toml = p.to_toml().unwrap();
        assert!(!toml.contains("plain"), "{toml}");
    }

    #[test]
    fn url_credentials_never_reach_endpoint_or_display() {
        let t = TargetSpec::from_url("webdav://alice:hunter2@dav.example:8443/files")
            .unwrap()
            .normalized()
            .unwrap();
        assert_eq!(t.options["endpoint"], "http://dav.example:8443");
        assert_eq!(t.options["password"], "hunter2");
        assert!(!t.display().contains("hunter2"), "{}", t.display());
        assert!(!t.endpoint().unwrap().contains("alice"));
        let mut s3 = TargetSpec::from_url("s3://b").unwrap();
        s3.options
            .insert("endpoint".into(), "https://k:s@minio.local".into());
        assert_eq!(s3.endpoint().unwrap(), "https://minio.local");
        // Default region is applied when building the operator, not stored in the profile.
        let n = s3.normalized().unwrap();
        assert!(!n.options.contains_key("region"));
        if std::env::var("AWS_REGION").is_err() {
            assert!(n.resolved_options().unwrap().contains_key("region"));
        }
    }
}

#[cfg(test)]
mod fs_url_tests {
    use super::TargetSpec;

    fn root(u: &str) -> String {
        let t = TargetSpec::from_url(u).unwrap();
        assert_eq!(t.scheme, "fs", "{u}");
        t.options["root"].clone()
    }

    #[test]
    fn fs_urls_keep_windows_and_unix_paths() {
        assert_eq!(root("fs:///tmp/x"), "/tmp/x");
        assert_eq!(root("fs:///tmp/x/"), "/tmp/x");
        assert_eq!(root(r"fs://C:\Users\me\bench\"), r"C:\Users\me\bench");
        assert_eq!(root("fs:///C:/Users/me/bench"), "C:/Users/me/bench");
        assert_eq!(root("file:///D:/data"), "D:/data");
        assert_eq!(root("fs://C:/"), "C:/");
        assert_eq!(root("fs://relative/dir"), "relative/dir");
        assert!(root("fs://").ends_with("oprobe"));
        assert!(root("fs:///").ends_with("oprobe"));
        let t = TargetSpec::from_url("fs:///tmp/x?atomic_write_dir=/tmp/w").unwrap();
        assert_eq!(t.options["atomic_write_dir"], "/tmp/w");
    }

    /// 9.5 C7: a path is percent-decoded, for every scheme; a root named twice is refused.
    /// An option that names what the URL already names, differently (`--set options.root` on
    /// `fs:///a`, `options.bucket` on `s3://a`), is refused: 9.9 used the option and printed
    /// the URL, so a run wrote where its report said it did not (F5). The same value, or an
    /// option where the URL names none, is fine.
    #[test]
    fn an_option_cannot_contradict_the_url() {
        let target = |url: &str, k: &str, v: &str| {
            let mut t = TargetSpec {
                url: Some(url.into()),
                ..Default::default()
            };
            t.options.insert(k.into(), v.into());
            t.normalized().map(|_| ())
        };
        for (url, k, v) in [
            ("s3://a/x", "bucket", "b"),
            ("fs:///tmp/a", "root", "/tmp/b"),
            ("s3://a/x", "root", "/y"),
            ("azblob://c/x", "container", "d"),
        ] {
            let e = target(url, k, v).unwrap_err().to_string();
            assert!(e.contains("names"), "{url} {k}: {e}");
        }
        target("s3://a/x", "bucket", "a").unwrap();
        target("s3://a/x", "root", "/x/").unwrap();
        target("memory://", "root", "/keep").unwrap();
        target("s3://a", "root", "/y").unwrap();
    }

    #[test]
    fn paths_are_percent_decoded_and_the_root_is_named_once() {
        assert_eq!(root("fs:///x/a%20b"), "/x/a b");
        assert_eq!(root("fs:///x/a b"), "/x/a b");
        assert_eq!(
            root("fs:///x/a+b"),
            "/x/a+b",
            "a plus sign is no space in a path"
        );
        let opt = |u: &str| TargetSpec::from_url(u).unwrap().options["root"].clone();
        assert_eq!(opt("s3://bkt/a%20b"), "/a b");
        assert_eq!(opt("s3://bkt/a b"), "/a b");
        assert_eq!(opt("azblob://c/a b"), "/a b");
        assert_eq!(opt("gcs://bkt/caf%C3%A9"), "/café");
        assert_eq!(
            opt("s3://bkt/bad%FF"),
            "/bad%FF",
            "invalid UTF-8 stays as given"
        );
        assert_eq!(opt("s3://bkt?root=/q%20r"), "/q r");
        for twice in ["s3://bkt/p?root=/q", "fs:///x?root=/y"] {
            let e = TargetSpec::from_url(twice).unwrap_err().to_string();
            assert!(e.contains("names its root twice"), "{twice}: {e}");
        }
    }
}
