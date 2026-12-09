#!/usr/bin/env bash
# Writes a markdown table from the estimates criterion saves under target/criterion.
# Usage: scripts/perf/criterion-summary.sh <criterion dir>
set -euo pipefail

dir="${1:?usage: criterion-summary.sh <criterion dir>}"

echo "### Criterion benchmarks"
echo ""
benches=()
if [ -d "$dir" ]; then
  mapfile -t benches < <(find "$dir" -path '*/new/benchmark.json' | sort)
fi
if [ "${#benches[@]}" -eq 0 ]; then
  echo "No criterion results. Check the job log."
  exit 0
fi

echo "| Benchmark | Mean | 95% interval | Throughput |"
echo "| --- | ---: | ---: | ---: |"
for bench in "${benches[@]}"; do
  estimates="$(dirname "$bench")/estimates.json"
  if [ ! -f "$estimates" ]; then continue; fi
  # shellcheck disable=SC2016 # $b, $e and $m are jq variables
  jq -r -n --slurpfile b "$bench" --slurpfile e "$estimates" '
    def fmt_time:
      if . >= 1e9 then "\(. / 1e9 * 100 | round / 100) s"
      elif . >= 1e6 then "\(. / 1e6 * 100 | round / 100) ms"
      elif . >= 1e3 then "\(. / 1e3 * 100 | round / 100) µs"
      else "\(. * 100 | round / 100) ns" end;
    $b[0] as $bench | $e[0].mean as $m |
    ($bench.throughput.Bytes // null) as $bytes |
    (if $bytes then "\($bytes / ($m.point_estimate / 1e9) / 1048576 | round) MiB/s" else "" end) as $rate |
    "| \($bench.full_id) | \($m.point_estimate | fmt_time) | \($m.confidence_interval.lower_bound | fmt_time) to \($m.confidence_interval.upper_bound | fmt_time) | \($rate) |"
  '
done
