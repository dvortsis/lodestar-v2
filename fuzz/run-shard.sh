#!/usr/bin/env bash
# Runs one CI shard of fuzz targets (TEST-04): .github/workflows/ci.yml's fuzz
# job (60 s a target on pull requests and main) and fuzz-nightly.yml (600 s).
#
#   fuzz/run-shard.sh           run the targets in $TARGETS
#   fuzz/run-shard.sh --check   check fuzz/options.tsv against fuzz_targets/
#
# Environment:
#   TARGETS       JSON array of target names (fuzz_targets/*.rs file stems)
#   SHARD         the shard's number, for the artifact's name
#   FUZZ_SECONDS  -max_total_time per target (default 60)
#   GITHUB_OUTPUT, GITHUB_STEP_SUMMARY, RUNNER_TEMP  as Actions sets them
#
# Each target runs with its row of fuzz/options.tsv, from fuzz/corpus/<t>
# (restored from the nightly's cache when there is one) and fuzz/seeds/<t>.
# New finds go to the corpus folder; seeds are only read. A target with no
# row fails. A failure doesn't stop the others: the failed targets' crash
# folders are staged under $RUNNER_TEMP/fuzz-artifacts/<t> for the upload,
# and the outputs any_failed and failed tell the job's later steps.
set -euo pipefail

OPTIONS=fuzz/options.tsv

