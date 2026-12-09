#!/usr/bin/env bash
# Writes a markdown table from a Lighthouse CI filesystem upload (manifest.json).
# Usage: scripts/perf/lighthouse-summary.sh <reports dir>
set -euo pipefail

reports="${1:?usage: lighthouse-summary.sh <reports dir>}"
manifest="$reports/manifest.json"

echo "## Lighthouse"
echo ""
if [ ! -f "$manifest" ]; then
  echo "No Lighthouse results. Check the job log; the build or the preview server may have failed."
  exit 0
fi

echo "Budgets: performance ≥ 90, accessibility ≥ 95, best practices ≥ 95, SEO ≥ 95, total weight ≤ 600 KB."
echo ""
echo "| Page | Performance | Accessibility | Best practices | SEO | LCP | TBT | CLS | JS | Total weight |"
echo "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"

jq -r '.[] | select(.isRepresentativeRun) | [.url, .jsonPath] | @tsv' "$manifest" |
  while IFS=$'\t' read -r url json; do
    if [ ! -f "$json" ]; then json="$reports/$(basename "$json")"; fi
    # shellcheck disable=SC2016 # $url is a jq variable
    jq -r --arg url "$url" '
      def score(name): (.categories[name].score // 0) * 100 | round | tostring;
      def ms(name): (.audits[name].numericValue // 0) | round | tostring + " ms";
      def kb(bytes): (bytes / 1024 | round | tostring) + " KB";
      ([.audits["network-requests"].details.items[]? | select(.resourceType == "Script") | .transferSize] | add // 0) as $js |
      "| \($url | sub("^https?://[^/]+"; "")) | \(score("performance")) | \(score("accessibility")) | \(score("best-practices")) | \(score("seo")) | \(ms("largest-contentful-paint")) | \(ms("total-blocking-time")) | \((.audits["cumulative-layout-shift"].numericValue // 0) * 1000 | round / 1000) | \(kb($js)) | \(kb(.audits["total-byte-weight"].numericValue // 0)) |"
    ' "$json"
  done
