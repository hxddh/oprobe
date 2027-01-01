//! The `.oprobe` file a traced operator writes ([`crate::Handle::save`],
//! [`crate::Snapshot::save`]): format `oprobe.trace/11`, which `oprobe show FILE` and the
//! workbench open like any other profile.
//!
//! It is one JSON document, so it can be read without oprobe:
//!
//! ```text
//! {
//!   "format": "oprobe.trace/11",
//!   "oprobe_trace_version": "1.0.0",
//!   "created_at": "2026-11-25T10:00:00Z",
//!   "service": { "scheme": "s3", "name": "my-bucket", "root": "/data/",
//!                "http_version": "auto", "keep_alive": true },              // optional
//!   "snapshot": { … the aggregates: per API and stage, connections, bytes, timeline … },
//!   "rows": { "ops": [ … ], "reqs": [ … ], "info": { … }, "sampling": { … } },   // optional
//!   "workload": { … every operation, to replay … }                              // optional
//! }
//! ```
//!
//! The format is stable across 11.x: fields are only ever added. Since `oprobe.trace/10` it
//! holds the application's operations (`rows.ops`), each request linked to the operation that
//! issued it.
//!
//! A layer that kept the operator's own HTTP transport (`Config::keep_http_transport`) writes
//! `"http_transport": "installed"` in `service` instead of `http_version` and `keep_alive`: the
//! client is the application's, and its connections were not observed (9.3).

use std::io::{self, BufWriter, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Snapshot;
use crate::log::TraceRows;
use crate::rows::{OpRow, ReqRow, TraceInfo};
use crate::sample::SamplingStats;

/// The `format` of a file written by `oprobe-trace`.
pub const TRACE_FORMAT: &str = "oprobe.trace/11";

/// The formats [`TraceFile`] reads.
pub const TRACE_FORMATS_READ: &[&str] = &[TRACE_FORMAT, "oprobe.trace/10"];

/// [`ServiceRecord::http_transport`] of a layer that kept the transport installed on the
/// operator and observed it from outside (`Config::keep_http_transport`).
pub const HTTP_TRANSPORT_INSTALLED: &str = "installed";

/// The OpenDAL service the traced operator talks to, as the layer saw it (the first operator
/// the layer was applied to). No credentials or secret options: the scheme, the service's name
/// (the bucket or container), the root and the client's transport posture.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(not(feature = "__internal"), non_exhaustive)]
pub struct ServiceRecord {
    /// The OpenDAL scheme (`s3`, `gcs`, `memory`, ...).
    pub scheme: String,
    /// The service's name: the bucket or container (empty when the service has none).
    #[serde(default)]
    pub name: String,
    /// The operator's root (`/` by default).
    #[serde(default)]
    pub root: String,
    /// Configured HTTP version of the instrumented client (`auto` / `h1` / `h2`). Absent when
    /// that client was not in use ([`Self::http_transport`]), and in files that do not say:
    /// the client's default (`auto`) then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_version: Option<crate::HttpVersion>,
    /// Whether connection pooling (`keep_alive`) was enabled on the instrumented client.
    /// Absent like `http_version`: the client's default (on) then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_alive: Option<bool>,
    /// Configured in-flight HTTP request limit of the layer, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_inflight_count: Option<usize>,
    /// Whose HTTP client carried the requests: absent for oprobe's instrumented client;
    /// [`HTTP_TRANSPORT_INSTALLED`] for the transport installed on the operator, observed from
    /// outside. Its connections were not observed then (reuse and dials are unknown, not
    /// zero: `Snapshot::connections.observed`), and a request's time to first byte includes its
    /// dial and the sending of its body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_transport: Option<String>,
    /// Where the requests were addressed (`https://host`, the port when not the scheme's), as
    /// the first request's URL named it: what reproduces the trace against the same service.
    /// Absent for in-process services and in files before 9.10 (an S3-compatible service then
    /// reproduced against AWS, F3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// How the application says its operator is built ([`crate::Config::declare`]):
    /// `(path, value)`, the value empty for a path that is not recorded. Empty when it did not
    /// say.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub declared: Vec<(String, String)>,
    /// The OpenDAL minor the application is built with (`0.59`): which layers it has to offer
    /// a remedy with. Absent in files before 1.7.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opendal: Option<String>,
}

impl ServiceRecord {
    /// Whether the requests went through the transport installed on the operator
    /// (`Config::keep_http_transport`) instead of the instrumented client.
    pub fn keeps_http_transport(&self) -> bool {
        self.http_transport.as_deref() == Some(HTTP_TRANSPORT_INSTALLED)
    }
}

#[derive(Serialize)]
struct FileRef<'a> {
    format: &'static str,
    oprobe_trace_version: &'static str,
    created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    service: Option<&'a ServiceRecord>,
    snapshot: &'a Snapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    rows: Option<RowsRef<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workload: Option<&'a crate::workload::WorkloadLog>,
}

