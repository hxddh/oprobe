//! Run spec: one replayable definition of a run.
//!
//! A [`RunSpec`] is the fully resolved profile of a run (the operator's secrets redacted), the
//! operator as the user named it (a URL, an `op.toml` path or a configured name), the seed, the
//! `--existing` prefix and the label. Every report carries one (`report.spec`), so any run can
//! be replayed exactly — `prove` replays a run's spec — or with a change (`Overrides`, the `--set PATH=VALUE` vocabulary); [`RunSpec::command`]
//! prints an equivalent `oprobe run …` command line and [`crate::app::App::replaying`] gives the request
//! that runs it again.
//!
//! `RunSpec::hash` identifies the measured configuration (workload + operator + target
//! identity); `RunSpec::workload_hash` the workload alone.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::Digest;

use crate::config::{Access, DatasetSpec, OpSpec, Profile, WorkloadSpec};
use crate::errors::{ErrorCode, OprobeError};
use crate::input;
use crate::operator::OperatorSpec;
use crate::util::HumanDuration;

/// The value secrets are replaced with.
pub(crate) const REDACTED: &str = "<redacted>";

/// One replayable definition of a run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunSpec {
    /// The fully resolved profile (preset defaults are kept implicit). Secret options of the
    /// operator are `"<redacted>"` (environment references such as `${AWS_SECRET_ACCESS_KEY}`
    /// are kept: they are not secrets).
    pub profile: Profile,
    /// The operator as given: a URL, an operator file or a configured name.
    pub operator_ref: String,
    /// The dataset / key-choice seed the run used.
    pub seed: u64,
    /// `--existing PREFIX`: profile existing objects (read-only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl Default for RunSpec {
    fn default() -> Self {
        Self::new(&Profile::from_url("memory://"), "memory://")
    }
}

/// A value made only of `${NAME}` references.
fn is_env_reference(v: &str) -> bool {
    let v = v.trim();
    v.starts_with("${") && v.ends_with('}') && !v[2..v.len() - 1].contains(['{', '}', '$'])
}

/// `o` as a spec stores it: URL credentials and secret query parameters stripped, secret
/// options redacted.
pub(crate) fn redact_operator(o: &OperatorSpec) -> OperatorSpec {
    let mut o = o.clone();
    o.url = crate::util::redact_url(&o.url);
    o.options.remove("ca_cert_pem");
    for (k, v) in o.options.iter_mut() {
        if crate::util::is_secret_key(k) {
            if !is_env_reference(v) {
                *v = REDACTED.to_owned();
            }
        } else {
            *v = crate::util::redact_url(v);
        }
    }
    o.http.proxy = o.http.proxy.as_deref().map(crate::util::redact_url);
    o
}

