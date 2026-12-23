<div align="center">
  <img src="./apps/web/public/envsift-mark.svg" alt="EnvSift" width="56" height="56" />
  <h1>EnvSift</h1>
  <p>Understand, share and protect your env, without trusting a server.</p>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./apps/web/public/screens/tui-home-dark.webp" />
    <img src="./apps/web/public/screens/tui-home-light.webp" alt="The EnvSift terminal app: the apps of a repository and what needs attention." width="574" />
  </picture>
  <p><code>envsift</code> in a project opens this.</p>
</div>

EnvSift is two things:

- **`envsift`**, a local CLI that lets AI agents use your secrets without reading them,
  explains where a variable comes from, shares env files encrypted to GitHub users' SSH keys and
  checks pull requests for undocumented variables.
- **Web tools** at [envsift.damnlabs.com](https://envsift.damnlabs.com) that compare, check,
  validate, encrypt and decrypt `.env` files in your browser tab.

Values stay on your machine. The only time anything leaves it is when you ask a command to send
encrypted data (`envsift send`, team files you commit) or to list variable _names_ on a hosting
platform (`envsift drift`, `envsift check`). Reports hold names, shapes and salted fingerprints,
never values.

## Install

macOS and Linux:

```sh
curl -fsSL https://envsift.damnlabs.com/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://envsift.damnlabs.com/install.ps1 | iex
```

With npm (any OS with Node.js 18+):

```sh
npm install --global @envsift/cli
# or run it once without installing
npx @envsift/cli --help
```

Pin a version with `ENVSIFT_VERSION=0.4.0` and choose the folder with `ENVSIFT_INSTALL_DIR`
(default `~/.local/bin`, or `%LOCALAPPDATA%\envsift\bin` on Windows). The scripts verify the
SHA-256 checksum of every download. Prebuilt binaries are on the
[releases page](https://github.com/pixelactstudio/envsift/releases): Linux x64 (glibc and static
musl), Linux arm64, macOS (Apple silicon and Intel) and Windows x64.

From source: `cargo install --git https://github.com/pixelactstudio/envsift envsift-cli`

## CLI tour

```sh
envsift scan                       # the env vars your code reads, per app, and what is missing
envsift why DATABASE_URL           # which file wins, shell overrides, usages, restart hints
envsift report                     # health report in your browser (names and shapes only)
envsift fix                        # does what the report asks for, one change at a time
envsift send --to octocat          # encrypt .env to a GitHub user's SSH keys, get a link
envsift open 'https://envsift.damnlabs.com/o#v2...' --merge   # into the env files your app reads
envsift team init && envsift team add octocat --env development
envsift agent init                 # give AI agents the envsift MCP server instead of your .env
envsift agent run -- claude        # Linux: start an agent in a lock, where env files look empty
envsift exec -- npm test           # run with env or team values; secrets in output become [NAME]
envsift mask -- docker compose up  # hide secret values in any command's output
envsift trace -- node server.js    # which files load and which packages read which variables
envsift setup                      # fill .env from .env.example or the code, compose services and team
envsift check --base origin/main   # PR check: new variables missing from .env.example
envsift drift --vercel             # variables that your hosting platform lacks, per environment
envsift exposed --ai               # which secrets your AI chats have already seen
envsift guard install              # git hooks that keep secrets out of commits and pushes
envsift panic                      # an env file was committed: what to rotate, how to remove it
```

Every command takes `--json`, `--quiet`, `--verbose`, `--no-color` and `-C <dir>`. Exit code 0
means success, 1 means the command found problems, 2 is a usage error and 3 a runtime error.

- [Command reference](./docs/cli.md)
- [AI agents: exec, mask and MCP](./docs/agents.md)
- [GitHub Action](./docs/github-action.md)

## Web tools

The site groups its tools like this. Everything runs in the tab; crypto pages encrypt and
decrypt in the browser and keep payloads in the URL fragment, which browsers never send to a
server.

**Check and clean**

- [ENV Compare](https://envsift.damnlabs.com/compare): find missing or changed variables across
  files.
- [.env.example Generator](https://envsift.damnlabs.com/example): strip values, also from
  comments, and create a safe template.
- [ENV Validator](https://envsift.damnlabs.com/score): errors, leaked and weak secrets and
  duplicates, with a score and a card or badge to share.
- [Merge & Clean](https://envsift.damnlabs.com/merge): add new variables to your file without
  losing its comments, or merge into a sorted result.
- [ENV Formatter](https://envsift.damnlabs.com/format): normalize quotes and duplicates, and
  sort if you like. Comments stay with their variables.
- [Format Converter](https://envsift.damnlabs.com/convert): ENV or JSON to JSON, shell
  exports, ENV or Docker Compose.
- [Why](https://envsift.damnlabs.com/why): find out why a variable is undefined.
- [Report](https://envsift.damnlabs.com/report): open a report from `envsift report`.

**Share**

- [Send](https://envsift.damnlabs.com/send): encrypt an env file to GitHub users and share a
  link. Recipients open it on [/o](https://envsift.damnlabs.com/o) with their SSH key, or with
  `envsift open`.
- [Request](https://envsift.damnlabs.com/request): ask a teammate for the values you are
  missing; their answers are encrypted to you.

**CLI**: [install and command reference](https://envsift.damnlabs.com/cli), and
[using it with AI agents](https://envsift.damnlabs.com/agents).

Compatible browser agents can call eight read-only WebMCP tools (compare, validate, format,
generate an example, merge, convert, score and explain) that use the same local code as the
pages.

## Privacy and telemetry

- The website uses PostHog in cookieless mode (no analytics identifier in cookies or browser
  storage, Do Not Track respected, URLs stripped of query strings and fragments, only
  allowlisted event properties with bucketed counts) and Cloudflare Web Analytics (page views
  and load times; no cookies or browser storage; Cloudflare derives country from IP).
- The CLI sends one anonymous event per command (command name, result, error code, duration
  bucket, version, OS, architecture, CI). Turn it off with `envsift telemetry disable`,
  `ENVSIFT_TELEMETRY=0` or `DO_NOT_TRACK=1`.
- Neither ever sends env names, values, file names or error messages.

The exact events and properties are in [docs/telemetry.md](./docs/telemetry.md).

## Repository layout

| Path                           | Contents                                                   |
| ------------------------------ | ---------------------------------------------------------- |
| `apps/web`                     | `@envsift/web`, the TanStack Start website                 |
| `apps/e2e`                     | `@envsift/e2e`, Playwright tests against the built website |
| `packages/core`                | `@envsift/core`, the TypeScript ENV engine                 |
| `packages/rules`               | Secret, framework and known-variable rules (TS and Rust)   |
| `packages/crypto`              | Browser age and SSH encryption, link codec                 |
| `packages/report-ui`           | Report viewer, also built as the page the CLI embeds       |
| `packages/trace-node`          | Node.js hook used by `envsift trace`                       |
| `packages/trace-python`        | Python hook used by `envsift trace`                        |
| `packages/npm`                 | npm launcher and per-platform binary packages              |
| `crates/envsift-core`          | Rust parser, rules, scanner, scrubber and report model     |
| `crates/envsift-crypto`        | Rust encryption, signing and team mode                     |
| `crates/envsift-proxy`         | Local proxy that puts the real key in place of a fake one  |
| `crates/envsift-cli`           | The `envsift` binary                                       |
| `crates/envsift-trace-preload` | Linux `LD_PRELOAD` shim for tracing native programs        |
| `tooling/typescript-config`    | Shared `tsconfig` presets                                  |
| `fixtures`                     | Test data shared by both languages (fake secrets only)     |
| `action.yml`                   | The EnvSift check GitHub Action                            |

Turborepo runs the JavaScript tasks and Vite+ provides formatting (`vp fmt`, oxfmt), linting
(`vp lint`, oxlint) and tests (`vp test`). Cargo drives the Rust workspace.

## Development

All checks run in GitHub Actions on every pull request; you do not need any toolchain locally
to contribute. Open a pull request and read the **CI** workflow:

| Job                          | What it checks                                             |
| ---------------------------- | ---------------------------------------------------------- |
| Changes                      | Which parts changed, so unrelated jobs are skipped         |
| Lockfiles                    | `pnpm-lock.yaml` and `Cargo.lock` are up to date           |
| JS checks                    | Formatting, lint, type checks, unit and integration tests  |
| Website end-to-end           | Playwright against the built site                          |
| Rust lint                    | `cargo fmt`, `clippy -D warnings`, `cargo deny`            |
| Rust tests (os)              | `cargo nextest` on Linux, macOS and Windows                |
| Rust system tests            | The binary against real `git`, `age`, `node` and `python3` |
| Coverage (report only)       | `cargo llvm-cov` report, never blocks                      |
| Security and repository lint | gitleaks, actionlint, shellcheck                           |
| Conventional commits         | Commit messages and the PR title                           |
| CI OK                        | Passes when every job above passed or was skipped          |

**CI OK** sums up the others. When it fails, open the first failed job above it. When
formatting fails, the job uploads the fix as a patch artifact (`format-js` or `format-rust`)
that you can download and apply with `git apply`.

Other workflows: **Distribution** tests the install scripts and the npm launcher,
**Performance** reports Lighthouse scores and CLI benchmarks without blocking, and **Release**
builds tagged versions (see [docs/releasing.md](./docs/releasing.md)).

If you do want to run things locally (Node.js 24, pnpm, [Vite+](https://viteplus.dev) and
stable Rust):

```sh
vp install
cp apps/web/.env.example apps/web/.env.local
vp run dev                      # website at http://localhost:3000
cargo run -p envsift-cli -- --help
```

Analytics is off unless `VITE_POSTHOG_KEY` is set. Commit messages follow
[Conventional Commits](https://www.conventionalcommits.org). Active development happens on
`dev`; `main` is the release branch.

## License

EnvSift is open-source software licensed under the [Apache License 2.0](./LICENSE). It is a
[Damn Labs](https://damnlabs.com) product by [Pixelact Studio](https://pixelactstudio.com).