#[derive(Serialize)]
struct RowsRef<'a> {
    ops: &'a [OpRow],
    reqs: &'a [ReqRow],
    info: &'a TraceInfo,
    sampling: &'a SamplingStats,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    units: &'a [crate::unit::UnitRow],
}

/// The serialized size of `value`, without keeping it.
pub(crate) fn json_len<T: Serialize + ?Sized>(value: &T) -> u64 {
    struct Count(u64);
    impl Write for Count {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0 += b.len() as u64;
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut c = Count(0);
    let _ = serde_json::to_writer(&mut c, value);
    c.0
}

/// Write `snapshot` (and, when given, the sampled rows) to `path`, atomically: the file is
/// written next to `path` and renamed into place.
pub(crate) fn write(
    path: &Path,
    service: Option<&ServiceRecord>,
    snapshot: &Snapshot,
    rows: Option<&TraceRows>,
) -> io::Result<()> {
    Pending::create(path)?.finish(service, snapshot, rows)
}

/// A file being written next to its destination, under a temporary name of its own: two
/// saves to one path never write the same temporary file (9.3.3 used `<path>.tmp` for every
/// save, and concurrent saves interleaved into files that did not parse). Created before
/// anything is taken from the recorder, so a destination that cannot be written fails
/// first, with nothing lost. Dropped unfinished, it removes its temporary file.
pub(crate) struct Pending {
    path: std::path::PathBuf,
    tmp: std::path::PathBuf,
    file: Option<std::fs::File>,
}

impl Pending {
    pub(crate) fn create(path: &Path) -> io::Result<Self> {
        // The rename at the end would fail on a directory, after the rows were taken (9.3.4).
        if path.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                format!("{} is a directory", path.display()),
            ));
        }
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let (tmp, file) = loop {
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut tmp = path.as_os_str().to_owned();
            tmp.push(format!(".{}-{n}.tmp", std::process::id()));
            let tmp = std::path::PathBuf::from(tmp);
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
            {
                Ok(file) => break (tmp, file),
                // Left by a process of the same id that was killed while it saved (in a
                // container the id is 1 every time): 1.6.0 failed every save after it.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        };
        Ok(Self {
            path: path.to_path_buf(),
            tmp,
            file: Some(file),
        })
    }

    /// Allocate `bytes` for the file now, before anything is taken from the recorder: a disk
    /// without room for the save fails here, with the rows and the window still in memory
    /// (9.3.4 found out while writing, after `save_and_reset` had reset the window). The file
    /// is cut to its real length when it is finished. Where the file system cannot allocate
    /// ahead, nothing is reserved.
    pub(crate) fn reserve(&mut self, bytes: u64) -> io::Result<()> {
        let file = self.file.as_ref().expect("not finished");
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let len = libc::off_t::try_from(bytes).unwrap_or(libc::off_t::MAX);
            // SAFETY: a valid open file descriptor, a non-negative range.
            match unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, len) } {
                0 => Ok(()),
                libc::EINVAL | libc::EOPNOTSUPP => Ok(()),
                e => Err(io::Error::from_raw_os_error(e)),
            }
        }
        #[cfg(windows)]
        {
            file.set_len(bytes)
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = (file, bytes);
            Ok(())
        }
    }

    pub(crate) fn finish(
        mut self,
        service: Option<&ServiceRecord>,
        snapshot: &Snapshot,
        rows: Option<&TraceRows>,
    ) -> io::Result<()> {
        let doc = FileRef {
            format: TRACE_FORMAT,
            oprobe_trace_version: env!("CARGO_PKG_VERSION"),
            created_at: crate::util::now_rfc3339(),
            service,
            snapshot,
            rows: rows.map(|r| RowsRef {
                ops: &r.ops,
                reqs: &r.reqs,
                info: &r.info,
                sampling: &r.sampling,
                units: &r.units,
            }),
            workload: rows.and_then(|r| r.workload.as_ref()),
        };
        let file = self.file.take().expect("finished once");
        let mut w = BufWriter::new(file);
        serde_json::to_writer(&mut w, &doc).map_err(io::Error::other)?;
        w.write_all(b"\n")?;
        let mut file = w.into_inner().map_err(|e| e.into_error())?;
        // What [`Pending::reserve`] allocated beyond the document goes.
        let len = io::Seek::stream_position(&mut file)?;
        file.set_len(len)?;
        file.sync_all()?;
        std::fs::rename(&self.tmp, &self.path)?;
        self.tmp = std::path::PathBuf::new();
        // The rename is durable once the directory is: a crash right after a save that
        // returned must not lose the file (v11.1 review). The file is in place by now, whole,
        // and the window it holds may be reset: a directory that cannot be opened (writable but
        // not readable) or synced does not fail the save.
        let _ = sync_parent(&self.path);
        Ok(())
    }
}