fn sha16(v: &impl Serialize) -> String {
    let bytes = serde_json::to_vec(v).unwrap_or_default();
    let d = sha2::Sha256::digest(&bytes);
    let hex: String = d.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// Quote one shell word when it needs it (POSIX single quotes).
pub fn shell_quote(a: &str) -> String {
    let plain = !a.is_empty()
        && a.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,~".contains(c));
    if plain {
        a.to_owned()
    } else {
        format!("'{}'", a.replace('\'', r"'\''"))
    }
}

/// `oprobe` followed by `args`, quoted for a POSIX shell.
pub(crate) fn command_line(args: &[String]) -> String {
    let mut s = "oprobe".to_owned();
    for a in args {
        s.push(' ');
        s.push_str(&shell_quote(a));
    }
    s
}

impl RunSpec {
    /// The spec of a run of `profile` at `operator_ref` (secrets removed from both).
    pub(crate) fn new(profile: &Profile, operator_ref: impl Into<String>) -> Self {
        let mut p = profile.clone();
        p.operator = redact_operator(&p.operator);
        let existing = p.workload.effective_dataset().existing_prefix;
        Self {
            operator_ref: crate::util::redact_url(&operator_ref.into()),
            seed: p.workload.seed,
            existing,
            label: p.name.clone(),
            profile: p,
        }
    }

    /// The profile with `seed`, `existing` and `label` applied (they win over the profile's own
    /// values). Its secrets are still redacted: replay re-resolves credentials.
    pub(crate) fn resolved_profile(&self) -> Profile {
        let mut p = self.profile.clone();
        p.workload.seed = self.seed;
        p.name = self.label.clone();
        let mut ds = p.workload.effective_dataset();
        if ds.existing_prefix != self.existing {
            ds.existing_prefix = self.existing.clone();
            p.workload.dataset = Some(ds);
        }
        p
    }

    /// The target identity (`store::TargetId`), when the operator's service resolves.
    pub fn target_id(&self) -> Option<crate::store::TargetId> {
        crate::store::TargetId::of(&self.profile.operator.target_spec()).ok()
    }

    /// `sha256:<16 hex>` over the workload, the operator and the target identity (not the
    /// label, nor the seed): two runs with the same hash measured the same configuration.
    #[cfg(test)]
    pub(crate) fn hash(&self) -> String {
        let p = self.resolved_profile();
        #[derive(Serialize)]
        struct H<'a> {
            workload: WorkloadKey,
            concurrency: usize,
            layers: &'a crate::operator::Layers,
            read: &'a crate::operator::ReadOptions,
            write: &'a crate::operator::WriteOptions,
            http: &'a crate::operator::HttpOptions,
            target: String,
        }
        sha16(&H {
            workload: WorkloadKey::of(&p.workload),
            concurrency: p.workload.concurrency,
            layers: &p.operator.layers,
            read: &p.operator.read,
            write: &p.operator.write,
            http: &p.operator.http,
            target: self
                .target_id()
                .map(|t| t.to_string())
                .unwrap_or_else(|| self.operator_ref.clone()),
        })
    }

    /// `sha256:<16 hex>` over the workload only: dataset, mix, access, rate, warmup, duration
    /// (and `max_ops`), with preset defaults resolved.
    pub(crate) fn workload_hash(&self) -> String {
        sha16(&WorkloadKey::of(&self.resolved_profile().workload))
    }

    /// An equivalent `oprobe run …` command line: the operator as given, the workload flags
    /// (preset, concurrency and duration always), and `--set PATH=VALUE` for every operator
    /// value that differs from the default operator of its URL and every workload setting
    /// without a flag. Redacted secrets are omitted.
    pub fn command(&self) -> String {
        command_line(&self.args())
    }

    /// The arguments of [`Self::command`] after `oprobe`: those of the request that runs
    /// this spec again ([`crate::app::RunRequest::args`]).
    pub(crate) fn args(&self) -> Vec<String> {
        self.args_on(&crate::config::Profile::from_url(&self.profile.operator.url).operator)
    }

    /// [`Self::args`] on top of `given`, the operator its reference names
    /// ([`Self::replay_on`]).
    pub(crate) fn args_on(&self, given: &OperatorSpec) -> Vec<String> {
        let (workload, set) = self.replay_on(given);
        crate::app::RunRequest {
            operators: vec![self.operator_ref.clone()],
            workload,
            set,
            ..Default::default()
        }
        .args()
    }

    /// What runs this spec again, the operator taken as the default operator of its URL
    /// (what a URL names): see [`Self::replay_on`]. [`Self::args`] is these as a command
    /// line.
    pub(crate) fn replay(&self) -> (crate::app::WorkloadInput, Vec<String>) {
        self.replay_on(&crate::config::Profile::from_url(&self.profile.operator.url).operator)
    }

    /// What runs this spec again on top of `given`, the operator its reference names (the
    /// operator file's, the configured one, or the default operator of a URL): the workload
    /// flags (preset, concurrency and duration always; the rate, the existing prefix, the
    /// dataset and the seed where they differ from the preset's defaults) and the
    /// `PATH=VALUE` pairs of every workload setting without a flag and of every operator
    /// value that differs from `given`'s. What the file or the config file says is not
    /// repeated: it is read again when the run is. Redacted secrets are left out.
    /// [`crate::app::App::replaying`] is these as a request.
    pub(crate) fn replay_on(
        &self,
        given: &OperatorSpec,
    ) -> (crate::app::WorkloadInput, Vec<String>) {
        let p = self.resolved_profile();
        let def = crate::config::defaults();
        let w = &p.workload;
        let dw = &def.workload;
        let (pre_ds, pre_mix) = w.preset.defaults();
        let ds = w.effective_dataset();
        let flags = crate::app::WorkloadInput {
            preset: Some(w.preset.slug().to_owned()),
            concurrency: Some(w.concurrency),
            duration: Some(w.duration.to_string()),
            rate: w.rate,
            existing: ds.existing_prefix.clone(),
            replay: w.replay.as_ref().map(|r| r.file.clone()),
            objects: (ds.objects != pre_ds.objects).then_some(ds.objects),
            object_size: match &ds.size_dist {
                Some(d) => Some(d.to_string()),
                None => (ds.object_size != pre_ds.object_size).then(|| ds.object_size.to_string()),
            },
            seed: (w.seed != dw.seed).then_some(w.seed),
            ..Default::default()
        };
        // What a replay's file says is not repeated.
        let flags = match &flags.replay {
            Some(_) => crate::app::WorkloadInput {
                rate: None,
                objects: None,
                object_size: None,
                ..flags
            },
            None => flags,
        };
        let mut sets: Vec<(String, String)> = Vec::new();
        if w.warmup != dw.warmup {
            sets.push(("warmup".into(), w.warmup.to_string()));
        }
        if let Some(n) = w.max_ops {
            sets.push(("max_ops".into(), n.to_string()));
        }
        if w.access != dw.access {
            sets.push(("access".into(), w.access.to_string()));
        }
        if ds.partitions != pre_ds.partitions && w.replay.is_none() {
            sets.push(("partitions".into(), ds.partitions.to_string()));
        }
        if ds.persist {
            sets.push(("persist".into(), "on".into()));
        }
        if !w.verify {
            sets.push(("verify".into(), "off".into()));
        }
        if !w.cleanup {
            sets.push(("cleanup".into(), "off".into()));
        }
        if !w.arrivals.is_constant() {
            sets.push(("arrivals".into(), w.arrivals.to_string()));
        }
        if let Some(sh) = &w.shape {
            sets.push(("shape".into(), sh.to_string()));
        }
        let mix = w.effective_mix();
        if mix != pre_mix && w.replay.is_none() {
            sets.push((
                "mix".into(),
                serde_json::to_string(&mix).unwrap_or_default(),
            ));
        }
        // The operator: what differs from the one its reference names (as a spec stores
        // one: secrets redacted).
        let base = redact_operator(given);
        sets.extend(operator_edits(&base, &p.operator));
        // The 5.x SLA keys and the run label are no longer flags (6.3): a command never
        // names them, whatever an older run stored.
        let sets = sets.into_iter().map(|(k, v)| format!("{k}={v}")).collect();
        (flags, sets)
    }

    /// This spec with `o` applied. Overrides are validated when they are built
    /// ([`Overrides::set`]); a value that does not apply here is skipped (see
    /// [`Self::try_with`] for the error).
    #[cfg(test)]
    pub(crate) fn with(&self, o: &Overrides) -> RunSpec {
        match self.try_with(o) {
            Ok(s) => s,
            Err(_) => {
                let mut s = self.clone();
                for (k, v) in o.entries() {
                    if let Ok(next) = s.try_with(&Overrides::default().with_set(&k, &v)) {
                        s = next;
                    }
                }
                s
            }
        }
    }

    /// [`Self::with`], failing on the first override that does not apply.
    #[cfg(test)]
    pub(crate) fn try_with(&self, o: &Overrides) -> Result<RunSpec, OprobeError> {
        let mut p = self.resolved_profile();
        let mut label = self.label.clone();
        o.apply(&mut p, &mut label)?;
        let mut spec = RunSpec::new(&p, self.operator_ref.clone());
        spec.label = label;
        spec.profile.name = spec.label.clone();
        Ok(spec)
    }

    /// `oprobe prove RUN --with …`: prove the change `o` on the stored run `run_id`.
    #[cfg(test)]
    pub(crate) fn prove_command(run_id: &str, o: &Overrides) -> String {
        let mut args = vec!["prove".to_owned(), run_id.to_owned()];
        for (k, v) in o.entries() {
            args.push("--with".into());
            args.push(format!("{k}={v}"));
        }
        command_line(&args)
    }
}

