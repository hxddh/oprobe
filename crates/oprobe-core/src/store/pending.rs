//! Pending-cleanup markers (design v7 review, P3).
//!
//! A run that may write writes `<data>/pending/<run id>` before its first write: the target it
//! writes to ([`TargetId`]) and its run prefix (`oprobe-run-<id>/`). The marker is removed once
//! the cleanup verified that nothing is left (or the user kept the data on purpose). A run that
//! was killed hard (SIGKILL, a crash, a power cut) leaves its marker, and the next run against
//! the same target deletes that prefix — only an `oprobe-run-*` prefix, never under
//! `--read-only` — and then the marker.
//!
//! A live run holds an exclusive lock on its marker, so a run in another process never sweeps
//! the prefix of a run that is still going.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::target_id::TargetId;
use crate::config::TargetSpec;
use crate::engine::cleanup::RUN_PREFIX;

/// What a marker records.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    /// The target's identity (`s3://bucket@host/root`).
    pub target: String,
    /// The prefix the run writes under, relative to the target's root.
    pub run_prefix: String,
    /// Writes a hard stop left open ([`note_open_uploads`]): multipart uploads among them stay
    /// billed, and no sweep can list or abort them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_uploads: Vec<String>,
}

impl Marker {
    /// The marker of a run of `target` under `run_prefix`; `None` for a target whose data does
    /// not outlive the process (`memory://`, `lab://`) or that has no identity.
    pub fn of(target: &TargetSpec, run_prefix: &str) -> Option<Self> {
        let id = TargetId::of(target).ok()?;
        if matches!(id.scheme.as_str(), "memory" | "lab") {
            return None;
        }
        Some(Self {
            target: id.to_string(),
            run_prefix: run_prefix.to_owned(),
            open_uploads: Vec::new(),
        })
    }

    /// The prefix may be deleted by a sweep: one `oprobe-run-*` segment and nothing else.
    pub fn sweepable(&self) -> bool {
        let p = &self.run_prefix;
        p.starts_with(RUN_PREFIX)
            && p.ends_with('/')
            && p.len() > RUN_PREFIX.len() + 1
            && !p[..p.len() - 1].contains(['/', '\\'])
            && !p.contains("..")
    }
}

/// The marker directory under a data directory.
pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("pending")
}

/// The markers of this process's live runs, for [`note_open_uploads`]: each with the open
/// writes last recorded for it.
static LIVE: std::sync::Mutex<Vec<(PathBuf, Marker, Vec<String>)>> =
    std::sync::Mutex::new(Vec::new());

/// Where the open writes of the run whose marker is `marker` are recorded: a file of its own,
/// replaced whole (written aside, then renamed), so the marker is never rewritten. A marker
/// rewritten in place was empty for an instant, and a kill then left one no run could read
/// (9.8 E5). On Windows the marker's lock also refuses every other handle (9.7).
fn uploads_path(marker: &Path) -> PathBuf {
    marker.with_extension("uploads")
}