/// Flush the directory holding `path` to disk (its entries: a rename into it). Unix only;
/// a file system that cannot sync a directory is not an error.
fn sync_parent(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let dir = match path.parent() {
            Some(d) if !d.as_os_str().is_empty() => d,
            _ => Path::new("."),
        };
        match std::fs::File::open(dir).and_then(|d| d.sync_all()) {
            Err(e) if matches!(e.kind(), io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported) => {
                Ok(())
            }
            r => r,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.tmp.as_os_str().is_empty() {
            self.file = None;
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

/// A file written by `oprobe-trace`, read back.
#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(not(feature = "__internal"), allow(dead_code))]
pub struct TraceFile {
    /// One of [`TRACE_FORMATS_READ`].
    pub format: String,
    pub oprobe_trace_version: String,
    pub created_at: String,
    /// The service the traced operator talks to (absent in a bare [`Snapshot::save`]).
    #[serde(default)]
    pub service: Option<ServiceRecord>,
    pub snapshot: Snapshot,
    #[serde(default)]
    rows: Option<OwnedRows>,
    /// The recorded workload ([`crate::Config::record_workload`]).
    #[serde(default)]
    pub workload: Option<crate::workload::WorkloadLog>,
}

#[derive(Clone, Debug, Deserialize)]
struct OwnedRows {
    ops: Vec<OpRow>,
    reqs: Vec<ReqRow>,
    info: TraceInfo,
    sampling: SamplingStats,
    #[serde(default)]
    units: Vec<crate::unit::UnitRow>,
}

#[cfg_attr(not(feature = "__internal"), allow(dead_code))]
impl TraceFile {
    /// Whether `bytes` (the start of a file) look like a trace file: a JSON object rather than
    /// the zstd stream of an `oprobe.run` file.
    pub fn sniff(bytes: &[u8]) -> bool {
        bytes
            .iter()
            .find(|b| !b.is_ascii_whitespace())
            .is_some_and(|b| *b == b'{')
    }

    /// Read a trace file. Fails on another format (an `oprobe.run` file, or a later major).
    /// A 6.x file reads as it was written: requests, no operation rows.
    pub fn read(path: &Path) -> io::Result<TraceFile> {
        let f = std::fs::File::open(path)?;
        let file: TraceFile = serde_json::from_reader(io::BufReader::new(f))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        file.check_format(&path.display().to_string())
    }

    /// Parse a trace file already in memory (`what` names it in errors).
    pub fn from_slice(bytes: &[u8], what: &str) -> io::Result<TraceFile> {
        let file: TraceFile = serde_json::from_slice(bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        file.check_format(what)
    }

    fn check_format(self, what: &str) -> io::Result<TraceFile> {
        if !Self::reads(&self.format) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("`{what}` is format `{}`, not `{TRACE_FORMAT}`", self.format),
            ));
        }
        let h = &self.snapshot.latency_histogram;
        if h.lower_ms.len() != h.counts.len() || h.upper_ms.len() != h.counts.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "`{what}` is not a valid trace: its latency_histogram has {} counts, {} lower \
                     and {} upper bounds",
                    h.counts.len(),
                    h.lower_ms.len(),
                    h.upper_ms.len()
                ),
            ));
        }
        Ok(self)
    }

    /// Whether this version reads trace files of `format` ([`TRACE_FORMATS_READ`]).
    pub fn reads(format: &str) -> bool {
        TRACE_FORMATS_READ.contains(&format)
    }

    /// The sampled rows the file holds (empty when it was written from a bare snapshot).
    pub fn rows(&self) -> TraceRows {
        match &self.rows {
            Some(r) => TraceRows {
                ops: r.ops.clone(),
                reqs: r.reqs.clone(),
                info: r.info.clone(),
                sampling: r.sampling,
                workload: None,
                units: r.units.clone(),
            },
            None => TraceRows::default(),
        }
    }

    /// Move the sampled rows out of the file (empty when it holds none, or they were taken).
    pub fn take_rows(&mut self) -> TraceRows {
        match self.rows.take() {
            Some(r) => TraceRows {
                ops: r.ops,
                reqs: r.reqs,
                info: r.info,
                sampling: r.sampling,
                workload: None,
                units: r.units,
            },
            None => TraceRows::default(),
        }
    }

    /// Whether the file holds rows (written by [`crate::Handle::save`]).
    pub fn has_rows(&self) -> bool {
        self.rows.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process killed while it saved leaves its temporary file; in a container the next one
    /// has the same process id, and 1.6.0 failed every save after it.
    #[test]
    fn a_file_left_by_a_killed_save_does_not_stop_the_next() {
        let dir = std::env::temp_dir().join(format!("oprobe-left-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("prod.oprobe");
        // More than the other saves of this test process can use up.
        for n in 0..500 {
            let left = format!("prod.oprobe.{}-{n}.tmp", std::process::id());
            std::fs::write(dir.join(left), "").unwrap();
        }
        let p = Pending::create(&path).unwrap();
        assert!(p.tmp.exists());
        drop(p);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn doc(format: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "format": format,
            "oprobe_trace_version": "6.3.0",
            "created_at": "2026-11-22T10:00:00Z",
            "snapshot": Snapshot::default(),
            "rows": { "ops": [], "reqs": [], "info": TraceInfo::default(),
                      "sampling": SamplingStats::default() },
        }))
        .unwrap()
    }

    /// The `service` of an operator that kept its own transport says `http_transport` and
    /// leaves out the instrumented client's `http_version` and `keep_alive`.
    #[test]
    fn the_service_of_a_kept_transport_round_trips() {
        let read = |json: &str| serde_json::from_str::<ServiceRecord>(json).unwrap();
        let kept = ServiceRecord {
            scheme: "s3".into(),
            name: "b".into(),
            root: "/".into(),
            max_inflight_count: Some(8),
            http_transport: Some(HTTP_TRANSPORT_INSTALLED.into()),
            ..Default::default()
        };
        let written = serde_json::to_string(&kept).unwrap();
        assert_eq!(
            written,
            r#"{"scheme":"s3","name":"b","root":"/","max_inflight_count":8,"http_transport":"installed"}"#
        );
        assert!(read(&written).keeps_http_transport());
        assert_eq!(read(&written), kept);
    }

    /// v11.1 review: the rename of a save is made durable by syncing its directory, also for
    /// a path with no directory part (the current one) and an absolute one.
    #[test]
    fn a_saves_directory_is_synced() {
        sync_parent(Path::new("x.oprobe")).unwrap();
        let dir = std::env::temp_dir();
        sync_parent(&dir.join("x.oprobe")).unwrap();
        assert!(sync_parent(&dir.join("missing-oprobe-dir/x.oprobe")).is_err() || cfg!(not(unix)));
    }

    /// v11.1 review: a crafted file whose latency histogram has more counts than bounds
    /// panicked `quantile_ms`; one whose counts overflow panicked the sum. It is refused as
    /// invalid data, and the quantile of such a histogram (built in memory) does not panic.
    #[test]
    fn a_latency_histogram_with_unequal_vectors_is_refused() {
        let mut v: serde_json::Value = serde_json::from_slice(&doc(TRACE_FORMAT)).unwrap();
        v["snapshot"]["latency_histogram"] = serde_json::json!({
            "bins_per_decade_count": 10,
            "lower_ms": [1.0],
            "upper_ms": [2.0],
            "counts": [0, 0, 5],
            "max_ms": 3.0,
        });
        let bytes = serde_json::to_vec(&v).unwrap();
        let e = TraceFile::from_slice(&bytes, "x").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("latency_histogram"), "{e}");

        let h = crate::snapshot::LatencyHistogram {
            lower_ms: vec![1.0],
            upper_ms: vec![2.0],
            counts: vec![0, 0, 5],
            ..Default::default()
        };
        assert_eq!(h.quantile_ms(0.5), None);
        let h = crate::snapshot::LatencyHistogram {
            lower_ms: vec![1.0, 2.0],
            upper_ms: vec![2.0, 3.0],
            counts: vec![u64::MAX, u64::MAX],
            max_ms: 3.0,
            ..Default::default()
        };
        assert!(h.quantile_ms(1.0).is_some());
    }

    /// 11.0 writes `oprobe.trace/11` and reads its own major and the one before (design v11
    /// D7): `/10` opens, `/9` and older do not.
    #[test]
    fn this_major_reads_and_rejects_others() {
        assert_eq!(TRACE_FORMAT, "oprobe.trace/11");
        for ours in ["oprobe.trace/11", "oprobe.trace/10"] {
            let t = TraceFile::from_slice(&doc(ours), "x").unwrap();
            assert_eq!(t.format, ours);
            assert!(t.has_rows());
        }
        for other in ["oprobe.trace/9", "oprobe.trace/8", "oprobe.trace/7", "oprobe.trace/6", "oprobe.run/10"] {
            let e = TraceFile::from_slice(&doc(other), "x").unwrap_err();
            assert!(e.to_string().contains(other), "{e}");
        }
    }
}