/// The `PATH=VALUE` pairs that turn `base` into `to`, without redacted values and the URL.
pub(crate) fn operator_edits(base: &OperatorSpec, to: &OperatorSpec) -> Vec<(String, String)> {
    let mut sets = Vec::new();
    for c in crate::operator::diff::diff(base, to).changes {
        // A layer the default operator lacks is one change (`on`), which says the layer
        // with its defaults: a layer with other values is named value by value.
        if c.kind == crate::operator::diff::ChangeKind::Added
            && let Some(values) = added_layer_values(base, to, &c.path)
        {
            sets.extend(values);
            continue;
        }
        let v = match &c.to {
            Some(v) => v.trim_matches('"').to_owned(),
            None if c.path.starts_with("layers.") => "off".into(),
            None => "none".into(),
        };
        if v == REDACTED || c.path == "url" {
            continue;
        }
        sets.push((c.path, v));
    }
    sets
}

/// The values of the layer at `path` (`layers.tail_cut`) of `to` as `PATH=VALUE` pairs, when
/// switching the layer on in `base` does not give them (`None`: `on` says it all, or `path`
/// is not a layer).
fn added_layer_values(
    base: &OperatorSpec,
    to: &OperatorSpec,
    path: &str,
) -> Option<Vec<(String, String)>> {
    let name = path.strip_prefix("layers.").filter(|n| !n.contains('.'))?;
    let layer = |o: &OperatorSpec| {
        toml::Value::try_from(&o.layers)
            .ok()
            .and_then(|l| l.get(name).cloned())
    };
    let wanted = layer(to)?;
    let mut on = base.clone();
    if on.set(path, "on").is_ok() && layer(&on).as_ref() == Some(&wanted) {
        return None;
    }
    let values: Vec<(String, String)> = wanted
        .as_table()?
        .iter()
        .map(|(k, v)| {
            let v = v.to_string();
            (format!("{path}.{k}"), v.trim_matches('"').to_owned())
        })
        .collect();
    (!values.is_empty()).then_some(values)
}

