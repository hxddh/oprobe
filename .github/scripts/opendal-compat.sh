#!/usr/bin/env bash
# oprobe-trace's tests on an older OpenDAL (`0.58` or `0.59`): the workspace builds 0.60, and a
# test crate cannot depend on two OpenDALs under one name. So this copies the crate into a
# workspace of its own whose dev-dependencies are that OpenDAL's, and runs every test there.
# Usage: opendal-compat.sh 0.59 [cargo test arguments]
set -euo pipefail
minor=$1; shift
feature="opendal-${minor/./-}"
root=$(cd "$(dirname "$0")/../.." && pwd)
work="$root/target/opendal-$minor"
rm -rf "$work/crates"; mkdir -p "$work/crates"
cp -r "$root/crates/oprobe-trace" "$work/crates/"
cp "$root/Cargo.lock" "$work/Cargo.lock"
# The workspace: oprobe-trace alone.
sed -e '/^oprobe-core = /d' "$root/Cargo.toml" > "$work/Cargo.toml"
# Its dev-dependencies: the older OpenDAL, whose Tokio executor is in `opendal-core`. The
# library's own 0.60 has to go with them (one name, one version).
cd "$work/crates/oprobe-trace"
sed -i -E \
  -e '/^opendal-core = \{ workspace = true, optional = true \}/d' \
  -e '/^opendal-layer-retry = \{ workspace = true, optional = true \}/d' \
  -e 's/^opendal-0-60 = .*/opendal-0-60 = []/' \
  -e "s/^default = \[\"opendal-0-60\"\]/default = [\"$feature\"]/" \
  -e "s/^opendal-core = .*/opendal-core = { version = \"$minor\", default-features = false, features = [\"services-memory\", \"executors-tokio\"] }/" \
  -e "s/^opendal-layer-retry\.workspace = true/opendal-layer-retry = \"$minor\"/" \
  -e "s/^(opendal-(service-[a-z]+|http-transport-reqwest)) = \"0\.60\"/\1 = \"$minor\"/" \
  -e '/^opendal-executor-tokio = /d' \
  -e "s/^(opendal-core-0${minor#0.}) = .*/opendal-core = { version = \"$minor\", default-features = false, optional = true }/" \
  -e "s/^(opendal-layer-retry-0${minor#0.}) = .*/opendal-layer-retry = { version = \"$minor\", optional = true }/" \
  -e "s/^$feature = .*/$feature = [\"dep:opendal-core\", \"dep:opendal-layer-retry\"]/" \
  Cargo.toml
# The same crate under one name needs no renaming.
sed -i -E "/^#\[cfg\(feature = \"$feature\"\)\]\$/{N;/extern crate/d}" src/lib.rs
cd "$work"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$work/target}"
grep -q "opendal-core" crates/oprobe-trace/Cargo.toml
cargo test -p oprobe-trace --no-fail-fast --features otel "$@"
