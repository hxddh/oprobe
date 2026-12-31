//! The run store: `runs/<id>.oprobe` (segmented zstd stream, format `oprobe.run/10`,
//! [`super::runfile`]) plus a
//! `runs/<id>.json` sidecar summary for fast listing, and RUNREF resolution (design §2).

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::errors::{ErrorCode, OprobeError};
use crate::model::{Report, Run, RunId, VerdictLevel};

/// What became of a run's case after its prove (`runs/<id>.case.json`): where the proven
/// change was saved, the run that verified it, and a production trace that observed it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaseRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<CaseSaved>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified: Option<CaseVerified>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed: Option<CaseObserved>,
}

/// The change was saved (`prove --save`, the app's Save).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaseSaved {
    /// Where, for people: the file, or `[operators.NAME] in FILE`.
    pub to: String,
    /// The OPERATOR argument that runs the saved operator (absent for an entry of another
    /// config file).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_ref: Option<String>,
}

/// A run of the proven operator on the same workload, checked against the proof.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaseVerified {
    pub run_id: String,
    pub prove_id: String,
    pub held: crate::app::Held,
    pub observed_ratio: f64,
}

/// What a production trace saved after the change was deployed showed against the one the proof
/// replayed (`oprobe show BEFORE AFTER`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaseObserved {
    /// The trace file.
    pub file: String,
    /// Absent in a case 12.x recorded, which compared the trace with the run and judged nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<crate::analysis::change::ChangeVerdict>,
    pub objective: crate::app::ProveObjective,
    /// The objective after against before: 0.1 is 10 % higher.
    pub observed_ratio: f64,
}

/// Sidecar summary of a run (`runs/<id>.json`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunSummary {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The `oprobe prove` this run is a trial of (hidden from `show --list` unless `--all`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_name: Option<String>,
    pub target_display: String,
    pub started_at: String,
    pub window_s: f64,
    pub verdict_level: VerdictLevel,
    pub headline: String,
    pub ops_per_s: f64,
    pub p50_ms: f64,
    pub p99_ms: f64,
    pub error_ratio: f64,
    /// The run file (filled in when listing; not stored).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Why the run is partial: `budget` (a safety budget stopped it) or `interrupted`
    /// (stopped early); absent for a complete run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<String>,
    /// The target identity of the run's spec (`store::TargetId`, empty when it does not
    /// resolve). Required, so sidecars written without it are rebuilt from the run file.
    pub target_id: String,
    /// `report.spec.workload_hash()`: runs with the same target and workload hash compare.
    pub workload_hash: String,
    /// Findings that name an operator remedy (a case to work on, 10.0 P4).
    pub remedies_count: u64,
    /// The run's case state (filled in when listing; not stored).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case: Option<crate::app::CaseState>,
    /// The workload preset (absent in summaries written before 5.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// Throttled responses / requests (absent in summaries written before 5.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throttled_request_ratio: Option<f64>,
}

impl From<&Report> for RunSummary {
    fn from(r: &Report) -> Self {
        Self {
            id: r.run.id.clone(),
            label: r.run.label.clone(),
            parent_id: r.run.parent_id.clone(),
            target_name: r.target.name.clone(),
            target_display: r.target.display.clone(),
            started_at: r.run.started_at.clone(),
            window_s: r.run.window_s,
            verdict_level: r.verdict.level,
            headline: r.verdict.headline.clone(),
            ops_per_s: r.summary.ops_per_s,
            p50_ms: r.summary.latency.p50,
            p99_ms: r.summary.latency.p99,
            error_ratio: r.summary.error_rate,
            path: None,
            partial: r.run.partial.as_ref().map(|p| p.reason.as_str().to_owned()),
            target_id: r
                .spec
                .target_id()
                .map(|t| t.to_string())
                .unwrap_or_default(),
            workload_hash: r.spec.workload_hash(),
            preset: Some(r.workload.preset.clone()),
            throttled_request_ratio: Some(r.summary.throttled_request_ratio),
            remedies_count: r
                .findings
                .iter()
                .filter(|f| f.remedy.path.is_some())
                .count() as u64,
            case: None,
        }
    }
}

impl RunSummary {
    /// The run's storage scheme (`s3`, `gcs`, `fs`, …; a lab is S3), from its target identity.
    pub fn scheme(&self) -> Option<&str> {
        let (scheme, _) = self.target_id.split_once("://")?;
        Some(if scheme == "lab" { "s3" } else { scheme }).filter(|s| !s.is_empty())
    }
}

/// Encode a run as `oprobe.run/10` in memory (tests and small exports; the store streams to
/// disk with [`super::runfile::write_run`]).
#[cfg(test)]
pub(crate) fn encode_run(run: &Run) -> Result<Vec<u8>> {
    let dir = tempdir_for_encode()?;
    let path = dir.join("run.oprobe");
    super::runfile::write_run(&path, run, None)?;
    let bytes = std::fs::read(&path)?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(bytes)
}