/// What [`RunSpec::workload_hash`] covers.
#[derive(Serialize)]
struct WorkloadKey {
    dataset: DatasetSpec,
    mix: Vec<OpSpec>,
    access: Access,
    rate: Option<f64>,
    /// Arrival process and rate shape (`None` for constant arrivals at `rate`).
    #[serde(skip_serializing_if = "Option::is_none")]
    arrivals: Option<String>,
    warmup: HumanDuration,
    duration: HumanDuration,
    max_ops: Option<u64>,
    /// The log replayed (its fingerprint and the part of it).
    #[serde(skip_serializing_if = "Option::is_none")]
    replay: Option<String>,
}

impl WorkloadKey {
    fn of(w: &WorkloadSpec) -> Self {
        Self {
            dataset: w.effective_dataset(),
            mix: w.effective_mix(),
            access: w.access,
            rate: w.rate,
            arrivals: (!w.arrivals.is_constant() || w.shape.is_some()).then(|| {
                format!(
                    "{}{}",
                    w.arrivals,
                    w.shape
                        .as_ref()
                        .map(|s| format!(" {s}"))
                        .unwrap_or_default()
                )
            }),
            warmup: w.warmup,
            duration: w.duration,
            max_ops: w.max_ops,
            replay: w
                .replay
                .as_ref()
                .map(|r| format!("{} {} {}", r.fingerprint, r.window, r.at)),
        }
    }
}

// ---------------------------------------------------------------------------------------
// Overrides: the `--set PATH=VALUE` vocabulary
// ---------------------------------------------------------------------------------------

/// Which part of the profile a `--set` key changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Section {
    Workload,
    Run,
}

/// One `--set` key of the workload or the run (operator paths are
/// [`crate::operator::fields::set_paths`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct SetKey {
    pub name: &'static str,
    pub section: Section,
    pub aliases: &'static [&'static str],
}

