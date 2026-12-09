# Releasing

Releases are cut from a tag. `.github/workflows/release.yml` builds the `envsift` CLI for every
supported target, publishes a GitHub release with the archives and checksums, and publishes the
npm packages when an npm token is configured.

## Cut a release

1. Bump `[workspace.package].version` in `Cargo.toml` (for example `0.2.0`). Every crate inherits
   it, and `envsift --version` prints it.
2. Merge that change to `main`.
3. Tag the merge commit and push the tag:

   ```sh
   git tag v0.2.0
   git push origin v0.2.0
   ```

The workflow refuses a tag that does not match the Cargo version. Versions with a prerelease part
(`v0.2.0-rc.1`) become GitHub prereleases and go to the npm `next` dist-tag; everything else goes to
`latest`.

### Dry run

Run the workflow by hand (Actions → Release → Run workflow) with **dry_run** checked (the default).
It builds and packages everything, then uploads the archives as the `release-assets` artifact and
runs `npm pack --dry-run` instead of publishing. Use it to check a release before tagging.

## What gets built

| Target                      | Runner             | Archive   | Notes                                    |
| --------------------------- | ------------------ | --------- | ---------------------------------------- |
| `x86_64-unknown-linux-gnu`  | `ubuntu-24.04`     | `.tar.gz` | glibc 2.39+, ships `libenvsift_trace.so` |
| `aarch64-unknown-linux-gnu` | `ubuntu-24.04-arm` | `.tar.gz` | glibc 2.39+, ships `libenvsift_trace.so` |
| `x86_64-unknown-linux-musl` | `ubuntu-24.04`     | `.tar.gz` | static binary for Alpine and old distros |
| `aarch64-apple-darwin`      | `macos-latest`     | `.tar.gz` |                                          |
| `x86_64-apple-darwin`       | `macos-latest`     | `.tar.gz` | cross-compiled, not smoke tested         |
| `x86_64-pc-windows-msvc`    | `windows-latest`   | `.zip`    |                                          |

Each archive is named `envsift-<version>-<target>.<ext>` and contains a top-level
`envsift-<version>-<target>/` directory with the binary, `LICENSE` and `README.md`. Linux archives
also contain `libenvsift_trace.so`, the `LD_PRELOAD` shim that `envsift trace` uses for native
programs, built from `crates/envsift-trace-preload`. Every archive has a `<archive>.sha256` file,
and `checksums.txt` lists them all.

The workflow builds `@envsift/report-ui` first so the binaries embed the full report UI (a plain
`cargo build` without it embeds a minimal fallback page). Release binaries also embed the public
PostHog project token and host (`ENVSIFT_POSTHOG_KEY`, `ENVSIFT_POSTHOG_HOST`) for anonymous CLI
telemetry. Neither is a secret. See [telemetry.md](./telemetry.md) for what is sent.

## npm

`packages/npm` holds the npm distribution:

- `@envsift/cli`: a small Node.js launcher (`bin/envsift.js`) that finds the platform package for
  the current machine and runs its binary. `ENVSIFT_BINARY` overrides the binary path. The command
  is still `envsift`. npm refuses the unscoped name `envsift` as too similar to `envify`.
- `@envsift/cli-<os>-<arch>`: one package per platform with the binary in `bin/` (generated at
  release time from `PLATFORMS` in `envsift/lib/platform.js`): `linux-x64`, `linux-x64-musl`,
  `linux-arm64`, `darwin-arm64`, `darwin-x64`, `win32-x64`.

`packages/npm/scripts/stage.ts` stamps the version, copies the binaries in and writes
`publish-order.txt`. The release job publishes the platform packages first and the wrapper last,
with `npm publish --provenance --access public`. Versions that are already on npm are skipped, so a
failed job can be re-run.

## Secrets

- `NPM_TOKEN` (optional): an npm automation token with publish rights to the `@envsift`
  scope. Without it the npm step logs that publishing was skipped and the rest of the
  release still runs.

The GitHub release uses the workflow's own `GITHUB_TOKEN`; no other secret is needed.

## Install scripts

The website serves the installers from `apps/web/public`:

- `https://envsift.damnlabs.com/install.sh` (Linux, macOS)
- `https://envsift.damnlabs.com/install.ps1` (Windows)

Both download the release archive for the machine, verify its SHA-256 checksum and install the
binary. They read `ENVSIFT_VERSION` (default: latest release), `ENVSIFT_INSTALL_DIR` and
`ENVSIFT_DOWNLOAD_BASE` (a mirror or a test server). The Distribution workflow tests them against
fake releases served from a local directory.

## GitHub Action

`action.yml` at the repository root is the [EnvSift check action](./github-action.md). Workflows
reference it by a git ref of this repository, and by default it installs the latest CLI release,
so every new release reaches its users without changing the action.

[github-action.md](./github-action.md) uses `pixelactstudio/envsift@v1`. A moving major tag such
as `v1` matches the `v*` filter of the Release workflow, so pushing it starts a release run that
the plan job refuses because `v1` is not the Cargo version. That failed run is expected and
publishes nothing. Move the tag after the release is out:

```sh
git tag -f v1 v0.3.1
git push -f origin v1
```

## Checks after a release

- The release page lists 6 archives, 6 `.sha256` files and `checksums.txt`.
- `curl -fsSL https://envsift.damnlabs.com/install.sh | sh` installs the new version.
- `npx @envsift/cli@<version> --version` prints the new version (when npm publishing is enabled).
