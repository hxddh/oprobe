#!/usr/bin/env bash
# Waits for the CI workflow's run on commit $1 and succeeds only if every job of it passed or
# was skipped. CI's own release builds are not waited for: the release builds every target
# itself. A release published while CI failed on its commit once (10.1.0, design v11 §2).
#
# The nightly on the same commit is not that run: it repeats every lab test five times, takes
# hours and reports to its own issue. 16.0.0 waited for one that began seconds after the merge.
#
#   GH_TOKEN=… GITHUB_REPOSITORY=owner/repo ci-gate.sh <sha> [timeout-minutes]
set -euo pipefail
sha="$1"
deadline=$((SECONDS + ${2:-120} * 60))
repo="${GITHUB_REPOSITORY:?}"
# CI jobs the release does not wait for (it builds these itself).
skip='(release build |app bundle )'

while :; do
  run=$(gh api "repos/$repo/actions/workflows/ci.yml/runs?head_sha=$sha&per_page=100" \
    -q '[.workflow_runs[] | select(.event != "schedule")][0] | select(. != null) | "\(.id) \(.status) \(.html_url)"')
  if [ -z "$run" ]; then
    if [ "$SECONDS" -ge "$deadline" ]; then
      echo "::error title=CI never ran::no CI run on $sha; run CI on it (workflow_dispatch) first"
      exit 1
    fi
    echo "no CI run on $sha yet"; sleep 60; continue
  fi
  read -r id status url <<<"$run"
  jobs=$(gh api --paginate "repos/$repo/actions/runs/$id/jobs?per_page=100" \
    -q '.jobs[] | "\(.status)\t\(.conclusion // "-")\t\(.name)"' | grep -viE $'\t'"$skip" || true)
  failed=$(awk -F'\t' '$1 == "completed" && $2 != "success" && $2 != "skipped"' <<<"$jobs")
  if [ -n "$failed" ]; then
    echo "::error title=CI failed on $sha::$url"
    printf '%s\n' "$failed"
    exit 1
  fi
  waiting=$(awk -F'\t' '$1 != "completed"' <<<"$jobs" | wc -l)
  if [ -n "$jobs" ] && [ "$waiting" -eq 0 ]; then
    echo "CI passed on $sha: $url"
    exit 0
  fi
  if [ "$SECONDS" -ge "$deadline" ]; then
    echo "::error title=CI did not finish::$waiting CI jobs still running on $sha: $url"
    exit 1
  fi
  echo "waiting for $waiting CI jobs ($status): $url"
  sleep 60
done
