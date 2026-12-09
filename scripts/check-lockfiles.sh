#!/usr/bin/env bash
# Regenerates pnpm-lock.yaml and Cargo.lock without running install scripts and reports
# whether they differ from the committed files.
#
# Writes `changed=true|false` to $GITHUB_OUTPUT when it runs in GitHub Actions.
set -euo pipefail

vp install --lockfile-only --ignore-scripts --no-frozen-lockfile --fix-lockfile
cargo metadata --format-version 1 >/dev/null

changed=false
if [ -n "$(git status --porcelain -- pnpm-lock.yaml Cargo.lock)" ]; then
  changed=true
  git status --short -- pnpm-lock.yaml Cargo.lock
fi

if [ -n "${GITHUB_OUTPUT:-}" ]; then
  echo "changed=$changed" >>"$GITHUB_OUTPUT"
fi
echo "Lockfiles changed: $changed"
