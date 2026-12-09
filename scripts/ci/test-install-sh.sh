#!/usr/bin/env bash
# Runs apps/web/public/install.sh against fake releases served from a local directory.
# Usage: scripts/ci/test-install-sh.sh [shell]   (default shell: sh)
set -euo pipefail

shell="${1:-sh}"
repository_root="$(git rev-parse --show-toplevel)"
installer="$repository_root/apps/web/public/install.sh"
port="${INSTALL_TEST_PORT:-8765}"
work="$(mktemp -d)"
server_pid=""

cleanup() {
  if [ -n "$server_pid" ]; then kill "$server_pid" 2> /dev/null || true; fi
  rm -rf "$work"
}
trap cleanup EXIT

sha256() {
  if command -v sha256sum > /dev/null; then
    sha256sum "$1" | cut -d ' ' -f 1
  else
    shasum -a 256 "$1" | cut -d ' ' -f 1
  fi
}

targets=(
  x86_64-unknown-linux-gnu
  x86_64-unknown-linux-musl
  aarch64-unknown-linux-gnu
  aarch64-apple-darwin
  x86_64-apple-darwin
)

# 9.9.9 is a good release, 8.8.8 has wrong checksums, 7.7.7 does not exist.
for version in 9.9.9 8.8.8; do
  release="$work/releases/v$version"
  mkdir -p "$release"
  for target in "${targets[@]}"; do
    name="envsift-$version-$target"
    mkdir -p "$work/stage/$name"
    printf '#!/bin/sh\necho "envsift %s (%s)"\n' "$version" "$target" > "$work/stage/$name/envsift"
    chmod 755 "$work/stage/$name/envsift"
    printf 'fake preload library\n' > "$work/stage/$name/libenvsift_trace.so"
    tar -C "$work/stage" -czf "$release/$name.tar.gz" "$name"
    if [ "$version" = "8.8.8" ]; then
      hash="0000000000000000000000000000000000000000000000000000000000000000"
    else
      hash="$(sha256 "$release/$name.tar.gz")"
    fi
    printf '%s  %s\n' "$hash" "$name.tar.gz" > "$release/$name.tar.gz.sha256"
  done
done

python3 -m http.server "$port" --bind 127.0.0.1 --directory "$work/releases" > "$work/server.log" 2>&1 &
server_pid=$!
base="http://127.0.0.1:$port"
for _ in $(seq 1 50); do
  if curl --silent --fail --output /dev/null "$base/v9.9.9/"; then break; fi
  sleep 0.2
done

failures=0
pass() { echo "ok - $1"; }
fail() {
  echo "not ok - $1"
  sed 's/^/    /' "$work/output.txt"
  failures=$((failures + 1))
}

run_installer() {
  # run_installer <version> <install dir> [PATH]
  set +e
  env ENVSIFT_VERSION="$1" ENVSIFT_DOWNLOAD_BASE="$base" ENVSIFT_INSTALL_DIR="$2" \
    PATH="${3:-$PATH}" "$shell" "$installer" > "$work/output.txt" 2>&1
  status=$?
  set -e
}

run_installer 9.9.9 "$work/bin"
if [ "$status" -eq 0 ] && [ -x "$work/bin/envsift" ] && grep -q "checksum verified" "$work/output.txt" &&
  grep -q "envsift 9.9.9" "$work/output.txt"; then
  pass "installs a release and verifies its checksum"
else
  fail "installs a release and verifies its checksum (exit $status)"
fi

if [ -f "$work/bin/libenvsift_trace.so" ] || [ "$(uname -s)" != "Linux" ]; then
  pass "installs the trace library next to the binary on Linux"
else
  fail "installs the trace library next to the binary on Linux"
fi

if grep -q "is not on your PATH" "$work/output.txt" && grep -q "export PATH=\"$work/bin:" "$work/output.txt"; then
  pass "prints a PATH hint when the install directory is not on PATH"
else
  fail "prints a PATH hint when the install directory is not on PATH"
fi

run_installer v9.9.9 "$work/bin" "$work/bin:$PATH"
if [ "$status" -eq 0 ] && ! grep -q "is not on your PATH" "$work/output.txt"; then
  pass "accepts a v-prefixed version, reinstalls and skips the hint when on PATH"
else
  fail "accepts a v-prefixed version, reinstalls and skips the hint when on PATH (exit $status)"
fi

run_installer 8.8.8 "$work/bad"
if [ "$status" -ne 0 ] && grep -q "checksum mismatch" "$work/output.txt" && [ ! -e "$work/bad/envsift" ]; then
  pass "refuses an archive with a wrong checksum"
else
  fail "refuses an archive with a wrong checksum (exit $status)"
fi

run_installer 7.7.7 "$work/missing"
if [ "$status" -ne 0 ] && grep -q "could not download" "$work/output.txt" && [ ! -e "$work/missing/envsift" ]; then
  pass "fails clearly when the release does not exist"
else
  fail "fails clearly when the release does not exist (exit $status)"
fi

if [ "$failures" -ne 0 ]; then
  echo "$failures install.sh test(s) failed"
  exit 1
fi
echo "All install.sh tests passed with $shell"
