#!/usr/bin/env bash
# Generates a large fake project for scan benchmarks.
# Usage: scripts/perf/generate-scan-fixture.sh <dir> [files]
set -euo pipefail

dir="${1:?usage: generate-scan-fixture.sh <dir> [files]}"
files="${2:-3000}"

rm -rf "$dir"
mkdir -p "$dir"

cat > "$dir/package.json" << 'JSON'
{
  "name": "envsift-perf-fixture",
  "private": true,
  "dependencies": { "next": "15.0.0", "vite": "6.0.0" }
}
JSON

{
  echo "# Generated for envsift scan benchmarks. Values are fake."
  for i in $(seq 0 299); do echo "SERVICE_VAR_$i="; done
  for i in $(seq 0 39); do echo "NEXT_PUBLIC_FLAG_$i="; done
} > "$dir/.env.example"

filler=""
for line in $(seq 1 40); do
  filler+="// filler line $line keeps files realistically sized for the scanner"$'\n'
done
py_filler="${filler//\/\//#}"

for ((i = 0; i < files; i++)); do
  module="$dir/src/module-$((i % 60))"
  mkdir -p "$module"
  var=$((i % 300))
  flag=$((i % 40))
  case $((i % 4)) in
    0)
      printf '%s\nexport const config%d = {\n  url: process.env.SERVICE_VAR_%d,\n  flag: process.env["NEXT_PUBLIC_FLAG_%d"],\n}\n' \
        "$filler" "$i" "$var" "$flag" > "$module/file-$i.ts"
      ;;
    1)
      printf '%s\nimport os\n\nvalue_%d = os.environ.get("SERVICE_VAR_%d")\nother_%d = os.getenv("MISSING_VAR_%d")\n' \
        "$py_filler" "$i" "$var" "$i" "$((i % 25))" > "$module/file_$i.py"
      ;;
    2)
      printf 'package main\n\nimport "os"\n\n%s\nfunc value%d() string { return os.Getenv("SERVICE_VAR_%d") }\n' \
        "$filler" "$i" "$var" > "$module/file_$i.go"
      ;;
    3)
      printf '%s\nexport const Component%d = () => import.meta.env.VITE_FEATURE_%d\n' \
        "$filler" "$i" "$((i % 30))" > "$module/file-$i.tsx"
      ;;
  esac
done

echo "Generated $files files in $dir"
