//! Remote test-data cleanup: per-run teardown with verification. What an interrupted run
//! left is deleted by the next run against the target, from its pending-cleanup marker.

use std::time::Instant;

use anyhow::Result;
use futures::TryStreamExt;
use opendal::{EntryMode, Operator};
use serde::{Deserialize, Serialize};

pub(crate) const RUN_PREFIX: &str = "oprobe-run-";

/// Delete `prefix` of `profile`'s target through a fresh cleanup operator (outside any run's
/// gate): what a command that outlives its sessions left there (one prove's shared dataset).
pub(crate) async fn delete_prefix_of(
    profile: &crate::config::Profile,
    prefix: &str,
) -> Result<CleanupSummary> {
    let mut target = profile.operator.target()?;
    super::operator::prepare_target(&mut target).await?;
    let base = super::operator::base_operator(&target)?;
    let cleaner = super::operator::admin_operator(&base, &target)?;
    Ok(delete_prefix(&cleaner, prefix).await)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CleanupSummary {
    pub enabled: bool,
    pub prefix: String,
    #[serde(rename = "deleted_count")]
    pub deleted: u64,
    #[serde(rename = "remaining_count")]
    pub remaining: u64,
    pub duration_ms: f64,
    /// Re-listed after deletion and found nothing left.
    pub verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_dataset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `oprobe-run-<run id>/` for a fresh run id.
pub(crate) fn new_run_prefix() -> String {
    crate::model::RunId::new().run_prefix()
}

async fn list_files(op: &Operator, prefix: &str) -> Result<Vec<String>> {
    let mut lister = op.lister_with(prefix).recursive(true).await?;
    let mut out = Vec::new();
    while let Some(e) = lister.try_next().await? {
        if e.metadata().mode() == EntryMode::FILE {
            out.push(e.path().to_owned());
        }
    }
    Ok(out)
}

/// Delete every object under `prefix` and verify nothing remains.
/// Whether `prefix` is one oprobe owns: a run's (`oprobe-run-<id>/`, or a path under one),
/// never the root, a parent, or another name.
fn owned(prefix: &str) -> bool {
    prefix
        .strip_prefix(RUN_PREFIX)
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(id, under)| {
            !id.is_empty()
                && !id.contains(['\\', '.'])
                && under.split('/').all(|seg| seg != ".." && seg != ".")
        })
}

/// Delete everything under `prefix` and verify it is gone. Only a run's prefix: the prefix
/// of a stopped run comes back from a marker file, and an empty or foreign one would delete
/// what oprobe never wrote (11.0; 10.1 accepted any prefix, the empty one included).
pub(crate) async fn delete_prefix(op: &Operator, prefix: &str) -> CleanupSummary {
    let t0 = Instant::now();
    let mut s = CleanupSummary {
        enabled: true,
        prefix: prefix.to_owned(),
        ..Default::default()
    };
    if !owned(prefix) {
        s.error = Some(format!(
            "refusing to delete `{prefix}`: oprobe deletes only its own run prefixes ({RUN_PREFIX}<run id>/)"
        ));
        return s;
    }
    let res: Result<()> = async {
        for _ in 0..3 {
            let files = list_files(op, prefix).await?;
            if files.is_empty() {
                break;
            }
            let n = files.len() as u64;
            if op.delete_iter(files.clone()).await.is_err() {
                // Batch delete is optional on many S3-compatible stores, proxies and emulators:
                // fall back to one DELETE per object rather than leave test data behind.
                use futures::{StreamExt, TryStreamExt};
                futures::stream::iter(files)
                    .map(|f| async move { op.delete(&f).await })
                    .buffer_unordered(16)
                    .try_collect::<Vec<_>>()
                    .await?;
            }
            s.deleted += n;
        }
        let _ = op.delete_with(prefix).recursive(true).await;
        let left = list_files(op, prefix).await?;
        s.remaining = left.len() as u64;
        s.verified = left.is_empty();
        Ok(())
    }
    .await;
    if let Err(e) = res {
        s.error = Some(crate::util::strip_url_credentials(&format!("{e:#}")));
    }
    s.duration_ms = t0.elapsed().as_secs_f64() * 1000.0;
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 11.0: only a run's own prefix is deleted; the root, a parent or another name never.
    #[test]
    fn only_a_run_prefix_is_deleted() {
        for ok in [
            "oprobe-run-20261212-120128-04f1/",
            "oprobe-run-20261212-120128-04f1/dataset/",
        ] {
            assert!(owned(ok), "{ok}");
        }
        for bad in [
            "",
            "/",
            "oprobe-run-",
            "oprobe-run-/",
            "oprobe-run-x",
            "oprobe-run-../",
            "oprobe-run-a/../",
            "oprobe-dataset/",
            "data/",
            "oprobe-run",
        ] {
            assert!(!owned(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn a_foreign_prefix_is_refused_and_kept() {
        let op = Operator::new(opendal::services::Memory::default()).unwrap();
        op.write("data/keep", "x").await.unwrap();
        let s = delete_prefix(&op, "").await;
        assert!(s.error.unwrap().starts_with("refusing"));
        assert!(!s.verified);
        assert!(op.exists("data/keep").await.unwrap());
    }
}
