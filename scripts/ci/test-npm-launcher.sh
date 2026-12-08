#!/usr/bin/env bash
# Stages the npm packages with fake binaries, installs them into a throwaway node_modules
# and checks that the envsift launcher runs the right binary and forwards its exit code.
set -euo pipefail

repository_root="$(git rev-parse --show-toplevel)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
version="9.9.9-test.1"

targets=(
  x86_64-unknown-linux-gnu
  x86_64-unknown-linux-musl
  aarch64-unknown-linux-gnu
  aarch64-apple-darwin
  x86_64-apple-darwin
)
for target in "${targets[@]}"; do
  mkdir -p "$work/binaries/$target"
  # shellcheck disable=SC2016 # the fake binary expands $* and $1 itself
  printf '#!/bin/sh\necho "fake envsift %s $*"\n[ "$1" = "fail" ] && exit 7\nexit 0\n' "$target" \
    > "$work/binaries/$target/envsift"
  chmod 755 "$work/binaries/$target/envsift"
done
printf 'fake preload library\n' > "$work/binaries/x86_64-unknown-linux-gnu/libenvsift_trace.so"
mkdir -p "$work/binaries/x86_64-pc-windows-msvc"
printf 'not a real exe\n' > "$work/binaries/x86_64-pc-windows-msvc/envsift.exe"

node "$repository_root/packages/npm/scripts/stage.ts" \
  --version "$version" --binaries "$work/binaries" --out "$work/npm"

echo "Publish order:"
cat "$work/npm/publish-order.txt"
[ "$(tail -n 1 "$work/npm/publish-order.txt")" = "envsift" ]

wrapper_version="$(node -p "require('$work/npm/envsift/package.json').version")"
optional="$(node -p "require('$work/npm/envsift/package.json').optionalDependencies['@envsift/cli-linux-x64']")"
libc="$(node -p "require('$work/npm/linux-x64-musl/package.json').libc.join(',')")"
[ "$wrapper_version" = "$version" ] || { echo "wrapper version is $wrapper_version"; exit 1; }
[ "$optional" = "$version" ] || { echo "optional dependency version is $optional"; exit 1; }
[ "$libc" = "musl" ] || { echo "linux-x64-musl libc is $libc"; exit 1; }
[ -x "$work/npm/linux-x64/bin/envsift" ] || { echo "linux-x64 binary is not executable"; exit 1; }
[ -f "$work/npm/linux-x64/bin/libenvsift_trace.so" ] || { echo "trace library missing"; exit 1; }

while IFS= read -r dir; do
  (cd "$work/npm/$dir" && npm pack --dry-run --json > /dev/null)
done < "$work/npm/publish-order.txt"
echo "npm pack accepted every package"

project="$work/project"
mkdir -p "$project/node_modules/@envsift"
cp -R "$work/npm/envsift" "$project/node_modules/envsift"
cp -R "$work/npm/linux-x64" "$project/node_modules/@envsift/cli-linux-x64"
cp -R "$work/npm/linux-x64-musl" "$project/node_modules/@envsift/cli-linux-x64-musl"
launcher="$project/node_modules/envsift/bin/envsift.js"

output="$(node "$launcher" --version)"
echo "$output"
case "$output" in
  "fake envsift x86_64-unknown-linux-gnu --version" | "fake envsift x86_64-unknown-linux-musl --version") ;;
  *)
    echo "unexpected launcher output: $output"
    exit 1
    ;;
esac

set +e
node "$launcher" fail > /dev/null
status=$?
set -e
[ "$status" -eq 7 ] || { echo "launcher returned $status instead of 7"; exit 1; }

override="$(ENVSIFT_BINARY="$work/binaries/aarch64-apple-darwin/envsift" node "$launcher" hi)"
[ "$override" = "fake envsift aarch64-apple-darwin hi" ] || { echo "ENVSIFT_BINARY ignored: $override"; exit 1; }

rm -rf "$project/node_modules/@envsift"
set +e
node "$launcher" --version > /dev/null 2> "$work/missing.txt"
status=$?
set -e
cat "$work/missing.txt"
if [ "$status" -ne 3 ] || ! grep -q -- "--include=optional" "$work/missing.txt"; then
  echo "missing package error not reported (exit $status)"
  exit 1
fi

echo "npm launcher tests passed"