const fn key(name: &'static str, section: Section, aliases: &'static [&'static str]) -> SetKey {
    SetKey {
        name,
        section,
        aliases,
    }
}

/// Every non-operator `--set` key.
pub(crate) const SET_KEYS: &[SetKey] = &[
    key("concurrency", Section::Workload, &["c"]),
    key("preset", Section::Workload, &[]),
    key("duration", Section::Workload, &["d"]),
    key("warmup", Section::Workload, &[]),
    key("max_ops", Section::Workload, &[]),
    key("rate", Section::Workload, &[]),
    key("access", Section::Workload, &[]),
    key("objects", Section::Workload, &[]),
    key("object_size", Section::Workload, &[]),
    key("partitions", Section::Workload, &[]),
    key("existing", Section::Workload, &["existing_prefix"]),
    key("persist", Section::Workload, &["persist_dataset"]),
    key("verify", Section::Workload, &[]),
    key("cleanup", Section::Workload, &[]),
    key("seed", Section::Workload, &[]),
    key("arrivals", Section::Workload, &[]),
    key("shape", Section::Workload, &["rate_shape"]),
    key("mix", Section::Workload, &[]),
    key("label", Section::Run, &[]),
];

/// The 5.x short names of operator values, refused (one spelling per knob, 11.0): the
/// `--set` pairs of the paths that replace `name=v`.
fn renamed(name: &str, v: &str) -> Option<String> {
    let off = |v: &str| matches!(v.trim(), "0");
    let paths: Vec<(&str, String)> = match name {
        "io_concurrency" => vec![
            ("read.concurrent", v.into()),
            ("write.concurrent", v.into()),
        ],
        "chunk_size" => vec![("read.chunk", v.into()), ("write.chunk", v.into())],
        "range_gap" => vec![("read.gap", v.into())],
        "max_inflight_requests" | "max_inflight" if off(v) => {
            vec![("layers.concurrent_limit", "off".into())]
        }
        "max_inflight_requests" | "max_inflight" => {
            vec![("layers.concurrent_limit.http", v.into())]
        }
        "http_version" | "http" => vec![("http.version", v.into())],
        "keep_alive" => vec![("http.keep_alive", v.into())],
        "cache" => match v.trim().to_ascii_lowercase().as_str() {
            "on" | "off" | "true" | "false" | "yes" | "no" => vec![("layers.cache", v.into())],
            _ => vec![("layers.cache.memory", v.into())],
        },
        "cache_size" => vec![("layers.cache.memory", v.into())],
        "retries" if off(v) => vec![("layers.retry", "off".into())],
        "retries" => vec![("layers.retry.max_times", v.into())],
        "tail_cut" => vec![("layers.tail_cut", v.into())],
        "timeout" => vec![("layers.timeout.op", v.into())],
        "endpoint" => vec![("options.endpoint", v.into())],
        "region" => vec![("options.region", v.into())],
        _ => return None,
    };
    Some(
        paths
            .iter()
            .map(|(p, v)| format!("--set {p}={v}"))
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// The workload settings with a flag of their own: `--set` refuses them (one spelling per
/// knob, design v11 §9.4).
const FLAGGED: &[(&str, &str)] = &[
    ("concurrency", "-c"),
    ("duration", "-d"),
    ("objects", "--objects"),
    ("object_size", "--object-size"),
    ("rate", "--rate"),
    ("seed", "--seed"),
    ("preset", "--preset"),
    ("existing", "--existing"),
];

/// Whether the `--set` pair `pair` changes the operator (an operator path or one of its short
/// names) and not the workload.
pub(crate) fn is_operator_set(pair: &str) -> bool {
    let key = pair.split_once('=').map_or(pair, |(k, _)| k);
    let key = key.trim().to_ascii_lowercase().replace('-', "_");
    is_operator_path(&key)
}

/// Whether `name` is an operator path (`url`, `options.KEY`, `layers.…`, `read.…`, …).
pub(crate) fn is_operator_path(name: &str) -> bool {
    name == "url"
        || ["options.", "layers.", "read.", "write.", "list.", "http."]
            .iter()
            .any(|p| name.starts_with(p))
}

/// The non-operator `--set` key `name` (or an alias; `-` spellings accepted).
pub(crate) fn set_key(name: &str) -> Result<&'static SetKey, OprobeError> {
    let n = name.trim().to_ascii_lowercase().replace('-', "_");
    if let Some(k) = SET_KEYS
        .iter()
        .find(|k| k.name == n || k.aliases.contains(&n.as_str()))
    {
        return Ok(k);
    }
    let names: Vec<&str> = SET_KEYS
        .iter()
        .map(|k| k.name)
        .chain(crate::operator::fields::set_paths())
        .collect();
    let hint = match input::suggest(&n, names.iter().copied()) {
        Some(s) => format!("did you mean `{s}`?"),
        None => "operator paths: url, options.KEY, layers.NAME[.FIELD], read.*, write.*, http.*; \
                 workload keys: warmup, max_ops, access, partitions, mix, arrivals, shape, …"
            .to_owned(),
    };
    Err(input::invalid(format!("unknown --set key `{}`", name.trim())).with_hint(hint))
}

fn none_word(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "" | "none" | "off" | "unset"
    )
}

/// Apply one validated workload, SLA or run key to `p`.
fn apply_one(
    p: &mut Profile,
    label: &mut Option<String>,
    key: &SetKey,
    v: &str,
) -> Result<(), OprobeError> {
    let v = v.trim();
    let what = format!("--set {}", key.name);
    let usize_of = |min: u64| -> Result<usize, OprobeError> {
        Ok(input::count_at_least(&what, v, min)? as usize)
    };
    let dataset = |p: &mut Profile, f: &dyn Fn(&mut DatasetSpec)| {
        let mut ds = p.workload.effective_dataset();
        f(&mut ds);
        p.workload.dataset = Some(ds);
    };
    match key.name {
        "concurrency" => p.workload.concurrency = usize_of(1)?,
        "preset" => {
            p.workload.preset = input::preset(v)?;
            p.workload.mix.clear();
            p.workload.dataset = None;
        }
        "duration" => p.workload.duration = HumanDuration(input::duration(v)?),
        "warmup" => p.workload.warmup = HumanDuration(input::duration(v)?),
        "max_ops" => {
            let n = input::count_at_least(&what, v, 0)?;
            p.workload.max_ops = (n > 0).then_some(n);
        }
        "rate" => {
            let r = input::non_negative(&what, v)?;
            p.workload.rate = (r > 0.0).then_some(r);
        }
        "access" => p.workload.access = input::access(v)?,
        "arrivals" => p.workload.arrivals = v.parse()?,
        "shape" => {
            p.workload.shape = if none_word(v) { None } else { Some(v.parse()?) };
        }
        "objects" => {
            let n = usize_of(1)?;
            dataset(p, &|d| d.objects = n);
        }
        "object_size" => {
            if crate::config::SizeDist::is_dist(v) {
                let dist: crate::config::SizeDist = v.parse()?;
                let nominal = crate::util::ByteSize(dist.nominal());
                dataset(p, &|d| {
                    d.object_size = nominal;
                    d.size_dist = Some(dist.clone());
                });
            } else {
                let s = input::nonzero_size(v)?;
                dataset(p, &|d| {
                    d.object_size = s;
                    d.size_dist = None;
                });
            }
        }
        "partitions" => {
            let n = usize_of(1)?;
            dataset(p, &|d| d.partitions = n);
        }
        "existing" => {
            let e = (!v.is_empty()).then(|| v.to_owned());
            dataset(p, &|d| d.existing_prefix = e.clone());
        }
        "persist" => {
            let b = input::boolean(&what, v)?;
            dataset(p, &|d| d.persist = b);
        }
        "verify" => p.workload.verify = input::boolean(&what, v)?,
        "cleanup" => p.workload.cleanup = input::boolean(&what, v)?,
        "seed" => p.workload.seed = input::count_at_least(&what, v, 0)?,
        "mix" => {
            p.workload.mix = if none_word(v) {
                Vec::new()
            } else {
                let mix: Vec<OpSpec> = serde_json::from_str(v).map_err(|e| {
                    input::invalid(format!("invalid {what}: {e}"))
                        .with_hint(r#"a JSON array, e.g. [{"op":"read","weight":3},{"op":"stat"}]"#)
                })?;
                if !mix.iter().any(|m| m.weight > 0) {
                    return Err(input::invalid(format!(
                        "{what} needs at least one op with weight > 0"
                    )));
                }
                mix
            }
        }
        "label" => *label = (!v.is_empty()).then(|| v.to_owned()),
        other => {
            return Err(OprobeError::new(
                ErrorCode::Internal,
                format!("--set key `{other}` has no setter"),
            ));
        }
    }
    Ok(())
}

/// A change to a run: operator paths, workload keys, and the label. Built with
/// [`Overrides::set`], which validates.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub(crate) struct Overrides {
    /// Operator paths (`layers.retry.max_times`, `read.gap`, `options.region`, …).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub operator: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub workload: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl Overrides {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Set `key` (an operator path, a workload key, or a short alias such as `tail_cut`)
    /// to `value`, validated.
    pub(crate) fn set(&mut self, key: &str, value: &str) -> Result<&mut Self, OprobeError> {
        let k = key.trim().to_ascii_lowercase().replace('-', "_");
        let v = value.trim().to_owned();
        if let Some(spelling) = renamed(&k, &v) {
            return Err(input::invalid(format!(
                "`--set {}` is an old name of an operator path",
                key.trim()
            ))
            .with_hint(format!("use `{spelling}`")));
        }
        if is_operator_path(&k) {
            self.set_operator(key.trim(), &v)?;
            return Ok(self);
        }
        let sk = set_key(&k)?;
        let mut p = Profile::from_url("memory://");
        apply_one(&mut p, &mut None, sk, &v)?;
        match sk.section {
            Section::Workload => {
                self.workload.insert(sk.name.into(), v);
            }
            Section::Run => self.label = Some(v),
        }
        Ok(self)
    }

    fn set_operator(&mut self, path: &str, v: &str) -> Result<(), OprobeError> {
        OperatorSpec::check_edit(path, v)?;
        // A layer turned off drops the pairs of its fields given before (the fields given
        // after are dropped when the pairs apply: `normalize_edits`).
        if path.matches('.').count() == 1
            && path.starts_with("layers.")
            && crate::operator::is_layer_off(v)
        {
            let prefix = format!("{path}.");
            self.operator.retain(|k, _| !k.starts_with(&prefix));
        }
        self.operator.insert(path.to_owned(), v.to_owned());
        Ok(())
    }

    /// Builder form of [`Self::set`] for values known to be valid (an invalid pair is
    /// dropped, with a debug assertion).
    #[cfg(test)]
    pub(crate) fn with_set(mut self, key: &str, value: &str) -> Self {
        let r = self.set(key, value).map(|_| ());
        debug_assert!(r.is_ok(), "invalid override {key}={value}: {r:?}");
        self
    }

    /// Parse `KEY=VALUE` strings (`--set` arguments).
    pub(crate) fn parse<S: AsRef<str>>(sets: &[S]) -> Result<Self, OprobeError> {
        let mut o = Self::default();
        for s in sets {
            let (k, v) = input::key_value("--set", s.as_ref())?;
            let n = k.trim().to_ascii_lowercase().replace('-', "_");
            if !is_operator_path(&n)
                && renamed(&n, &v).is_none()
                && let Ok(sk) = set_key(&n)
                && let Some((_, flag)) = FLAGGED.iter().find(|(name, _)| *name == sk.name)
            {
                return Err(input::invalid(format!("`--set {}` has a flag", k.trim()))
                    .with_hint(format!("use `{flag} {}`", v.trim())));
            }
            o.set(&k, &v)?;
        }
        Ok(o)
    }

    /// Every pair as `(key, value)`, in application order (preset first, so a dataset or mix
    /// override given with it survives the preset's reset; a whole layer before its fields).
    pub(crate) fn entries(&self) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = Vec::new();
        if let Some(p) = self.workload.get("preset") {
            v.push(("preset".into(), p.clone()));
        }
        for (k, val) in &self.workload {
            if k != "preset" {
                v.push((k.clone(), val.clone()));
            }
        }
        let mut ops: Vec<(&String, &String)> = self.operator.iter().collect();
        ops.sort_by_key(|(k, _)| (k.matches('.').count(), k.as_str().to_owned()));
        v.extend(ops.into_iter().map(|(k, val)| (k.clone(), val.clone())));
        if let Some(l) = &self.label {
            v.push(("label".into(), l.clone()));
        }
        v
    }

    /// Apply to a profile (and the run label).
    pub(crate) fn apply(
        &self,
        p: &mut Profile,
        label: &mut Option<String>,
    ) -> Result<(), OprobeError> {
        let mut operator = Vec::new();
        for (k, v) in self.entries() {
            if is_operator_path(&k) {
                operator.push((k, v));
            } else {
                apply_one(p, label, set_key(&k)?, &v)?;
            }
        }
        // The operator pairs as one change (order-independent, validated once).
        p.operator.apply_edits(&operator)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> Profile {
        let mut p = Profile::from_url("s3://bkt/x");
        let o = &mut p.operator.options;
        o.insert("endpoint".into(), "https://minio.local:9000".into());
        o.insert("region".into(), "eu-west-1".into());
        o.insert("secret_access_key".into(), "hunter2".into());
        o.insert("access_key_id".into(), "${MY_KEY_ID}".into());
        p.operator.layers.tail_cut = Some(Default::default());
        p.workload.preset = crate::config::Preset::SmallFiles;
        p.workload.concurrency = 24;
        p.workload.duration = HumanDuration::secs(12);
        p.workload.warmup = HumanDuration(std::time::Duration::from_millis(500));
        p.workload.seed = 7;
        p.name = Some("base".into());
        p
    }

    #[test]
    fn secrets_are_redacted() {
        let s = RunSpec::new(&profile(), "s3://bkt/x");
        let o = &s.profile.operator.options;
        assert_eq!(o["secret_access_key"], REDACTED);
        assert_eq!(o["access_key_id"], "${MY_KEY_ID}");
        assert_eq!(s.seed, 7);
        assert_eq!(s.label.as_deref(), Some("base"));
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("hunter2"), "{json}");
        assert!(!s.command().contains("hunter2"), "{}", s.command());
        for (url, clean) in [
            ("webdav://alice:hunter2@host/files", "webdav://host/files"),
            (
                "s3://bucket/p?region=eu-west-1&secret_access_key=hunter2",
                "s3://bucket/p?region=eu-west-1",
            ),
        ] {
            let s = RunSpec::new(&Profile::from_url(url), url);
            assert_eq!(s.operator_ref, clean);
            assert_eq!(s.profile.operator.url, clean);
            assert!(!serde_json::to_string(&s).unwrap().contains("hunter2"));
        }
    }

    /// A layer added with values of its own is named value by value: `layers.NAME=on` alone
    /// is the layer's defaults (9.1 printed `--set layers.concurrent_limit=on`, a command
    /// that fails, and `layers.tail_cut=on` for a tail cut at another percentile).
    #[test]
    fn a_command_names_the_values_of_an_added_layer() {
        let mut p = Profile::from_url("s3://bkt/x");
        p.operator
            .set("layers.concurrent_limit.http", "12")
            .unwrap();
        p.operator.set("layers.tail_cut.percentile", "90").unwrap();
        p.operator.set("layers.cache", "on").unwrap();
        let s = RunSpec::new(&p, "s3://bkt/x");
        let c = s.command();
        assert!(c.contains("--set layers.concurrent_limit.http=12"), "{c}");
        assert!(c.contains("--set layers.tail_cut.percentile=90"), "{c}");
        assert!(!c.contains("layers.concurrent_limit=on"), "{c}");
        assert!(!c.contains("layers.tail_cut=on"), "{c}");
        // The command is the run: its `--set` pairs give the same operator back.
        let (_, sets) = s.replay();
        let mut again = OperatorSpec::from_url("s3://bkt/x");
        let edits: Vec<(String, String)> = sets
            .iter()
            .map(|e| e.split_once('=').unwrap())
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        again.apply_edits(&edits).unwrap();
        assert_eq!(again, s.profile.operator, "{c}");
    }

    #[test]
    fn commands_name_the_operator_changes() {
        let d = RunSpec::new(&Profile::from_url("memory://"), "memory://");
        assert_eq!(
            d.command(),
            "oprobe run memory:// --preset small-files -c 16 -d 10s"
        );
        let s = RunSpec::new(&profile(), "s3://bkt/x");
        let c = s.command();
        assert!(c.contains("--set layers.tail_cut=on"), "{c}");
        assert!(c.contains("--set options.region=eu-west-1"), "{c}");
        assert!(
            c.contains("-c 24") && c.contains("--set warmup=500ms"),
            "{c}"
        );
    }

    #[test]
    fn overrides_change_only_what_they_name() {
        let s = RunSpec::new(&profile(), "s3://bkt/x");
        let o = Overrides::new()
            .with_set("concurrency", "48")
            .with_set("layers.tail_cut", "off")
            .with_set("layers.retry.max_times", "5")
            .with_set("warmup", "2s");
        assert_eq!(o.workload["concurrency"], "48");
        assert_eq!(o.operator["layers.tail_cut"], "off");
        let n = s.with(&o);
        let (a, b) = (s.resolved_profile(), n.resolved_profile());
        assert_eq!(b.workload.concurrency, 48);
        assert!(b.operator.layers.tail_cut.is_none());
        assert_eq!(b.operator.retries(), 5);
        assert_eq!(b.workload.warmup, HumanDuration::secs(2));
        assert_eq!(b.workload.dataset, a.workload.dataset);
        assert_eq!(b.operator.options, a.operator.options);
        assert_ne!(n.hash(), s.hash());
        assert_ne!(n.workload_hash(), s.workload_hash(), "warmup is workload");
        let op_only = s.with(&Overrides::new().with_set("read.gap", "1MiB"));
        assert_eq!(op_only.workload_hash(), s.workload_hash());
        assert_ne!(op_only.hash(), s.hash());
        let relabel = s.with(
            &Overrides::new()
                .with_set("label", "x")
                .with_set("seed", "9"),
        );
        assert_eq!(relabel.hash(), s.hash());
        assert_eq!(relabel.seed, 9);
        assert!(n.command().contains("-c 48"), "{}", n.command());
        assert_eq!(
            RunSpec::prove_command(
                "20261121-101010-abcd",
                &Overrides::new().with_set("layers.tail_cut", "on")
            ),
            "oprobe prove 20261121-101010-abcd --with layers.tail_cut=on"
        );
    }

    /// One spelling per knob (11.0, design v11 §9.4): a workload setting with a flag is given
    /// by its flag, and an operator value by its path; the other spellings are refused with a
    /// hint naming the one that stays.
    #[test]
    fn a_knob_has_one_spelling() {
        for (pair, hint) in [
            ("concurrency=8", "-c 8"),
            ("duration=5s", "-d 5s"),
            ("objects=10", "--objects 10"),
            ("object-size=1MiB", "--object-size 1MiB"),
            ("rate=50", "--rate 50"),
            ("seed=7", "--seed 7"),
            ("preset=lake", "--preset lake"),
            ("existing=data/", "--existing data/"),
            ("existing_prefix=data/", "--existing data/"),
            (
                "io_concurrency=3",
                "--set read.concurrent=3 --set write.concurrent=3",
            ),
            ("max-inflight=4", "--set layers.concurrent_limit.http=4"),
            ("retries=0", "--set layers.retry=off"),
            ("tail_cut=on", "--set layers.tail_cut=on"),
            ("cache=128MiB", "--set layers.cache.memory=128MiB"),
        ] {
            let e = Overrides::parse(&[pair]).unwrap_err();
            assert_eq!(e.code, ErrorCode::UsageInvalidArgument, "{pair}");
            let h = e.hint.unwrap_or_default();
            assert!(h.contains(hint), "{pair}: {h}");
        }
        // The keys without a flag stay, and operator paths.
        let o = Overrides::parse(&["warmup=1s", "access=zipf:1.1", "http.version=h2"]).unwrap();
        assert_eq!(o.workload["warmup"], "1s");
        assert_eq!(o.operator["http.version"], "h2");
    }

    #[test]
    fn set_keys_are_validated_with_hints() {
        let e = Overrides::parse(&["concurency=8"]).unwrap_err();
        assert_eq!(e.code, ErrorCode::UsageInvalidArgument);
        assert!(e.hint.unwrap().contains("did you mean `concurrency`"));
        let e = Overrides::parse(&["layers.retry.max_tims=8"]).unwrap_err();
        assert!(e.hint.unwrap().contains("layers.retry.max_times"));
        for bad in [
            "concurrency=0",
            "warmup=5x",
            "preset=nope",
            "access=weird",
            "mix=[",
            "read.chunk=1",
            "read.concurrent=0",
            "novalue",
        ] {
            let e = Overrides::parse(&[bad]).unwrap_err();
            assert_eq!(e.code, ErrorCode::UsageInvalidArgument, "{bad}");
        }
    }

    /// oprobe 10 has no SLA: its keys are unknown `--set` keys.
    #[test]
    fn sla_keys_are_unknown() {
        for bad in ["sla=none", "max_error_rate=0.1", "max_throttle_rate=0.01"] {
            let e = Overrides::parse(&[bad]).unwrap_err();
            assert_eq!(e.code, ErrorCode::UsageInvalidArgument, "{bad}");
            assert!(
                e.message.contains("unknown --set key"),
                "{bad}: {}",
                e.message
            );
        }
    }
}