#[cfg(test)]
fn tempdir_for_encode() -> Result<PathBuf> {
    let d = std::env::temp_dir().join(format!(
        "oprobe-encode-{}-{}",
        std::process::id(),
        RunId::new()
    ));
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

/// Decode an `oprobe.run/10` stream (other versions are refused with a hint; a damaged or
/// truncated file of this version says so, not that it is of another version).
pub(crate) fn decode_run(r: impl Read) -> Result<Run> {
    super::runfile::read_run(r).map_err(|e| {
        let msg = format!("{e:#}");
        let invalid = |hint: &str| -> anyhow::Error {
            crate::errors::OprobeError::new(
                crate::errors::ErrorCode::UsageInvalidArgument,
                msg.clone(),
            )
            .with_hint(hint.to_owned())
            .into()
        };
        // An I/O error of the system (a sharing violation, a permission) is what it says, not a
        // damaged file; a file that ends early is, and so is one the zstd decoder rejects (its
        // errors are I/O errors without an OS code).
        let io = e.chain().find_map(|c| c.downcast_ref::<std::io::Error>());
        if io.is_some_and(|io| {
            io.raw_os_error().is_some() && io.kind() != std::io::ErrorKind::UnexpectedEof
        }) {
            return e;
        }
        if msg.contains("is not supported") {
            invalid(
                "run files of other oprobe versions are not read: re-run the workload with this oprobe",
            )
        } else if msg.contains("not an oprobe run file") {
            invalid("pass an `.oprobe` run file, a report `.json` or an `oprobe-trace` file")
        } else if msg.contains(super::runfile::TOO_LARGE) {
            // No setting makes this file readable. A run of this oprobe never writes one
            // (`RunFileStream` keeps to what a reader takes); one of 9.2 or earlier could,
            // from a long run with many failed operations.
            invalid(
                "run the workload again with this oprobe: it keeps a run file within what it reads",
            )
        } else {
            invalid("the run file is damaged or truncated: copy it again, or re-run the workload")
        }
    })
}

/// Write a run file (streamed in segments, moved into place when complete).
pub fn write_run_file(path: &Path, run: &Run) -> Result<()> {
    super::runfile::write_run(path, run, None).map(|_| ())
}

/// Read a run file.
pub fn read_run_file(path: &Path) -> Result<Run> {
    let f = std::fs::File::open(path)
        .with_context(|| format!("cannot open run file `{}`", path.display()))?;
    decode_run(f).with_context(|| format!("cannot read run file `{}`", path.display()))
}

type Parsed = std::collections::HashMap<PathBuf, ((std::time::SystemTime, u64), serde_json::Value)>;
static PARSED: std::sync::Mutex<Option<Parsed>> = std::sync::Mutex::new(None);

/// Forget the parsed proves of directory `dir` that `kept` (by prove id) no longer lists.
fn forget_proves(dir: &Path, kept: impl Fn(&str) -> bool) {
    if let Ok(mut parsed) = PARSED.lock()
        && let Some(m) = parsed.as_mut()
    {
        m.retain(|path, _| {
            path.parent() != Some(dir)
                || path
                    .file_name()
                    .and_then(|n| n.to_str()?.strip_suffix(".prove.json"))
                    .is_some_and(&kept)
        });
    }
}

/// A prove file's JSON, parsed once per version of the file (its modification time and
/// length): the app lists the store every time it changes, and opens a run with its proves.
fn parsed_prove(path: &Path) -> Option<serde_json::Value> {
    let meta = std::fs::metadata(path).ok()?;
    let print = (meta.modified().ok()?, meta.len());
    if let Ok(parsed) = PARSED.lock()
        && let Some((p, v)) = parsed.as_ref().and_then(|m| m.get(path))
        && *p == print
    {
        return Some(v.clone());
    }
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    if let Ok(mut parsed) = PARSED.lock() {
        parsed
            .get_or_insert_default()
            .insert(path.to_owned(), (print, v.clone()));
    }
    Some(v)
}

/// Whether `path` still names the file `f` is open on (not unlinked or replaced).
fn still_linked(f: &std::fs::File, path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (f.metadata(), std::fs::metadata(path)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        // Windows refuses to delete a file another handle has open.
        let _ = f;
        path.exists()
    }
}

/// Whether a run may still be writing the run file `tmp`: its lock is held, or cannot be tried.
fn in_use(tmp: &Path) -> bool {
    !std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(tmp)
        .is_ok_and(|f| f.try_lock().is_ok())
}

/// A run id reserved in the store ([`RunStore::reserve`]): its empty `<id>.oprobe.tmp`,
/// removed when dropped unless [`Reservation::keep`] handed it to the run file's writer.
#[derive(Debug)]
pub(crate) struct Reservation {
    /// The file, and its handle: locked for the run's life, which tells
    /// [`RunStore::sweep_stale_temporaries`] that the run is still going.
    tmp: Option<(PathBuf, std::fs::File)>,
}

impl Reservation {
    /// The run file's writer owns the file now. It writes through this handle: on Windows the
    /// lock refuses every other one.
    pub(crate) fn keep(mut self) -> Option<std::fs::File> {
        self.tmp.take().map(|(_, file)| file)
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some((t, file)) = self.tmp.take() {
            // Closed first: Windows does not remove a file still open.
            drop(file);
            let _ = std::fs::remove_file(t);
        }
    }
}

/// Runs under one directory.
#[derive(Clone, Debug)]
pub struct RunStore {
    dir: PathBuf,
}

impl RunStore {
    pub(crate) fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn run_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.oprobe"))
    }

    fn sidecar_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// The case record of run `id` (`<id>.case.json`, 10.0 P4): what became of its finding
    /// after the prove, which the prove result alone does not say.
    fn case_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.case.json"))
    }

    /// The case record of run `id` (empty when none is stored).
    pub(crate) fn case(&self, id: &str) -> CaseRecord {
        std::fs::read(self.case_path(id))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Change the case record of stored run `id`, under an exclusive lock on its
    /// `<id>.case.lock`: the CLI and the app may update one case at once, and a read-modify-
    /// write without it lost one of the changes (10.1). The lock is released when its file
    /// handle closes, a crashed process's included.
    pub(crate) fn update_case(&self, id: &str, f: impl FnOnce(&mut CaseRecord)) -> Result<()> {
        anyhow::ensure!(RunId::parse(id).is_some(), "invalid run id `{id}`");
        std::fs::create_dir_all(&self.dir)?;
        let _lock = self.lock_case(id)?;
        let mut c = self.case(id);
        f(&mut c);
        super::atomic_write(
            &self.case_path(id),
            serde_json::to_string_pretty(&c)?.as_bytes(),
        )
    }

    /// Reserve run id `id` before the run writes anything: its in-progress file
    /// `<id>.oprobe.tmp`, created only when neither it nor a stored run or prove of that id
    /// exists (`AlreadyExists` otherwise: the caller takes another id). Two processes can mint
    /// one id in the same millisecond (1 in 64); 11.1 caught that only for runs with a
    /// pending-cleanup marker, and two `lab://` runs wrote one `<id>.oprobe.tmp`.
    pub(crate) fn reserve(&self, id: &str) -> std::io::Result<Reservation> {
        if RunId::parse(id).is_none() {
            return Err(std::io::Error::other(format!("invalid run id `{id}`")));
        }
        super::create_private_dir_all(&self.dir).map_err(|e| match e.kind() {
            // A file is in the directory's way (on Windows, anywhere on its path): not a run
            // that has this id, which another id gets past.
            std::io::ErrorKind::AlreadyExists => {
                std::io::Error::new(std::io::ErrorKind::NotADirectory, e)
            }
            _ => e,
        })?;
        if self.run_path(id).exists() || self.prove_path(id).exists() {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        let mut tmp = self.run_path(id).into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let file = super::private_file_new(&tmp)?;
        // A file system without locks: the sweep cannot lock the file either, and keeps it.
        let _ = file.try_lock();
        Ok(Reservation {
            tmp: Some((tmp, file)),
        })
    }

    /// Lock `<id>.case.lock` exclusively. A lock taken on a file that [`Self::delete`] has
    /// unlinked meanwhile is no lock (another process can create and lock a new file): it is
    /// taken again on the file the path names now. (11.1 unlinked the file while another
    /// process held it, and two processes held "the" lock.)
    fn lock_case(&self, id: &str) -> Result<std::fs::File> {
        let path = self.dir.join(format!("{id}.case.lock"));
        loop {
            let lock = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)?;
            lock.lock()?;
            if still_linked(&lock, &path) {
                return Ok(lock);
            }
        }
    }

    /// Save a run (file + sidecar). Returns the run file path.
    pub(crate) fn save(&self, run: &Run) -> Result<PathBuf> {
        let id = run.id();
        anyhow::ensure!(RunId::parse(id).is_some(), "invalid run id `{id}`");
        let path = self.run_path(id);
        let reserved = self.reserve(id).map_err(|e| {
            anyhow::Error::new(e).context(format!("cannot save run `{id}`: its id is taken"))
        })?;
        super::runfile::write_run(&path, run, reserved.keep())?;
        let summary = RunSummary::from(&run.report);
        super::atomic_write(
            &self.sidecar_path(id),
            serde_json::to_string_pretty(&summary)?.as_bytes(),
        )?;
        Ok(path)
    }

    /// Save a run whose rows were streamed to its run file during the run
    /// ([`super::runfile::RunFileStream`]): the report is appended and the file moved into
    /// place; `run.ops` / `run.reqs` (the in-memory sample) are not written again.
    pub(crate) fn save_streamed(
        &self,
        run: &Run,
        stream: &super::runfile::RunFileStream,
    ) -> Result<PathBuf> {
        let id = run.id();
        anyhow::ensure!(RunId::parse(id).is_some(), "invalid run id `{id}`");
        anyhow::ensure!(
            stream.path() == self.run_path(id),
            "the streamed run file is not `{}`",
            self.run_path(id).display()
        );
        let path = stream.finish(&run.report, &run.units)?;
        let summary = RunSummary::from(&run.report);
        super::atomic_write(
            &self.sidecar_path(id),
            serde_json::to_string_pretty(&summary)?.as_bytes(),
        )?;
        Ok(path)
    }

    /// Ids of stored runs, oldest first.
    pub(crate) fn ids(&self) -> Result<Vec<String>> {
        let rd = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(e).with_context(|| format!("cannot list `{}`", self.dir.display()));
            }
        };
        let mut ids: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let id = name.strip_suffix(".oprobe")?;
                RunId::parse(id).map(|_| id.to_owned())
            })
            .collect();
        ids.sort();
        Ok(ids)
    }

    /// Remove what crashed processes left in the store, a day on: the run file of a run that
    /// never finished (`<id>.oprobe.tmp`) and the temporaries of an atomic write
    /// (`.<name>.tmp-<pid>-<n>`). A run in progress holds a lock on its file, whatever the
    /// file's age (12.0: a slow run writes nothing for long, and lost its file), and an atomic
    /// write lasts moments. A run file whose run left a pending-cleanup marker is left to the
    /// marker's sweep, which removes it once the run's test data is gone. (11.1 kept them for
    /// good when no marker named them: `lab://`, `memory://`, `--read-only`, `--existing`.)
    pub(crate) fn sweep_stale_temporaries(&self) {
        const STALE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let pending = self.dir.parent().map(super::pending::dir);
        for e in rd.filter_map(|e| e.ok()) {
            let name = e.file_name().to_string_lossy().into_owned();
            let run_tmp = name
                .strip_suffix(".oprobe.tmp")
                .filter(|id| RunId::parse(id).is_some());
            let write_tmp = name.starts_with('.') && name.contains(".tmp-");
            if run_tmp.is_none() && !write_tmp {
                continue;
            }
            if let (Some(id), Some(p)) = (run_tmp, &pending)
                && p.join(id).exists()
            {
                continue;
            }
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > STALE);
            if old
                && e.file_type().is_ok_and(|t| t.is_file())
                && (run_tmp.is_none() || !in_use(&e.path()))
            {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    /// Summaries of stored runs, newest first (sidecars are rebuilt when missing).
    pub(crate) fn list(&self) -> Result<Vec<RunSummary>> {
        self.sweep_stale_temporaries();
        let mut out = Vec::new();
        for id in self.ids()?.into_iter().rev() {
            let side = self.sidecar_path(&id);
            let summary = match std::fs::read(&side)
                .ok()
                .and_then(|b| serde_json::from_slice::<RunSummary>(&b).ok())
            {
                Some(s) => s,
                None => match read_run_file(&self.run_path(&id)) {
                    Ok(run) => {
                        let s = RunSummary::from(&run.report);
                        let _ = super::atomic_write(
                            &side,
                            serde_json::to_string_pretty(&s)?.as_bytes(),
                        );
                        s
                    }
                    // Listed as damaged, not left out: 9.3.3 hid it, and `last` silently
                    // named the run before it. (A run in progress is a `.tmp` file, never
                    // listed: a stored run file that does not read is damaged.)
                    Err(e) => RunSummary {
                        id: id.clone(),
                        target_display: "(damaged)".into(),
                        verdict_level: VerdictLevel::Review,
                        headline: format!(
                            "damaged: the run file cannot be read ({}); remove it with `oprobe show --rm {id}`",
                            format!("{e:#}").lines().next().unwrap_or_default()
                        ),
                        ..Default::default()
                    },
                },
            };
            out.push(RunSummary {
                path: Some(self.run_path(&id).display().to_string()),
                ..summary
            });
        }
        Ok(out)
    }

    /// Resolve a RUNREF: a run id, a unique id prefix, `last`, `last~N`, a label (newest run
    /// with it), or a path to a `.oprobe` / report `.json` file.
    pub(crate) fn resolve(&self, r: &str) -> Result<PathBuf> {
        let unknown = |msg: String| -> anyhow::Error {
            OprobeError::new(ErrorCode::UsageUnknownRun, msg)
                .with_hint("list runs with `oprobe show --list`")
                .into()
        };
        // An empty reference is a prefix of every id: 11.1 resolved it to the only run, and
        // `show --rm "$EMPTY"` deleted it.
        if r.trim().is_empty() {
            return Err(OprobeError::new(ErrorCode::UsageUnknownRun, "empty run reference")
                .with_hint("name a run: its id, `last`, a label or a file; list them with `oprobe show --list`")
                .into());
        }
        let p = Path::new(r);
        let looks_like_path = r.contains('/')
            || r.contains(std::path::MAIN_SEPARATOR)
            || r.ends_with(".oprobe")
            || r.ends_with(".json");
        if looks_like_path {
            return if p.is_file() {
                Ok(p.to_path_buf())
            } else {
                Err(unknown(format!("no run file `{r}`")))
            };
        }
        let ids = self.ids()?;
        // `last` and `last~N`; a label such as `last-good` is a label (11.1 refused it).
        if let Some(rest) = r
            .strip_prefix("last")
            .filter(|rest| rest.is_empty() || rest.starts_with('~'))
        {
            // `last` names the runs the user made, never prove's trials (U4).
            let ids = self.top_level_ids()?;
            let n = match rest {
                "" => 0,
                _ => rest
                    .strip_prefix('~')
                    .and_then(|n| n.parse::<usize>().ok())
                    .ok_or_else(|| {
                        unknown(format!("invalid run reference `{r}` (last, last~N)"))
                    })?,
            };
            return ids
                .iter()
                .rev()
                .nth(n)
                .map(|id| self.run_path(id))
                .ok_or_else(|| {
                    if ids.is_empty() {
                        // An empty list is no help on the first command (N6).
                        OprobeError::new(ErrorCode::UsageUnknownRun, "no runs yet")
                            .with_hint("profile the local lab with `oprobe demo`, or an operator with `oprobe run URL`")
                            .into()
                    } else {
                        unknown(format!("`{r}`: only {} runs are stored", ids.len()))
                    }
                });
        }
        if ids.iter().any(|i| i == r) {
            return Ok(self.run_path(r));
        }
        let matches: Vec<&String> = ids.iter().filter(|i| i.starts_with(r)).collect();
        match matches.len() {
            1 => return Ok(self.run_path(matches[0])),
            n if n > 1 => {
                return Err(OprobeError::new(
                    ErrorCode::UsageUnknownRun,
                    format!("run reference `{r}` is ambiguous ({n} runs match)"),
                )
                .with_hint(format!(
                    "use more characters: {}",
                    matches
                        .iter()
                        .rev()
                        .take(5)
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
                .into());
            }
            _ => {}
        }
        if let Some(s) = self
            .list()?
            .into_iter()
            .find(|s| s.label.as_deref() == Some(r))
        {
            return Ok(self.run_path(&s.id));
        }
        // A file is recognised by its content, whatever its name (docs/cli.md): one named like
        // neither a path nor a run file (`profile`, `trace.bin`) is a file when no run is
        // (9.3.3 refused it).
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        // A proof where a run is asked for (`prove last-prove`): its run is what can be proved
        // again.
        if let Ok(Some(path)) = self.resolve_prove(r) {
            let run = std::fs::read(&path)
                .ok()
                .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
                .and_then(|v| Some(v.get("run_id")?.as_str()?.to_owned()));
            return Err(OprobeError::new(
                ErrorCode::UsageUnknownRun,
                match &run {
                    Some(run) => format!("`{r}` is a proof of the run {run}, not a run"),
                    None => format!("`{r}` is a proof, not a run"),
                },
            )
            .with_hint(match run {
                Some(run) => format!("name the run: `{run}`; see the proof with `oprobe show {r}`"),
                None => format!("see the proof with `oprobe show {r}`"),
            })
            .into());
        }
        Err(unknown(format!("no run matches `{r}`")))
    }

    /// The summary of the run RUNREF `r` names: its sidecar, without decoding the run (the
    /// run file is read only for a file outside the store or a missing sidecar).
    pub fn summary(&self, r: &str) -> Result<RunSummary> {
        let path = self.resolve(r)?;
        let stored = path.parent() == Some(self.dir.as_path())
            && path.extension().is_some_and(|e| e == "oprobe")
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(RunId::parse)
                .is_some();
        if stored
            && let Some(s) = std::fs::read(path.with_extension("json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<RunSummary>(&b).ok())
        {
            return Ok(s);
        }
        Ok(RunSummary::from(&load_path(&path)?.report))
    }

    /// Load a run by RUNREF. A report `.json` file loads without trace rows.
    pub fn load(&self, r: &str) -> Result<Run> {
        let path = self.resolve(r)?;
        load_path(&path)
    }

    /// Delete a stored run (file and sidecar; stored proves keep standing on their own).
    pub(crate) fn delete(&self, id: &str) -> Result<()> {
        let p = self.run_path(id);
        std::fs::remove_file(&p).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow::Error::new(OprobeError::new(
                    ErrorCode::UsageUnknownRun,
                    format!("no run `{id}`"),
                ))
            } else {
                anyhow::Error::new(e).context(format!("cannot delete `{}`", p.display()))
            }
        })?;
        let _ = std::fs::remove_file(self.sidecar_path(id));
        // Under the case's lock: an update in progress finishes first, and one waiting takes
        // the lock again on a new file.
        let lock = self.lock_case(id).ok();
        let _ = std::fs::remove_file(self.case_path(id));
        if lock.is_some() {
            let _ = std::fs::remove_file(self.dir.join(format!("{id}.case.lock")));
        }
        drop(lock);
        Ok(())
    }

    /// Ids of the runs the user made (not prove trials), oldest first.
    pub(crate) fn top_level_ids(&self) -> Result<Vec<String>> {
        let mut v: Vec<String> = self
            .list()?
            .into_iter()
            .filter(|s| s.parent_id.is_none())
            .map(|s| s.id)
            .collect();
        v.reverse();
        Ok(v)
    }

    /// Ids of the trial runs of prove `parent`.
    pub(crate) fn children(&self, parent: &str) -> Result<Vec<String>> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|s| s.parent_id.as_deref() == Some(parent))
            .map(|s| s.id)
            .collect())
    }

    fn prove_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.prove.json"))
    }

    /// Save the result of a prove (`<id>.prove.json`).
    pub(crate) fn save_prove(&self, id: &str, result: &serde_json::Value) -> Result<PathBuf> {
        anyhow::ensure!(RunId::parse(id).is_some(), "invalid prove id `{id}`");
        let path = self.prove_path(id);
        // Never over another prove's result (two processes that minted one id).
        super::atomic_write_new(&path, serde_json::to_string_pretty(result)?.as_bytes())?;
        Ok(path)
    }

    /// Whether the store holds prove `id` (not a result read from a file elsewhere).
    pub(crate) fn holds_prove(&self, id: &str) -> bool {
        RunId::parse(id).is_some() && self.prove_path(id).is_file()
    }

    /// Store the result of prove `id` again (it changed after [`Self::save_prove`]: `--save`).
    pub(crate) fn replace_prove(&self, id: &str, result: &serde_json::Value) -> Result<PathBuf> {
        anyhow::ensure!(RunId::parse(id).is_some(), "invalid prove id `{id}`");
        let path = self.prove_path(id);
        super::atomic_write(&path, serde_json::to_string_pretty(result)?.as_bytes())?;
        Ok(path)
    }

    /// The stored proves (their JSON results), newest first.
    pub fn proves(&self) -> Result<Vec<serde_json::Value>> {
        let rd = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut v: Vec<(String, serde_json::Value)> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let id = name.strip_suffix(".prove.json")?.to_owned();
                Some((id, parsed_prove(&e.path())?))
            })
            .collect();
        forget_proves(&self.dir, |id| v.iter().any(|x| x.0 == id));
        v.sort_by(|a, b| b.0.cmp(&a.0));
        Ok(v.into_iter().map(|x| x.1).collect())
    }

    /// Ids of stored proves, oldest first.
    pub(crate) fn prove_ids(&self) -> Result<Vec<String>> {
        let rd = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut ids: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let id = name.strip_suffix(".prove.json")?;
                RunId::parse(id).map(|_| id.to_owned())
            })
            .collect();
        ids.sort();
        Ok(ids)
    }

    /// Resolve a prove reference: a `.prove.json` path, `last-prove`, an exact `prove_id`, or
    /// an unambiguous `prove_id` prefix (when no stored run matches `r`).
    pub(crate) fn resolve_prove(&self, r: &str) -> Result<Option<PathBuf>> {
        let r = r.trim();
        if r.is_empty() {
            // Never a prefix of every prove id.
            return Err(OprobeError::new(ErrorCode::UsageUnknownRun, "empty run reference")
                .with_hint("name a run: its id, `last`, a label or a file; list them with `oprobe show --list`")
                .into());
        }
        let p = Path::new(r);
        if r.ends_with(".prove.json") {
            return if p.is_file() {
                Ok(Some(p.to_path_buf()))
            } else {
                Err(
                    OprobeError::new(ErrorCode::UsageUnknownRun, format!("no prove file `{r}`"))
                        .with_hint("list proves with `oprobe show --list`")
                        .into(),
                )
            };
        }
        if (r.contains('/') || r.contains(std::path::MAIN_SEPARATOR) || r.ends_with(".json"))
            && p.is_file()
            && let Ok(raw) = std::fs::read(p)
            && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&raw)
            && v.get("prove_id").is_some()
            && v.get("verdict").is_some()
        {
            return Ok(Some(p.to_path_buf()));
        }
        let pids = self.prove_ids()?;
        if r == "last-prove" {
            return pids
                .last()
                .map(|id| Ok(Some(self.prove_path(id))))
                .unwrap_or_else(|| {
                    Err(
                        OprobeError::new(ErrorCode::UsageUnknownRun, "no proves yet")
                            .with_hint("run `oprobe prove RUN` first")
                            .into(),
                    )
                });
        }
        if pids.iter().any(|id| id == r) {
            return Ok(Some(self.prove_path(r)));
        }
        if r == "last" || r.starts_with("last~") {
            return Ok(None);
        }
        // Only treat `r` as a prove prefix when no stored run starts with `r`.
        if self.ids()?.iter().any(|id| id.starts_with(r)) {
            return Ok(None);
        }
        let matches: Vec<&String> = pids.iter().filter(|id| id.starts_with(r)).collect();
        match matches.len() {
            0 => Ok(None),
            1 => Ok(Some(self.prove_path(matches[0]))),
            n => Err(OprobeError::new(
                ErrorCode::UsageUnknownRun,
                format!("prove reference `{r}` is ambiguous ({n} proves match)"),
            )
            .with_hint(format!(
                "use more characters: {}",
                matches
                    .iter()
                    .rev()
                    .take(5)
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
            .into()),
        }
    }

    /// Delete a stored prove and its trial runs. `false` when `id` is not a prove.
    pub(crate) fn delete_prove(&self, id: &str) -> Result<bool> {
        let p = self.prove_path(id);
        if !p.is_file() {
            return Ok(false);
        }
        for c in self.children(id)? {
            self.delete(&c)?;
        }
        std::fs::remove_file(&p)?;
        Ok(true)
    }

    /// The files of stored run (or prove) `id` that exist: its run file and sidecar, or a
    /// prove's result and its trial runs' files.
    fn files_of(&self, id: &str) -> Result<Vec<PathBuf>> {
        let mut v = Vec::new();
        let mut push = |p: PathBuf| {
            if !v.contains(&p) {
                v.push(p);
            }
        };
        let prove = self.prove_path(id);
        if prove.is_file() {
            for c in self.children(id)? {
                for f in self.files_of(&c)? {
                    push(f);
                }
            }
            push(prove);
        }
        let run_file = self.run_path(id);
        if run_file.is_file() {
            push(run_file);
        }
        let sidecar = self.sidecar_path(id);
        if sidecar.is_file() {
            push(sidecar);
        }
        let case = self.case_path(id);
        if case.is_file() {
            push(case);
        }
        let lock = self.dir.join(format!("{id}.case.lock"));
        if lock.is_file() {
            push(lock);
        }
        Ok(v)
    }

    /// Move the files of runs `ids` into `trash` (a new directory), where
    /// [`Self::restore_from`] finds them again. Nothing is deleted.
    pub(crate) fn move_to(&self, ids: &[String], trash: &Path) -> Result<()> {
        super::create_private_dir_all(trash)
            .with_context(|| format!("cannot create `{}`", trash.display()))?;
        // All or nothing: a move that fails puts the files already moved back.
        let mut moved: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
        let undo = |moved: &[(std::path::PathBuf, std::path::PathBuf)]| {
            for (from, to) in moved.iter().rev() {
                let _ = std::fs::rename(to, from);
            }
            let _ = std::fs::remove_dir(trash);
        };
        for id in ids {
            let files = match self.files_of(id) {
                Ok(f) => f,
                Err(e) => {
                    undo(&moved);
                    return Err(e);
                }
            };
            if files.is_empty() {
                undo(&moved);
                return Err(
                    OprobeError::new(ErrorCode::UsageUnknownRun, format!("no run `{id}`")).into(),
                );
            }
            for f in files {
                let to = trash.join(f.file_name().expect("a stored file has a name"));
                if let Err(e) = std::fs::rename(&f, &to) {
                    undo(&moved);
                    return Err(anyhow::Error::new(e).context(format!(
                        "cannot move `{}` to `{}`",
                        f.display(),
                        to.display()
                    )));
                }
                moved.push((f, to));
            }
        }
        Ok(())
    }

    /// Move every file of `trash` (made by [`Self::move_to`]) back into the store, then remove
    /// `trash`. A file the store has again meanwhile is kept and the trashed one dropped.
    pub(crate) fn restore_from(&self, trash: &Path) -> Result<()> {
        super::create_private_dir_all(&self.dir)?;
        let rd = std::fs::read_dir(trash)
            .with_context(|| format!("cannot read `{}`", trash.display()))?;
        for e in rd {
            let from = e?.path();
            let Some(name) = from.file_name() else {
                continue;
            };
            let to = self.dir.join(name);
            if !to.exists() {
                std::fs::rename(&from, &to).with_context(|| {
                    format!("cannot move `{}` to `{}`", from.display(), to.display())
                })?;
            }
        }
        std::fs::remove_dir_all(trash)
            .with_context(|| format!("cannot remove `{}`", trash.display()))?;
        Ok(())
    }
}

