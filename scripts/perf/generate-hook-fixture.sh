#!/usr/bin/env bash
# Generates a git repository with a commit ready to be checked by the pre-commit hook.
# Usage: scripts/perf/generate-hook-fixture.sh <dir> <staged files> [tracked files]
set -euo pipefail

dir="${1:?usage: generate-hook-fixture.sh <dir> <staged files> [tracked files]}"
staged="${2:?usage: generate-hook-fixture.sh <dir> <staged files> [tracked files]}"
tracked="${3:-3000}"

rm -rf "$dir"
mkdir -p "$dir"
git -C "$dir" init --quiet

# Values are random, so the file holds no real secret.
for i in $(seq 1 30); do
  printf 'SERVICE_%s_SECRET=%s\n' "$i" "$(od -An -N20 -tx1 /dev/urandom | tr -d ' \n')"
done > "$dir/.env"
printf 'SERVICE_1_SECRET=\nPORT=3000\n' > "$dir/.env.example"
echo ".env" > "$dir/.gitignore"

body=""
for line in $(seq 1 40); do
  body+="export const option$line = { apiKey: process.env.SERVICE_${line}_SECRET, retries: $line };"$'\n'
done

for i in $(seq 0 $((tracked - 1))); do
  folder="$dir/src/module$((i / 100))"
  if [ $((i % 100)) -eq 0 ]; then mkdir -p "$folder"; fi
  printf '// file %s\n%s' "$i" "$body" > "$folder/file$i.ts"
done

commit() {
  git -C "$dir" -c user.name=perf -c user.email=perf@example.invalid \
    -c commit.gpgsign=false -c core.hooksPath=/dev/null commit --quiet --message "$1"
}
git -C "$dir" add --all
commit "base"

# Nine of ten staged files are edits, the rest are new.
for i in $(seq 0 $((staged - 1))); do
  if [ $((i % 10)) -eq 9 ]; then
    printf '// new %s\n%s' "$i" "$body" > "$dir/src/module0/new$i.ts"
  else
    printf 'export const token%s = session.token;\n' "$i" >> "$dir/src/module$((i / 100))/file$i.ts"
  fi
done
git -C "$dir" add --all
