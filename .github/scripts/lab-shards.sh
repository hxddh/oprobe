#!/usr/bin/env bash
# The lab tests' three CI shards (.config/nextest.toml `lab-measurements`: each runs alone, so a
# shard takes the sum of its tests). nextest's `--partition hash:N/3` cannot weigh tests and
# split them 388 / 154 / 542 s on Linux (11.0); these are balanced by hand on the tests' median
# times in CI (11.0, Linux, seconds in the comments) at ≈ 360 s each.
#
# Shards 1 and 2 name their tests; shard 3 is every other lab test, so a new lab test lands in
# shard 3 and is never dropped. `check` lists the shards and fails unless every lab test is in
# exactly one and every named test exists (a renamed test would otherwise move to shard 3).
#
#   lab-shards.sh filter N   the nextest filterset of shard N (1, 2 or 3)
#   lab-shards.sh check      [nextest list arguments, e.g. --workspace --locked --all-targets]
set -euo pipefail

# ci.yml's LAB_TESTS (the `test` job runs everything else).
lab="${LAB_TESTS:-binary(convergence) | binary(capacity) | binary(ui) | binary(accuracy) | binary(replay)}"

shard1=(
  convergence::hung_gets_are_cut_by_an_io_timeout                  # 79
  convergence::retried_transient_failures_prove_a_shorter_backoff  # 58
  convergence::parts_uploaded_one_by_one_go_concurrent             # 57
  convergence::a_large_single_put_is_split_into_concurrent_parts   # 57
  convergence::serial_reads_on_a_lossy_link_are_split              # 43
  convergence::an_operation_timeout_shorter_than_the_service_is_raised  # 42
  convergence::a_clean_lab_gets_no_invented_limit                  # 4
  convergence::default_workload_shows_its_fault::demo              # ≈ 12
  accuracy::lab_causes                                             # ≈ 95
  convergence::default_workload_shows_its_fault::throttle          # ≈ 10
)

shard2=(
  convergence::the_default_throttle_lab_proves_its_next_command    # 40
  accuracy::lab_causes_on_a_busy_client                            # ≈ 100
  convergence::parquet_scans_over_the_inflight_limit_are_capped    # 34
  convergence::an_inflight_limit_is_capped_at_the_limit            # 32
  convergence::far_apart_small_ranges_are_coalesced                # 23
  convergence::stragglers_are_cut                                  # 22
  convergence::parquet_ranges_are_fetched_concurrently             # 22
  convergence::the_demo_proves_its_top_finding                     # 22
  convergence::the_default_rate_limit_lab_is_a_rate_limit          # 21
  convergence::the_proof_a_run_offers_is_its_labs_fault            # 21
  convergence::a_rate_limit_is_capped_under_the_rate               # 20
  convergence::a_timeout_shorter_than_the_service_is_named         # 18
  convergence::small_list_pages_are_raised                         # 15
  convergence::re_read_objects_are_cached                          # 14
  convergence::a_pool_without_keep_alive_is_cold                   # 13
  convergence::transient_failures_that_reach_the_application_name_the_retry  # 12
  convergence::a_hot_key_is_a_key_limit                            # 10
  convergence::default_workload_shows_its_fault::stragglers        # ≈ 10
  convergence::default_workload_shows_its_fault::lossy             # ≈ 10
)
# Shard 3: the other default workloads (≈ 115), `ui` (≈ 210), `capacity` (16), `replay` (≈ 65) and
# the short convergence tests (≈ 20).

# `binary::test` → `(binary(binary) & test(=test))`, joined by `|`.
named() {
  local out="" t
  for t in "$@"; do
    out+="${out:+ | }(binary(${t%%::*}) & test(=${t#*::}))"
  done
  printf '%s' "$out"
}

filter() {
  case "$1" in
    1) named "${shard1[@]}" ;;
    2) named "${shard2[@]}" ;;
    3) printf '(%s) - (%s) - (%s)' "$lab" "$(named "${shard1[@]}")" "$(named "${shard2[@]}")" ;;
    *) echo "no shard $1 (1, 2 or 3)" >&2; exit 2 ;;
  esac
}

# The tests a filterset selects, one `binary::test` a line (nextest's `binary-id test`, with the
# crate prefix `oprobe::` dropped).
list() {
  local f="$1"; shift
  # Plain text: CI sets CARGO_TERM_COLOR=always, and colored names match nothing.
  cargo nextest list "$@" --color never --message-format oneline -E "$f" \
    | sed -E 's/^[^:]+::([^ ]+) (.*)$/\1::\2/' | sort
}

case "${1:-}" in
  filter) filter "${2:?shard}" ;;
  check)
    shift
    all=$(list "$lab" "$@")
    picked=$(for n in 1 2 3; do list "$(filter "$n")" "$@"; done | sort)
    status=0
    if [ "$all" != "$picked" ]; then
      echo "::error::lab tests not in exactly one shard (- missing, + twice):"
      diff <(printf '%s\n' "$all") <(printf '%s\n' "$picked") | grep -E '^[<>]' | sed 's/^</-/; s/^>/+/' || true
      status=1
    fi
    for t in "${shard1[@]}" "${shard2[@]}"; do
      if ! grep -qxF "$t" <<<"$all"; then
        echo "::error::.github/scripts/lab-shards.sh names $t, which is no lab test"
        status=1
      fi
    done
    [ "$status" -eq 0 ] && echo "$(wc -l <<<"$all" | tr -d ' ') lab tests, each in one of 3 shards"
    exit "$status"
    ;;
  *) echo "usage: lab-shards.sh filter N | check [nextest list arguments]" >&2; exit 2 ;;
esac
