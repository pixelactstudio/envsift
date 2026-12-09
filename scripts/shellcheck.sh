#!/usr/bin/env bash
# Runs ShellCheck on every tracked shell script.
set -euo pipefail

shellcheck_image="koalaman/shellcheck:v0.11.0"
repository_root="$(git rev-parse --show-toplevel)"

mapfile -t files < <(git -C "$repository_root" ls-files -- '*.sh')
if [ "${#files[@]}" -eq 0 ]; then
  echo "No shell scripts to check."
  exit 0
fi

docker run --rm -v "$repository_root:/repo:ro" -w /repo "$shellcheck_image" --format=gcc "${files[@]}"
