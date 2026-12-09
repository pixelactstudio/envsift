#!/bin/sh
# Installs the envsift CLI from GitHub releases.
#
#   curl -fsSL https://envsift.damnlabs.com/install.sh | sh
#
# Environment:
#   ENVSIFT_VERSION        version to install, for example 0.2.0 (default: latest release)
#   ENVSIFT_INSTALL_DIR    where to put the binary (default: ~/.local/bin)
#   ENVSIFT_DOWNLOAD_BASE  release download base URL (default: GitHub releases)
#
# The archive is checked against its published SHA-256 checksum before anything is installed.
set -eu

REPOSITORY="pixelactstudio/envsift"
DEFAULT_DOWNLOAD_BASE="https://github.com/$REPOSITORY/releases/download"
# Downloads use HTTPS only, unless a custom ENVSIFT_DOWNLOAD_BASE (a mirror or a test server) is set.
CURL_PROTO="=https"
if [ -n "${ENVSIFT_DOWNLOAD_BASE:-}" ]; then
  CURL_PROTO="=https,http,file"
fi

say() {
  printf 'envsift: %s\n' "$*"
}

fail() {
  printf 'envsift: error: %s\n' "$*" >&2
  exit 1
}

has() {
  command -v "$1" > /dev/null 2>&1
}

download() {
  # download <url> <file>
  if has curl; then
    curl --proto "$CURL_PROTO" --fail --silent --show-error --location --retry 3 \
      --output "$2" "$1"
  elif has wget; then
    wget --quiet --tries=3 --output-document="$2" "$1"
  else
    fail "curl or wget is required"
  fi
}

latest_version() {
  if has curl; then
    url="$(curl --fail --silent --show-error --location --retry 3 \
      --output /dev/null --write-out '%{url_effective}' \
      "https://github.com/$REPOSITORY/releases/latest")" ||
      fail "could not look up the latest release"
    tag="${url##*/}"
  elif has wget; then
    tag="$(wget --quiet --output-document=- \
      "https://api.github.com/repos/$REPOSITORY/releases/latest" |
      sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -n 1)"
  else
    fail "curl or wget is required"
  fi
  case "$tag" in
    v[0-9]*) printf '%s\n' "${tag#v}" ;;
    *) fail "could not find the latest release (got \"$tag\"); set ENVSIFT_VERSION" ;;
  esac
}

is_musl() {
  if has ldd && ldd --version 2>&1 | grep -qi musl; then
    return 0
  fi
  for loader in /lib/ld-musl-*.so.1; do
    [ -e "$loader" ] && return 0
  done
  return 1
}

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os" in
    Linux)
      case "$arch" in
        x86_64 | amd64)
          if is_musl; then
            echo "x86_64-unknown-linux-musl"
          else
            echo "x86_64-unknown-linux-gnu"
          fi
          ;;
        aarch64 | arm64)
          if is_musl; then
            fail "Linux arm64 with musl is not supported yet; build from source with cargo"
          fi
          echo "aarch64-unknown-linux-gnu"
          ;;
        *) fail "unsupported Linux architecture: $arch" ;;
      esac
      ;;
    Darwin)
      case "$arch" in
        arm64 | aarch64) echo "aarch64-apple-darwin" ;;
        x86_64)
          # A shell running under Rosetta reports x86_64 on Apple silicon.
          if [ "$(sysctl -n sysctl.proc_translated 2> /dev/null || echo 0)" = "1" ]; then
            echo "aarch64-apple-darwin"
          else
            echo "x86_64-apple-darwin"
          fi
          ;;
        *) fail "unsupported macOS architecture: $arch" ;;
      esac
      ;;
    MINGW* | MSYS* | CYGWIN* | Windows_NT)
      fail "on Windows, run: irm https://envsift.damnlabs.com/install.ps1 | iex"
      ;;
    *) fail "unsupported operating system: $os" ;;
  esac
}

sha256_of() {
  if has sha256sum; then
    sha256sum "$1" | cut -d ' ' -f 1
  elif has shasum; then
    shasum -a 256 "$1" | cut -d ' ' -f 1
  elif has openssl; then
    openssl dgst -sha256 "$1" | sed 's/^.*= *//'
  else
    fail "sha256sum, shasum or openssl is required to verify the download"
  fi
}

main() {
  has tar || fail "tar is required"
  has uname || fail "uname is required"

  target="$(detect_target)"
  version="${ENVSIFT_VERSION:-}"
  version="${version#v}"
  if [ -z "$version" ]; then
    version="$(latest_version)"
  fi
  base="${ENVSIFT_DOWNLOAD_BASE:-$DEFAULT_DOWNLOAD_BASE}"
  base="${base%/}"
  install_dir="${ENVSIFT_INSTALL_DIR:-$HOME/.local/bin}"

  name="envsift-$version-$target"
  archive="$name.tar.gz"
  url="$base/v$version/$archive"

  tmp="$(mktemp -d 2> /dev/null || mktemp -d -t envsift)"
  trap 'rm -rf "$tmp"' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  say "downloading envsift $version for $target"
  download "$url" "$tmp/$archive" || fail "could not download $url"
  download "$url.sha256" "$tmp/$archive.sha256" || fail "could not download $url.sha256"

  expected="$(cut -d ' ' -f 1 < "$tmp/$archive.sha256" | tr -d '\r' | tr '[:upper:]' '[:lower:]')"
  actual="$(sha256_of "$tmp/$archive")"
  if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
    fail "checksum mismatch for $archive (expected $expected, got $actual)"
  fi
  say "checksum verified"

  tar -xzf "$tmp/$archive" -C "$tmp"
  [ -f "$tmp/$name/envsift" ] || fail "the archive does not contain $name/envsift"

  mkdir -p "$install_dir"
  # Copy then rename so a running envsift is never left half-written.
  cp "$tmp/$name/envsift" "$install_dir/.envsift.tmp"
  chmod 755 "$install_dir/.envsift.tmp"
  mv -f "$install_dir/.envsift.tmp" "$install_dir/envsift"
  if [ -f "$tmp/$name/libenvsift_trace.so" ]; then
    cp "$tmp/$name/libenvsift_trace.so" "$install_dir/libenvsift_trace.so"
  fi

  say "installed $install_dir/envsift"
  "$install_dir/envsift" --version || true

  case ":${PATH:-}:" in
    *":$install_dir:"*) ;;
    *)
      say "$install_dir is not on your PATH. Add it with:"
      # shellcheck disable=SC2016 # print $PATH literally for the user to copy
      printf '\n  export PATH="%s:$PATH"\n\n' "$install_dir"
      say "and put that line in your shell profile (~/.profile, ~/.bashrc or ~/.zshrc)."
      ;;
  esac
}

main "$@"
