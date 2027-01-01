#!/usr/bin/env bash
# Where CI's lab tests run, as `os=[…]` (a job output): Linux on every pull request, macOS too on
# one into main, Windows too on main and nightly. A push to main that merges a pull request whose
# head has this very tree, and whose macOS shards passed, leaves macOS out: they passed on these
# files. Anything that cannot be told (a direct push, main moved meanwhile, an API error) runs them.
#
#   GH_TOKEN=… GITHUB_REPOSITORY=owner/repo lab-os.sh <event> <base-branch> <sha>
set -euo pipefail
event=$1; base=$2; sha=$3
out() { echo "os=$1"; exit 0; }
if [ "$event" = pull_request ]; then
  [ "$base" = main ] && out '["ubuntu-latest","macos-latest"]'
  out '["ubuntu-latest"]'
fi
all='["ubuntu-latest","macos-latest","windows-latest"]'
[ "$event" = push ] || out "$all"

repo=${GITHUB_REPOSITORY:?}
head=$(gh api "repos/$repo/commits/$sha/pulls" \
  -q '[.[] | select(.merged_at != null and .base.ref == "main")][0].head.sha // empty') || out "$all"
[ -n "$head" ] || out "$all"
tree=$(git rev-parse "$sha^{tree}")
[ "$(gh api "repos/$repo/git/commits/$head" -q .tree.sha || true)" = "$tree" ] || out "$all"
run=$(gh api "repos/$repo/actions/workflows/ci.yml/runs?head_sha=$head&event=pull_request&per_page=1" \
  -q '.workflow_runs[0].id // empty') || out "$all"
[ -n "$run" ] || out "$all"
passed=$(gh api "repos/$repo/actions/runs/$run/jobs?per_page=100" \
  -q '[.jobs[] | select((.name | startswith("lab (macos-latest")) and .conclusion == "success")] | length') || out "$all"
if [ "$passed" = 3 ]; then
  echo "the macOS lab tests passed on this tree: $repo run $run" >&2
  out '["ubuntu-latest","windows-latest"]'
fi
out "$all"