# The row for target $1 as libFuzzer flags, or nothing when there's no row.
options_for() {
  awk -v t="$1" '
    /^[[:space:]]*(#|$)/ { next }
    $1 == t {
      if (NF != 5) { exit 2 }
      for (i = 2; i <= 5; i++) if ($i !~ /^[1-9][0-9]*$/) { exit 2 }
      printf "-max_len=%s -timeout=%s -malloc_limit_mb=%s -rss_limit_mb=%s\n", $2, $3, $4, $5
      exit
    }' "$OPTIONS"
}

if [ "${1:-}" = "--check" ]; then
  bad=0
  mapfile -t targets < <(find fuzz/fuzz_targets -maxdepth 1 -name '*.rs' -printf '%f\n' | sed 's/\.rs$//' | sort)
  mapfile -t rows < <(awk '!/^[[:space:]]*(#|$)/ { print $1 }' "$OPTIONS")
  for t in "${targets[@]}"; do
    if ! opts=$(options_for "$t") || [ -z "$opts" ]; then
      echo "::error::fuzz/options.tsv has no valid row for fuzz target $t"; bad=1
    fi
  done
  dups=$(printf '%s\n' "${rows[@]}" | sort | uniq -d)
  if [ -n "$dups" ]; then echo "::error::fuzz/options.tsv names a target twice: $dups"; bad=1; fi
  for r in "${rows[@]}"; do
    if ! test -f "fuzz/fuzz_targets/$r.rs"; then
      echo "::error::fuzz/options.tsv names $r, which isn't a fuzz target"; bad=1
    fi
  done
  # A one-byte seed is only a target's selector byte, with nothing behind it
  # for the parser (the torrent_cache mismatch seeds once were).
  while IFS= read -r seed; do
    echo "::error::$seed is one byte: a selector with no input behind it"; bad=1
  done < <(find fuzz/seeds -type f -size 1c 2>/dev/null | sort)
  if [ "$bad" -eq 0 ]; then echo "fuzz/options.tsv has one row for each of ${#targets[@]} targets; no seed is only a selector byte"; fi
  exit "$bad"
fi

seconds=${FUZZ_SECONDS:-60}
if ! [[ "$seconds" =~ ^[1-9][0-9]*$ ]]; then
  echo "::error::FUZZ_SECONDS must be a positive number of seconds."; exit 1
fi
mapfile -t targets < <(jq -r '.[]' <<<"$TARGETS")
if [ "${#targets[@]}" -eq 0 ] || [ "${#targets[@]}" -ne "$(jq length <<<"$TARGETS")" ]; then
  echo "::error::The shard's target list is empty or unreadable."; exit 1
fi
{
  echo "### Fuzz targets"
  echo
  echo "| Target | Result | Seconds | Corpus files |"
  echo "| --- | --- | --- | --- |"
} >> "$GITHUB_STEP_SUMMARY"
# The fuzz crate's [[bin]] names: the only targets cargo fuzz may run here.
# A set, not a pipe into grep -q: under pipefail, grep's early exit can
# end printf with SIGPIPE and reject a valid name.
declare -A bin_set=()
while IFS= read -r b; do bin_set[$b]=1; done < <(awk '
  /^\[\[bin\]\][[:space:]]*$/ { inbin = 1; next }
  /^\[/ { inbin = 0 }
  inbin && /^name[[:space:]]*=/ { gsub(/^name[[:space:]]*=[[:space:]]*"|"[[:space:]]*$/, ""); print }
' fuzz/Cargo.toml)
failed=()
for t in "${targets[@]}"; do
  # Target names are fuzz/fuzz_targets/*.rs file stems and the fuzz crate's
  # [[bin]] names. Checked before cargo sees them (the unsafe-code policy
  # allows the run line below on that condition).
  if ! [[ "$t" =~ ^[a-z0-9_]+$ ]] || [[ -z "${bin_set[$t]:-}" ]]; then
    echo "::error::Unexpected fuzz target name."; exit 1
  fi
  start=$SECONDS
  echo "::group::$t"
  opts=$(options_for "$t") || opts=
  if [ -z "$opts" ]; then
    result=failed
    failed+=("$t")
    echo "::error::fuzz target $t has no valid row in fuzz/options.tsv"
  else
    read -r -a flags <<<"$opts"
    # Exactly the four libFuzzer options, each a positive integer.
    want=(max_len timeout malloc_limit_mb rss_limit_mb)
    if [ "${#flags[@]}" -ne 4 ]; then
      echo "::error::fuzz/options.tsv gave $t an unexpected option list."; exit 1
    fi
    for i in 0 1 2 3; do
      if ! [[ "${flags[$i]}" =~ ^-${want[$i]}=[1-9][0-9]*$ ]]; then
        echo "::error::fuzz/options.tsv gave $t an unexpected option."; exit 1
      fi
    done
    mkdir -p "fuzz/corpus/$t"
    corpus=("fuzz/corpus/$t")
    if test -d "fuzz/seeds/$t"; then
      corpus+=("fuzz/seeds/$t")
    fi
    # Corpus folders are under fuzz/ (built from the checked name above).
    for c in "${corpus[@]}"; do
      if ! [[ "$c" =~ ^fuzz/(corpus|seeds)/[a-z0-9_]+$ ]]; then
        echo "::error::Unexpected corpus folder."; exit 1
      fi
    done
    if cargo +nightly fuzz run --target x86_64-unknown-linux-gnu "$t" "${corpus[@]}" -- "${flags[@]}" "-max_total_time=$seconds"; then
      result=passed
    else
      result=failed
      failed+=("$t")
      echo "::error::fuzz target $t failed"
    fi
  fi
  echo "::endgroup::"
  files=0
  if test -d "fuzz/corpus/$t"; then files=$(find "fuzz/corpus/$t" -type f | wc -l); fi
  echo "| \`$t\` | $result | $((SECONDS - start)) | $files |" >> "$GITHUB_STEP_SUMMARY"
done
if [ "${#failed[@]}" -eq 0 ]; then
  echo "any_failed=false" >> "$GITHUB_OUTPUT"
  exit 0
fi
# Only the failed targets' folders, each under its target's name:
# upload-artifact roots a single folder at itself, so they are copied into
# one staging folder rather than listed.
stage="$RUNNER_TEMP/fuzz-artifacts"
mkdir -p "$stage"
for t in "${failed[@]}"; do
  if test -d "fuzz/artifacts/$t"; then cp -R "fuzz/artifacts/$t" "$stage/$t"; fi
done
{
  echo
  echo "Failed: ${failed[*]}. Their crash folders, where libFuzzer wrote one, are in the fuzz-artifacts-shard-${SHARD:-?} artifact."
} >> "$GITHUB_STEP_SUMMARY"
{
  echo "any_failed=true"
  echo "failed=${failed[*]}"
} >> "$GITHUB_OUTPUT"
