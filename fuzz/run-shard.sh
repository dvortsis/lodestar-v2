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
# row fails. A failure doesn't stop the others, and the outputs passed,
# failed and any_failed tell the job's later steps.
#
# A finding may be a security problem nobody has fixed yet, and these logs
# are public. So the log and the summary say which target failed, how
# (crash, memory, timeout) and after how long, and nothing the tool printed.
# The input and the end of the tool's output are encrypted to
# fuzz/findings.pem, whose private key isn't in CI. Up to 64 KB of that is
# printed between two marker lines; more is staged under
# $RUNNER_TEMP/fuzz-findings for the upload (output has_upload). If
# encrypting fails, nothing is printed or staged and the log says so.
# fuzz/README.md has the command that opens one.
set -euo pipefail

OPTIONS=fuzz/options.tsv
CERT=fuzz/findings.pem
# The most encrypted text the log takes, in bytes.
PRINT_MAX=65536

# Encrypts stdin to $CERT, as text. AES-256-GCM also detects a change.
# Whatever openssl says stays out of the log.
seal() {
  openssl cms -encrypt -binary -aes-256-gcm -recip "$CERT" \
    -keyopt rsa_padding_mode:oaep -keyopt rsa_oaep_md:sha256 -outform PEM 2>/dev/null
}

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
  # A finding must be readable by whoever holds the key, before there is one.
  sealed=$(echo check | seal) || sealed=
  if [[ "$sealed" != "-----BEGIN CMS-----"*"-----END CMS-----" ]]; then
    echo "::error::$CERT can't be encrypted to"; bad=1
  elif ! openssl x509 -in "$CERT" -noout -checkend $((90 * 86400)) > /dev/null; then
    echo "::warning::$CERT expires within 90 days: replace it (fuzz/README.md)"
  fi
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
  echo "| Target | Result | Kind | Seconds | Corpus files |"
  echo "| --- | --- | --- | --- | --- |"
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

# Runs target $t. The caller sends everything it prints to a file.
fuzz_target() {
    if cargo +nightly fuzz run --target x86_64-unknown-linux-gnu "$t" "${corpus[@]}" -- "${flags[@]}" "-max_total_time=$seconds"; then
      return 0
    fi
    return 1
}

# How target $1 failed, by the name libFuzzer gave the input it kept, or by
# cargo fuzz's last words in $2 when it was killed (the machine out of memory).
kind_of() {
  local f
  for f in "fuzz/artifacts/$1/"*; do
    case "${f##*/}" in
      crash-*) echo crash; return ;;
      oom-*) echo memory; return ;;
      timeout-*) echo timeout; return ;;
      leak-*) echo leak; return ;;
    esac
  done
  if grep -q 'signal: 9' "$2"; then echo killed; else echo "no input kept"; fi
}

# Counts target $1 as failed. Written at once: the nightly drops a failed
# target's corpus, also when this script is stopped before its end.
fail() {
  result=failed
  failed+=("$1")
  { echo "any_failed=true"; echo "failed=${failed[*]}"; } >> "$GITHUB_OUTPUT"
}

# Packs target $1's inputs and the last 200 lines of $2, encrypted, into $3.
# Fails unless the whole of it is there: openssl can end early on a full disk
# and still report success. Says nothing, because an input's file name is its
# hash.
pack() {
  local dir="$work/$1"
  {
    mkdir -p "$dir" && tail -n 200 "$2" > "$dir/output.txt" &&
      { ! test -d "fuzz/artifacts/$1" || cp -R "fuzz/artifacts/$1" "$dir/inputs"; } &&
      tar -C "$work" -czf - "$1" | seal > "$3" &&
      [ "$(tail -n 1 "$3")" = "-----END CMS-----" ]
  } 2>/dev/null
}

# Hands over target $1's finding, whose output is in $2: in the log, or
# staged for the upload.
hand_over() {
  local sealed="$work/$1.pem"
  if ! pack "$1" "$2" "$sealed"; then
    echo "::error::The finding of fuzz target $1 couldn't be encrypted, so it isn't printed or uploaded."
  elif [ "$(wc -c < "$sealed")" -le "$PRINT_MAX" ]; then
    echo "=== fuzz finding $1: begin ==="
    cat "$sealed"
    echo "=== fuzz finding $1: end ==="
  elif { mkdir -p "$stage" && cp "$sealed" "$stage/$1.pem"; } 2>/dev/null; then
    # At once, so a later target that ends the job doesn't lose the upload.
    echo "has_upload=true" >> "$GITHUB_OUTPUT"
    echo "The finding of fuzz target $1 is too long for the log: it's in the artifact named fuzz-findings-shard-${SHARD:-?}, encrypted."
  else
    echo "::error::The finding of fuzz target $1 couldn't be staged for the upload."
  fi
}

work=$(mktemp -d "$RUNNER_TEMP/fuzz-work.XXXXXX")
stage="$RUNNER_TEMP/fuzz-findings"
failed=()
passed=()
for t in "${targets[@]}"; do
  # Target names are fuzz/fuzz_targets/*.rs file stems and the fuzz crate's
  # [[bin]] names. Checked before cargo sees them (the unsafe-code policy
  # allows the run line below on that condition).
  if ! [[ "$t" =~ ^[a-z0-9_]+$ ]] || [[ -z "${bin_set[$t]:-}" ]]; then
    echo "::error::Unexpected fuzz target name."; exit 1
  fi
  start=$SECONDS
  kind=
  echo "fuzz target $t: running for up to $seconds s"
  opts=$(options_for "$t") || opts=
  if [ -z "$opts" ]; then
    kind="no options"
    fail "$t"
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
    if fuzz_target > "$work/output" 2>&1; then
      result=passed
      passed+=("$t")
      echo "fuzz target $t: passed after $((SECONDS - start)) s"
    else
      kind=$(kind_of "$t" "$work/output")
      fail "$t"
      echo "::error::fuzz target $t failed ($kind) after $((SECONDS - start)) s"
      hand_over "$t" "$work/output"
    fi
  fi
  files=0
  if test -d "fuzz/corpus/$t"; then files=$(find "fuzz/corpus/$t" -type f | wc -l); fi
  echo "| \`$t\` | $result | $kind | $((SECONDS - start)) | $files |" >> "$GITHUB_STEP_SUMMARY"
done
# The targets whose corpora may be public (fuzz-nightly.yml): one that failed
# may hold the input that did it.
echo "passed=${passed[*]}" >> "$GITHUB_OUTPUT"
if [ "${#failed[@]}" -eq 0 ]; then
  echo "any_failed=false" >> "$GITHUB_OUTPUT"
  exit 0
fi
{
  echo
  echo "Failed: ${failed[*]}. What each kept is in the job's log or the artifact named fuzz-findings-shard-${SHARD:-?}, encrypted, unless the log says it couldn't be (fuzz/README.md)."
} >> "$GITHUB_STEP_SUMMARY"