/// The value of the first `"format": "…"` member in `head` (the start of a JSON document;
/// oprobe and oprobe-trace write it first).
fn format_in_prefix(head: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(head).ok().or_else(|| {
        // A prefix cut inside a multi-byte character: read up to it.
        let e = std::str::from_utf8(head).err()?;
        std::str::from_utf8(&head[..e.valid_up_to()]).ok()
    })?;
    let rest = &text[text.find("\"format\"")? + 8..];
    let rest = rest.trim_start().strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    let v = &rest[..end];
    (!v.contains('\\')).then(|| v.to_owned())
}

/// The whole file and its `format`, when `path` starts like a JSON document (a run file is a
/// zstd stream: only its first bytes are read).
fn json_document(path: &Path) -> Option<(Vec<u8>, String)> {
    use std::io::Read;
    let mut head = [0u8; 512];
    let n = std::fs::File::open(path).ok()?.read(&mut head).ok()?;
    if !crate::trace::TraceFile::sniff(&head[..n]) {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let format = format_in_prefix(&bytes[..bytes.len().min(4096)]).or_else(|| {
        #[derive(serde::Deserialize)]
        struct Format {
            #[serde(default)]
            format: Option<String>,
        }
        serde_json::from_slice::<Format>(&bytes)
            .ok()
            .map(|f| f.format.unwrap_or_default())
    });
    Some((bytes, format.unwrap_or_default()))
}

/// Load a run file, a production trace written by `oprobe-trace` (`oprobe.trace/11` or `/10`; whatever
/// its extension: recognised by its content), or a report `.json` (without trace rows).
pub(crate) fn load_path(path: &Path) -> Result<Run> {
    let doc = json_document(path);
    let format = doc.as_ref().map(|(_, f)| f.clone());
    if let Some((bytes, f)) = doc.filter(|(_, f)| f.starts_with("oprobe.trace/")) {
        if !crate::trace::TraceFile::reads(&f) {
            return Err(OprobeError::new(
                ErrorCode::UsageInvalidArgument,
                format!(
                    "`{}` is a trace of format `{f}`; this oprobe reads `{}`",
                    path.display(),
                    crate::trace::TRACE_FORMATS_READ.join("` and `")
                ),
            )
            .with_hint("open it with the oprobe release that matches the oprobe-trace version that wrote it")
            .into());
        }
        let file = crate::trace::TraceFile::from_slice(&bytes, &path.display().to_string())
            .map_err(|e| {
                anyhow::Error::new(
                    OprobeError::new(
                        ErrorCode::UsageInvalidArgument,
                        format!("cannot read trace file `{}`: {e}", path.display()),
                    )
                    .with_hint("save the profile again with oprobe-trace's `Handle::save`"),
                )
            })?;
        drop(bytes);
        return Ok(crate::model::trace_file::trace_run(file, path)?);
    }
    let is_json = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("json"));
    if is_json || format.is_some() {
        let report = crate::report::load_json(path)?;
        return Ok(Run {
            report,
            ops: Vec::new(),
            reqs: Vec::new(),
            units: Vec::new(),
        });
    }
    read_run_file(path)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 11.0: `update_case` is a read-modify-write; two processes (the CLI and the app) that
    /// update one case at once lost one of the changes in 10.1.
    #[test]
    fn concurrent_case_updates_lose_nothing() {
        let d = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(RunStore::new(d.path().join("runs")));
        std::fs::create_dir_all(d.path().join("runs")).unwrap();
        let id = RunId::new().to_string();
        std::thread::scope(|s| {
            for _ in 0..4 {
                let (store, id) = (store.clone(), id.clone());
                s.spawn(move || {
                    for _ in 0..50 {
                        store
                            .update_case(&id, |c| {
                                let o = c.observed.get_or_insert(CaseObserved {
                                    file: String::new(),
                                    verdict: None,
                                    objective: crate::app::ProveObjective::P99,
                                    observed_ratio: 0.0,
                                });
                                o.observed_ratio += 1.0;
                            })
                            .unwrap();
                    }
                });
            }
        });
        assert_eq!(store.case(&id).observed.unwrap().observed_ratio, 200.0);
    }

    #[test]
    fn the_format_is_read_from_the_start_of_a_document() {
        let f = |s: &str| format_in_prefix(s.as_bytes());
        assert_eq!(
            f(r#"{"format":"oprobe.trace/10","x":1}"#).as_deref(),
            Some("oprobe.trace/10")
        );
        assert_eq!(
            f("{ \"format\" : \"oprobe.report/10\" }").as_deref(),
            Some("oprobe.report/10")
        );
        assert_eq!(f(r#"{"x":1}"#), None);
        assert_eq!(f(r#"{"format":"oprobe.tr"#), None);
        // Cut inside a multi-byte character.
        let mut b = r#"{"format":"a","k":"é"#.as_bytes().to_vec();
        b.pop();
        assert_eq!(format_in_prefix(&b).as_deref(), Some("a"));
    }
    /// A truncated run file of this version is damaged, not "of another version".
    #[test]
    fn a_truncated_run_file_is_called_damaged() {
        let bytes = encode_run(&sample_run("20261120-143005-a1b2", None)).unwrap();
        for cut in [bytes.len() / 2, bytes.len() - 3] {
            let e = decode_run(&bytes[..cut]).unwrap_err();
            let b = crate::errors::classify(&e, "s3");
            assert_eq!(
                b.code,
                crate::errors::ErrorCode::UsageInvalidArgument,
                "{e:#}"
            );
            let hint = b.hint.unwrap_or_default();
            assert!(hint.contains("damaged or truncated"), "{cut}: {hint}");
            assert!(!hint.contains("other oprobe versions"), "{hint}");
        }
    }

    /// A file that is not a run file (random bytes, another zstd file) is a usage error that
    /// says so, with a hint (9.0: `internal`, exit 1, no hint, for the zstd decoder's errors).
    #[test]
    fn a_file_that_is_not_a_run_file_says_so() {
        let random: Vec<u8> = (0..4096u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        let other_zstd = zstd::encode_all(&b"hello, this is not a run file at all"[..], 3).unwrap();
        for bytes in [&random[..], &other_zstd[..], b"plain text\n"] {
            let e = decode_run(bytes).unwrap_err();
            let b = crate::errors::classify(&e, "s3");
            assert_eq!(
                b.code,
                crate::errors::ErrorCode::UsageInvalidArgument,
                "{e:#}"
            );
            assert!(
                b.message.contains("not an oprobe run file"),
                "{}",
                b.message
            );
            let hint = b.hint.unwrap_or_default();
            assert!(hint.contains("`.oprobe` run file"), "{hint}");
        }
    }

    use crate::model::*;

    pub(crate) fn sample_run(id: &str, label: Option<&str>) -> Run {
        let p = crate::config::Profile::from_url("memory://");
        let mut snap = crate::trace::Snapshot {
            elapsed_s: 2.0,
            ..Default::default()
        };
        snap.summary.ops = 2;
        let rid = RunId::parse(id).unwrap();
        let mut run = build_run(ReportInput {
            run_id: &rid,
            target_name: Some("local".into()),
            profile: &p,
            knobs: &crate::config::Knobs::of(&p),
            effective: Default::default(),
            snapshot: snap,
            trace: Default::default(),
            cleanup: Default::default(),
            warnings: vec![],
            started_at: std::time::SystemTime::now(),
            ended_at: std::time::SystemTime::now(),
            spec: None,
        });
        run.report.run.label = label.map(str::to_owned);
        run.ops = (1..=2)
            .map(|i| {
                crate::trace::log::op_row(
                    i,
                    "stat",
                    format!("k{i}"),
                    i as i64 * 1000,
                    500,
                    0,
                    None,
                    false,
                    0,
                    [0, 0, 400, 0, 100],
                    1,
                )
            })
            .collect();
        run.reqs = run
            .ops
            .iter()
            .map(|o| ReqRow {
                t_us: o.t_us,
                op_id: o.op_id,
                attempt: 1,
                api: crate::trace::Api::HeadObject,
                service_op: None,
                method: "HEAD".into(),
                status: 200,
                protocol: WireProtocol::H1,
                reused: true,
                conn_id: 1,
                remote: Some("127.0.0.1:9000".parse().unwrap()),
                queue_us: 0,
                dns_us: 0,
                tcp_us: 0,
                proxy_us: 0,
                tls_us: 0,
                send_us: 10,
                ttfb_us: 380,
                body_us: 10,
                stall_us: 0,
                total_us: 400,
                bytes_up: 0,
                bytes_down: 0,
                request_id: Some("abc".into()),
                retry_after_ms: None,
                error_code: None,
                error: None,
                tls: None,
                tcp: None,
                detail: None,
            })
            .collect();
        run
    }

    /// 11.1 review: a run id two processes minted in the same millisecond is reserved by
    /// one of them; nothing is written over another run's file or prove.
    #[test]
    fn a_run_id_is_reserved_and_never_written_over() {
        let d = tempfile::tempdir().unwrap();
        let store = RunStore::new(d.path().join("runs"));
        let id = "20261120-143005-a1b2";
        let r = store.reserve(id).unwrap();
        let tmp = d.path().join("runs").join(format!("{id}.oprobe.tmp"));
        assert!(tmp.exists());
        let taken = store.reserve(id).unwrap_err();
        assert_eq!(taken.kind(), std::io::ErrorKind::AlreadyExists);
        // Given up (the run failed before it wrote its file): the name is free again.
        drop(r);
        assert!(!tmp.exists());
        // A stored run holds its id.
        store.save(&sample_run(id, None)).unwrap();
        let taken = store.reserve(id).unwrap_err();
        assert_eq!(taken.kind(), std::io::ErrorKind::AlreadyExists);
        let first = std::fs::read(store.run_path(id)).unwrap();
        assert!(store.save(&sample_run(id, Some("other"))).is_err());
        assert_eq!(std::fs::read(store.run_path(id)).unwrap(), first);
        // So does a stored prove.
        let pid = "20261120-143005-a1b3";
        store.save_prove(pid, &serde_json::json!({"a": 1})).unwrap();
        assert!(store.save_prove(pid, &serde_json::json!({"a": 2})).is_err());
        assert_eq!(
            store.reserve(pid).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        let names: Vec<_> = std::fs::read_dir(d.path().join("runs"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp"))
            .collect();
        assert!(names.is_empty(), "{names:?}");
    }

    /// 11.1 review: what a crashed run without a pending-cleanup marker left (its
    /// `.oprobe.tmp`, an atomic write's temporary) is swept a day on when runs are listed;
    /// a fresh one, and one a marker still names, stay.
    #[test]
    fn listing_sweeps_what_crashed_runs_left() {
        let d = tempfile::tempdir().unwrap();
        let runs = d.path().join("runs");
        let store = RunStore::new(&runs);
        std::fs::create_dir_all(&runs).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 86400);
        let file = |name: &str, aged: bool| {
            let p = runs.join(name);
            let f = std::fs::File::create(&p).unwrap();
            if aged {
                f.set_modified(old).unwrap();
            }
            p
        };
        let crashed = file("20261120-143005-a1b2.oprobe.tmp", true);
        let write = file(".20261120-143005-a1b2.json.tmp-123-abcd", true);
        let running = file("20261120-143006-a1b2.oprobe.tmp", false);
        let marked = file("20261120-143007-a1b2.oprobe.tmp", true);
        let pending = super::super::pending::dir(d.path());
        std::fs::create_dir_all(&pending).unwrap();
        std::fs::write(pending.join("20261120-143007-a1b2"), "{}").unwrap();
        let other = file("notes.txt", true);
        store.list().unwrap();
        assert!(!crashed.exists());
        assert!(!write.exists());
        assert!(running.exists());
        assert!(marked.exists());
        assert!(other.exists());
    }

    /// 11.1 review: deleting a run does not unlink its case lock under a process holding
    /// it: the delete waits for the update in progress.
    #[test]
    fn deleting_a_run_waits_for_its_case_update() {
        let d = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(RunStore::new(d.path().join("runs")));
        let id = "20261120-143005-a1b2";
        store.save(&sample_run(id, None)).unwrap();
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let updater = {
            let store = store.clone();
            std::thread::spawn(move || {
                store
                    .update_case(id, |c| {
                        held_tx.send(()).unwrap();
                        go_rx.recv().unwrap();
                        c.saved = Some(CaseSaved {
                            to: "op.toml".into(),
                            operator_ref: None,
                        });
                    })
                    .unwrap();
            })
        };
        held_rx.recv().unwrap();
        let deleter = {
            let store = store.clone();
            std::thread::spawn(move || store.delete(id).unwrap())
        };
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(
            !deleter.is_finished(),
            "the delete took a held lock's file away"
        );
        go_tx.send(()).unwrap();
        updater.join().unwrap();
        deleter.join().unwrap();
        let lock = d.path().join(format!("runs/{id}.case.lock"));
        assert!(!lock.exists());
        assert!(!d.path().join(format!("runs/{id}.case.json")).exists());
    }

    #[test]
    fn run_files_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let store = RunStore::new(d.path().join("runs"));
        let run = sample_run("20261120-143005-a1b2", Some("nightly"));
        let path = store.save(&run).unwrap();
        assert!(path.ends_with("20261120-143005-a1b2.oprobe"));
        let back = read_run_file(&path).unwrap();
        assert_eq!(back, run);
        // A segmented stream: the header first, the report last.
        let mut rd = super::super::runfile::RunFileReader::open(&path).unwrap();
        let mut kinds = Vec::new();
        while let Some(b) = rd.next_block().unwrap() {
            kinds.push(match b {
                super::super::runfile::Block::Header(h) => {
                    assert_eq!(h.format, crate::model::RUN_FORMAT);
                    "header"
                }
                super::super::runfile::Block::Segment(_) => "segment",
                super::super::runfile::Block::Interval(_) => "interval",
                super::super::runfile::Block::Report(_) => "report",
                super::super::runfile::Block::Units(_) => "units",
                super::super::runfile::Block::Unknown => "unknown",
            });
        }
        assert_eq!(kinds.first(), Some(&"header"));
        assert_eq!(kinds.last(), Some(&"report"));
        assert!(kinds.contains(&"segment"));
        // In memory too.
        assert_eq!(decode_run(&encode_run(&run).unwrap()[..]).unwrap(), run);
    }

    #[test]
    fn a_summary_reads_the_sidecar_not_the_run() {
        let d = tempfile::tempdir().unwrap();
        let store = RunStore::new(d.path().join("runs"));
        let run = sample_run("20261120-143005-a1b2", None);
        let path = store.save(&run).unwrap();
        // The run file is unreadable: the sidecar alone answers.
        std::fs::write(&path, b"not a run").unwrap();
        let s = store.summary("last").unwrap();
        assert_eq!(s.id, "20261120-143005-a1b2");
        assert_eq!(s.scheme(), RunSummary::from(&run.report).scheme());
        assert!(store.load("last").is_err());
        let lab = RunSummary {
            target_id: "lab://throttle/".into(),
            ..Default::default()
        };
        assert_eq!(lab.scheme(), Some("s3"));
        let gcs = RunSummary {
            target_id: "gcs://bucket/".into(),
            ..Default::default()
        };
        assert_eq!(gcs.scheme(), Some("gcs"));
        assert_eq!(RunSummary::default().scheme(), None);
    }

    /// U7: a damaged run file is listed as damaged, and `last` still names it (9.3.3 left it
    /// out of the list, and `last` moved to the run before it).
    #[test]
    fn a_damaged_run_is_listed_as_damaged() {
        let d = tempfile::tempdir().unwrap();
        let store = RunStore::new(d.path().join("runs"));
        store
            .save(&sample_run("20261120-143005-a1b2", None))
            .unwrap();
        std::fs::write(store.run_path("20261121-090000-e5f6"), b"not a run").unwrap();
        let list = store.list().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "20261121-090000-e5f6");
        assert!(
            list[0].headline.starts_with("damaged:"),
            "{}",
            list[0].headline
        );
        assert!(
            store
                .resolve("last")
                .unwrap()
                .ends_with("20261121-090000-e5f6.oprobe")
        );
    }

    /// N6: `last` with no runs points at a first run, not at an empty list.
    #[test]
    fn no_runs_yet_points_at_a_first_run() {
        let d = tempfile::tempdir().unwrap();
        let store = RunStore::new(d.path().join("runs"));
        let e = store.resolve("last").unwrap_err();
        let e = e.downcast_ref::<OprobeError>().unwrap();
        assert!(e.hint.as_deref().unwrap().contains("oprobe demo"), "{e:?}");
    }

    #[test]
    fn resolves_ids_prefixes_last_labels_and_paths() {
        let d = tempfile::tempdir().unwrap();
        let store = RunStore::new(d.path().join("runs"));
        for (id, label) in [
            ("20261120-143005-a1b2", Some("base")),
            ("20261120-150000-c3d4", None),
            ("20261121-090000-e5f6", Some("base")),
        ] {
            store.save(&sample_run(id, label)).unwrap();
        }
        let name = |p: PathBuf| p.file_stem().unwrap().to_string_lossy().into_owned();
        assert_eq!(name(store.resolve("last").unwrap()), "20261121-090000-e5f6");
        assert_eq!(
            name(store.resolve("last~2").unwrap()),
            "20261120-143005-a1b2"
        );
        assert_eq!(
            name(store.resolve("20261120-150000-c3d4").unwrap()),
            "20261120-150000-c3d4"
        );
        assert_eq!(
            name(store.resolve("20261121").unwrap()),
            "20261121-090000-e5f6"
        );
        assert_eq!(name(store.resolve("base").unwrap()), "20261121-090000-e5f6");
        let p = store.run_path("20261120-150000-c3d4");
        assert_eq!(store.resolve(p.to_str().unwrap()).unwrap(), p);
        for (bad, code) in [
            ("2026112", ErrorCode::UsageUnknownRun), // ambiguous
            ("last~9", ErrorCode::UsageUnknownRun),
            ("nope", ErrorCode::UsageUnknownRun),
            ("/no/such.oprobe", ErrorCode::UsageUnknownRun),
        ] {
            let e = store.resolve(bad).unwrap_err();
            assert_eq!(crate::errors::classify(&e, "s3").code, code, "{bad}");
        }
        // 11.1 review: an empty reference names no run (it was a prefix of every id), and a
        // label that starts with `last` is a label.
        for empty in ["", "  "] {
            let e = store.resolve(empty).unwrap_err();
            assert_eq!(
                crate::errors::classify(&e, "s3").code,
                ErrorCode::UsageUnknownRun
            );
            assert!(store.resolve_prove(empty).is_err());
        }
        let only = tempfile::tempdir().unwrap();
        let one = RunStore::new(only.path().join("runs"));
        one.save(&sample_run("20261120-143005-a1b2", Some("last-good")))
            .unwrap();
        assert!(one.resolve("").is_err());
        assert_eq!(
            name(one.resolve("last-good").unwrap()),
            "20261120-143005-a1b2"
        );
        let list = store.list().unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].id, "20261121-090000-e5f6");
        // Sidecars are rebuilt when missing.
        std::fs::remove_file(d.path().join("runs/20261120-150000-c3d4.json")).unwrap();
        assert_eq!(store.list().unwrap().len(), 3);
        // A prove trial is a child: `last` skips it, and deleting the prove removes it.
        let mut trial = sample_run("20261122-100000-a0a0", None);
        trial.report.run.parent_id = Some("20261122-095959-b1b1".into());
        store.save(&trial).unwrap();
        assert_eq!(
            store.resolve("last").unwrap(),
            store.run_path("20261121-090000-e5f6")
        );
        assert_eq!(
            store.children("20261122-095959-b1b1").unwrap(),
            vec!["20261122-100000-a0a0".to_owned()]
        );
        store
            .save_prove(
                "20261122-095959-b1b1",
                &serde_json::json!({"prove_id": "20261122-095959-b1b1"}),
            )
            .unwrap();
        assert_eq!(store.proves().unwrap().len(), 1);
        // Parsed once per version of the file: a rewritten prove reads as rewritten.
        store
            .replace_prove(
                "20261122-095959-b1b1",
                &serde_json::json!({"prove_id": "20261122-095959-b1b1", "verdict": "holds"}),
            )
            .unwrap();
        assert_eq!(store.proves().unwrap()[0]["verdict"], "holds");
        assert!(store.delete_prove("20261122-095959-b1b1").unwrap());
        assert!(store.children("20261122-095959-b1b1").unwrap().is_empty());
        assert!(!store.delete_prove("20261122-095959-b1b1").unwrap());
        store.delete("20261120-150000-c3d4").unwrap();
        assert_eq!(store.ids().unwrap().len(), 2);
        assert!(store.delete("20261120-150000-c3d4").is_err());
    }
}