/// Replace `path`'s contents with `text`: written aside, synced, then renamed over it.
fn replace(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("uploads.tmp");
    {
        let mut f = super::private_file(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// Record `paths`, the writes still open, for this process's live runs: the next run against
/// the target names them once if this one ends hard (9.7 E1). Called from the first stop
/// signal on, each time the set changes (9.8 E1: only a second signal recorded them, and a
/// supervisor's SIGKILL after SIGTERM left none). An empty set clears the record.
///
/// A run's own writes are those under its prefix, and a persisted dataset's
/// (`oprobe-dataset/…`) are every live run's: the dataset is uploaded by a run, and this
/// process cannot tell which (9.8 E6: they were never recorded).
pub fn note_open_uploads(paths: &[String]) {
    note_in(&mut LIVE.lock().unwrap_or_else(|e| e.into_inner()), paths);
}

fn note_in(live: &mut [(PathBuf, Marker, Vec<String>)], paths: &[String]) {
    for (path, marker, noted) in live.iter_mut() {
        let own: Vec<String> = paths
            .iter()
            .filter(|p| {
                p.starts_with(&marker.run_prefix)
                    || p.starts_with(crate::engine::dataset::DATASET_ROOT)
            })
            .cloned()
            .collect();
        if own == *noted {
            continue;
        }
        let side = uploads_path(path);
        let done = if own.is_empty() {
            std::fs::remove_file(&side).or_else(|e| match e.kind() {
                std::io::ErrorKind::NotFound => Ok(()),
                _ => Err(e),
            })
        } else {
            serde_json::to_string(&own)
                .map_err(std::io::Error::other)
                .and_then(|json| replace(&side, &json))
        };
        if done.is_ok() {
            *noted = own;
        }
    }
}

/// The marker of a live run, locked until [`Pending::finish`] (or the process ends).
#[derive(Debug)]
pub struct Pending {
    path: PathBuf,
    /// Held for its lock, until the run ends.
    _file: File,
}

impl Pending {
    /// Write and lock the marker `<dir>/<run id>`.
    pub fn create(dir: &Path, run_id: &str, marker: &Marker) -> Result<Self> {
        super::create_private_dir_all(dir)
            .with_context(|| format!("cannot create `{}`", dir.display()))?;
        let path = dir.join(run_id);
        let mut file = super::private_file(&path)
            .with_context(|| format!("cannot write `{}`", path.display()))?;
        file.lock()
            .with_context(|| format!("cannot lock `{}`", path.display()))?;
        file.write_all(serde_json::to_string(marker)?.as_bytes())?;
        file.sync_all()?;
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).push((
            path.clone(),
            marker.clone(),
            Vec::new(),
        ));
        Ok(Self { path, _file: file })
    }

    /// Record `paths`, writes this run could not abort, beside its marker (with any open writes
    /// already recorded): the next run against the target names them once unless this one is
    /// saved saying so (9.9 E2).
    pub fn note_unaborted(&self, paths: &[String]) {
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = live.iter_mut().find(|(p, _, _)| *p == self.path) else {
            return;
        };
        let mut all = entry.2.clone();
        all.extend(paths.iter().cloned());
        all.sort();
        all.dedup();
        let written = serde_json::to_string(&all)
            .map_err(std::io::Error::other)
            .and_then(|json| replace(&uploads_path(&self.path), &json));
        if written.is_ok() {
            entry.2 = all;
        }
    }

    /// The run's data is gone (or kept on purpose): remove the marker.
    pub fn finish(self) {
        let path = self.path.clone();
        // Closed first: Windows does not remove a file still open.
        drop(self);
        let _ = std::fs::remove_file(uploads_path(&path));
        let _ = std::fs::remove_file(path);
    }
}

impl Drop for Pending {
    /// The lock is released with the run's handle.
    fn drop(&mut self) {
        LIVE.lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(p, _, _)| *p != self.path);
    }
}

/// A marker left by a run that is no longer going (its lock is free), held locked while its
/// prefix is swept.
#[derive(Debug)]
pub struct Stale {
    pub marker: Marker,
    pending: Pending,
}

impl Stale {
    /// The prefix is gone: remove the marker.
    pub fn finish(self) {
        self.pending.finish();
    }
}

/// The markers in `dir` of runs against `target` that are no longer going, oldest run first
/// (`own`: the marker of the calling run, never returned), with the open writes recorded for
/// each. A marker that does not parse, and that no run holds, is removed: it is only written
/// once, before its run's first write, so its run died before writing anything (9.8 E5: it was
/// skipped, and stayed for good).
pub fn stale(dir: &Path, target: &str, own: &str) -> Vec<Stale> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n != own && crate::model::RunId::parse(n).is_some())
        .collect();
    names.sort();
    let mut out = Vec::new();
    for name in names {
        let path = dir.join(&name);
        let Ok(mut file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
        else {
            continue;
        };
        // Locked: the run is still going (in this process or another).
        if file.try_lock().is_err() {
            continue;
        }
        let mut text = String::new();
        if file.read_to_string(&mut text).is_err() {
            continue;
        }
        let Ok(mut marker) = serde_json::from_str::<Marker>(&text) else {
            drop(file);
            let _ = std::fs::remove_file(uploads_path(&path));
            let _ = std::fs::remove_file(&path);
            continue;
        };
        if marker.target != target {
            continue;
        }
        // A 9.7 marker holds them itself.
        if let Some(noted) = std::fs::read_to_string(uploads_path(&path))
            .ok()
            .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
        {
            for p in noted {
                if !marker.open_uploads.contains(&p) {
                    marker.open_uploads.push(p);
                }
            }
        }
        out.push(Stale {
            marker,
            pending: Pending { path, _file: file },
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 9.9 E2: the writes a run could not abort are recorded beside its marker, kept when the
    /// run ends without being saved, and named by the next run.
    #[test]
    fn the_writes_a_run_could_not_abort_outlive_it() {
        let dir = tempfile::tempdir().unwrap();
        let m = marker("oprobe-run-e2a/");
        let p = Pending::create(dir.path(), "20200101-000000-0e2a", &m).unwrap();
        p.note_unaborted(&["oprobe-dataset/fp/obj-1".into()]);
        drop(p);
        let s = stale(dir.path(), &m.target, "x");
        assert_eq!(s[0].marker.open_uploads, ["oprobe-dataset/fp/obj-1"]);
    }

    /// 9.7 E1, 9.8 E5/E6: the open writes are recorded beside the run's marker, which is never
    /// rewritten; a dataset's are every live run's; a later sweep reads them; an empty set
    /// clears them.
    #[test]
    fn the_open_writes_are_recorded_beside_the_marker() {
        let dir = tempfile::tempdir().unwrap();
        let m = marker("oprobe-run-e1a/");
        let p = Pending::create(dir.path(), "20200101-000000-0e1a", &m).unwrap();
        let before = std::fs::metadata(&p.path).unwrap().len();
        // The live runs of this process, without the other tests' (they run in parallel).
        let mut live = vec![(p.path.clone(), m.clone(), Vec::new())];
        let open: Vec<String> = vec![
            "oprobe-run-e1a/w.bin".into(),
            "oprobe-run-other/x.bin".into(),
            "oprobe-dataset/fp/obj-0".into(),
        ];
        note_in(&mut live, &open);
        assert_eq!(std::fs::metadata(&p.path).unwrap().len(), before);
        drop(p);
        let s = stale(dir.path(), &m.target, "x");
        assert_eq!(
            s[0].marker.open_uploads,
            ["oprobe-run-e1a/w.bin", "oprobe-dataset/fp/obj-0"]
        );
        s.into_iter().next().unwrap().finish();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

        let p = Pending::create(dir.path(), "20200101-000000-0e1b", &m).unwrap();
        let mut live = vec![(p.path.clone(), m.clone(), Vec::new())];
        note_in(&mut live, &open);
        note_in(&mut live, &[]);
        drop(p);
        assert!(
            stale(dir.path(), &m.target, "x")[0]
                .marker
                .open_uploads
                .is_empty()
        );
        // Through the process's own record too, with a path no other test's run owns.
        let p = Pending::create(
            dir.path(),
            "20200101-000000-0e1c",
            &marker("oprobe-run-e1c/"),
        )
        .unwrap();
        note_open_uploads(&["oprobe-run-e1c/w.bin".into()]);
        drop(p);
        let s = stale(dir.path(), &m.target, "20200101-000000-0e1b");
        assert_eq!(s[0].marker.open_uploads, ["oprobe-run-e1c/w.bin"]);
    }

    /// 9.8 E5: a marker its run never finished writing is removed, not skipped for good.
    #[test]
    fn a_marker_that_does_not_parse_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("20200101-000000-0e5a"), "").unwrap();
        assert!(stale(dir.path(), "fs:///tmp/x", "x").is_empty());
        assert!(!dir.path().join("20200101-000000-0e5a").exists());
    }

    fn marker(prefix: &str) -> Marker {
        Marker {
            target: "fs:///tmp/x".into(),
            run_prefix: prefix.into(),
            open_uploads: Vec::new(),
        }
    }

    #[test]
    fn a_live_marker_is_never_stale_and_a_finished_one_is_gone() {
        let d = tempfile::tempdir().unwrap();
        let m = marker("oprobe-run-20261120-143005-a1b2/");
        let live = Pending::create(d.path(), "20261120-143005-a1b2", &m).unwrap();
        assert!(
            stale(d.path(), &m.target, "x").is_empty(),
            "locked: still going"
        );
        // The process that held it ended (its lock is released with the file).
        drop(live);
        let s = stale(d.path(), &m.target, "x");
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].marker, m);
        // Another target's markers are not this one's; nor is the caller's own.
        assert!(stale(d.path(), "fs:///tmp/y", "x").is_empty());
        drop(s);
        assert!(stale(d.path(), &m.target, "20261120-143005-a1b2").is_empty());
        stale(d.path(), &m.target, "x").pop().unwrap().finish();
        assert!(!d.path().join("20261120-143005-a1b2").exists());
    }

    #[test]
    fn only_run_prefixes_are_swept() {
        assert!(marker("oprobe-run-20261120-143005-a1b2/").sweepable());
        for p in [
            "",
            "oprobe-run-/",
            "data/",
            "oprobe-run-x",
            "oprobe-run-x/../../",
            "oprobe-run-x/y/",
            "oprobe-dataset/",
        ] {
            assert!(!marker(p).sweepable(), "{p}");
        }
    }

    #[test]
    fn in_process_targets_need_no_marker() {
        let t = TargetSpec::from_url("memory://").unwrap();
        assert!(Marker::of(&t, "oprobe-run-x/").is_none());
        let t = TargetSpec::from_url("fs:///tmp/oprobe-pending-test").unwrap();
        let m = Marker::of(&t, "oprobe-run-x/").unwrap();
        assert!(m.target.starts_with("fs://"), "{m:?}");
    }
}
