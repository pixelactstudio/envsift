#!/usr/bin/env bash
# Benchmarks the envsift release binary with hyperfine and writes a markdown summary.
# Usage: scripts/perf/cli-bench.sh <envsift binary> [output dir]
set -euo pipefail

binary="${1:?usage: cli-bench.sh <envsift binary> [output dir]}"
out="${2:-perf-results}"
summary="${GITHUB_STEP_SUMMARY:-/dev/stdout}"
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
fixture_files="${SCAN_FIXTURE_FILES:-3000}"

export ENVSIFT_TELEMETRY=0
export DO_NOT_TRACK=1

mkdir -p "$out"
binary="$(cd "$(dirname "$binary")" && pwd)/$(basename "$binary")"

size_bytes="$(wc -c < "$binary" | tr -d ' ')"
size_mib="$(awk -v bytes="$size_bytes" 'BEGIN { printf "%.2f", bytes / 1048576 }')"
version="$("$binary" --version 2> /dev/null || echo unknown)"

{
  echo "## CLI performance"
  echo ""
  echo "| Metric | Value |"
  echo "| --- | --- |"
  echo "| Version | \`$version\` |"
  echo "| Release binary size (linux x86_64) | $size_mib MiB ($size_bytes bytes) |"
  echo ""
} >> "$summary"

hyperfine --shell=none --warmup 5 --runs 50 \
  --command-name "envsift --version" \
  --export-markdown "$out/startup.md" --export-json "$out/startup.json" \
  "$binary --version"

{
  echo "### Startup"
  echo ""
  cat "$out/startup.md"
  echo ""
} >> "$summary"

fixture="$out/scan-fixture"
bash "$script_dir/generate-scan-fixture.sh" "$fixture" "$fixture_files"

set +e
"$binary" -C "$fixture" scan > /dev/null 2> "$out/scan-probe.txt"
status=$?
set -e

echo "### Scan ($fixture_files files)" >> "$summary"
echo "" >> "$summary"
if [ "$status" -eq 0 ] || [ "$status" -eq 1 ]; then
  # Exit 1 means findings, which is expected for this fixture.
  hyperfine --shell=none --warmup 2 --runs 10 --ignore-failure \
    --command-name "envsift scan" \
    --export-markdown "$out/scan.md" --export-json "$out/scan.json" \
    "$binary -C $fixture scan"
  cat "$out/scan.md" >> "$summary"
else
  reason="$(head -n 1 "$out/scan-probe.txt")"
  echo "Skipped: \`envsift scan\` exited with $status (${reason:-no output}). It is not implemented yet." >> "$summary"
fi
echo "" >> "$summary"

# Full pipeline: scan, env files, findings and the report JSON, without a browser.
if [ "$status" -eq 0 ] || [ "$status" -eq 1 ]; then
  report_out="$(mktemp)"
  echo "### Report and why ($fixture_files files)" >> "$summary"
  echo "" >> "$summary"
  hyperfine --shell=none --warmup 2 --runs 10 --ignore-failure \
    --command-name "envsift report --json-file" \
    --command-name "envsift why SERVICE_VAR_1" \
    --export-markdown "$out/report.md" --export-json "$out/report.json" \
    "$binary -C $fixture --quiet report --no-open --json-file $report_out" \
    "$binary -C $fixture why SERVICE_VAR_1"
  cat "$out/report.md" >> "$summary"
  echo "" >> "$summary"
fi

# The pre-commit hook: a normal commit and a large one, in a repository of 3,000 files.
for staged in 5 500; do
  bash "$script_dir/generate-hook-fixture.sh" "$out/hook-$staged" "$staged"
done
echo "### Pre-commit hook (3000 tracked files)" >> "$summary"
echo "" >> "$summary"
hyperfine --shell=none --warmup 3 --runs 20 \
  --command-name "guard pre-commit, 5 staged files" \
  --command-name "guard pre-commit, 500 staged files" \
  --export-markdown "$out/hook.md" --export-json "$out/hook.json" \
  "$binary -C $out/hook-5 guard run pre-commit" \
  "$binary -C $out/hook-500 guard run pre-commit"
cat "$out/hook.md" >> "$summary"
echo "" >> "$summary"

# What agents run all day. The 30 secrets of the project have no provider, so they stay real.
bash "$script_dir/generate-hook-fixture.sh" "$out/exec-key" 5
printf 'STRIPE_SECRET_KEY=sk_%s_%s\n' test "$(od -An -N20 -tx1 /dev/urandom | tr -d ' \n')" >> "$out/exec-key/.env"
echo "### exec (3000 files, 30 secrets)" >> "$summary"
echo "" >> "$summary"
hyperfine --shell=none --warmup 5 --runs 50 \
  --command-name "sh -c true" \
  --command-name "envsift exec -- true, no key to fake" \
  --command-name "envsift exec -- true, one fake key" \
  --export-markdown "$out/exec.md" --export-json "$out/exec.json" \
  "sh -c true" \
  "$binary -C $out/hook-5 exec --fake-keys -- true" \
  "$binary -C $out/exec-key exec --fake-keys -- true"
cat "$out/exec.md" >> "$summary"
echo "" >> "$summary"
