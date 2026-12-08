<div align="center">
  <img src="./apps/web/public/envsift-mark.svg" alt="EnvSift" width="56" height="56" />
  <h1>EnvSift</h1>
  <p>Private, client-side tools for working with environment variables.</p>
</div>

EnvSift helps developers compare, inspect, format, merge, redact, and convert
`.env` files without sending their contents to a server. Pasted values and
local files are processed in the browser.

## Tools

| Tool                     | Purpose                                                                                       |
| ------------------------ | --------------------------------------------------------------------------------------------- |
| ENV Compare              | Find missing or changed variables across two or more files.                                   |
| `.env.example` Generator | Remove values and create a safe template.                                                     |
| ENV Validator            | Detect invalid lines, duplicate keys, empty values, missing references, and risky whitespace. |
| Merge & Clean            | Merge two files with automatic or manual conflict resolution.                                 |
| ENV Formatter            | Normalize quotes and ordering while optionally preserving comments.                           |
| Format Converter         | Convert ENV or flat JSON to ENV, JSON, shell exports, or Docker Compose syntax.               |

## Getting started

Requirements: Node.js 24 with [Vite+](https://viteplus.dev) (`vp`) and pnpm. Rust stable for the
CLI.

```bash
git clone https://github.com/pixelactstudio/envsift.git
cd envsift
vp install
cp apps/web/.env.example apps/web/.env.local
vp run dev
```

The development server runs at [http://localhost:3000](http://localhost:3000).
Analytics is disabled unless `VITE_POSTHOG_KEY` is set. The host is optional and
defaults to PostHog US Cloud:

```bash
VITE_POSTHOG_KEY=phc_your_project_key
VITE_POSTHOG_HOST=https://us.i.posthog.com
```

Enable **Cookieless server hash mode** in PostHog under **Project settings →
Web analytics**. EnvSift then records privacy-filtered tool events, pageviews,
page leaves, Web Vitals, heatmaps, WebMCP outcomes, and clicks on explicitly
annotated navigation controls without storing analytics identifiers in browser
storage. Session replay, surveys, person profiles, exception capture, GeoIP
enrichment, raw user agents, URL query strings, and URL fragments remain
disabled or removed. ENV contents, keys, values, filenames, copied text, tool
arguments, tool results, and raw error messages are never included.

Cookieless visitors receive a server-generated daily identifier, so weekly and
monthly unique-user or retention measurements are not reliable.

Compatible browser agents can progressively discover six WebMCP tools that
reuse the same local ENV parser and transformers as the visible interface.
Unsupported browsers ignore this integration. Any content a user supplies to a
browser agent is also subject to that agent provider's privacy terms.

## Repository layout

| Path                         | Contents                                                     |
| ---------------------------- | ------------------------------------------------------------ |
| `apps/web`                   | `@envsift/web`, the TanStack Start website                   |
| `apps/e2e`                   | `@envsift/e2e`, Playwright tests against the built website   |
| `packages/core`              | `@envsift/core`, the TypeScript ENV engine                   |
| `packages/rules`             | `@envsift/rules`, JSON data shared by TypeScript and Rust    |
| `tooling/typescript-config`  | Shared `tsconfig` presets                                    |
| `crates/envsift-core`        | Rust parser, rules, scanner and report model                 |
| `crates/envsift-crypto`      | Rust encryption, signing and team mode                       |
| `crates/envsift-cli`         | The `envsift` command line tool                              |
| `fixtures`                   | Test data shared by both languages (fake secrets only)       |

Turborepo runs the JavaScript tasks and Vite+ provides formatting (`vp fmt`), linting
(`vp lint`) and tests (`vp test`). Cargo drives the Rust workspace.

## Checks

Every check runs in GitHub Actions on each pull request, so you do not need to run anything
locally. If you want to:

| Command                                            | Purpose                                 |
| -------------------------------------------------- | --------------------------------------- |
| `vp fmt . --check` / `vp fmt . --write`            | Check or fix formatting                 |
| `vp lint . --deny-warnings`                        | Lint                                    |
| `vp exec turbo run check-types`                    | Type-check every workspace              |
| `vp exec turbo run test:unit test:integration`     | Unit and integration tests              |
| `vp exec turbo run test:e2e --filter=@envsift/e2e` | Playwright tests (builds the site first) |
| `vp run build`                                     | Build the site into `dist/client`       |
| `cargo fmt --all --check`                          | Check Rust formatting                   |
| `cargo clippy --workspace --all-targets`           | Lint Rust                               |
| `cargo nextest run --workspace`                    | Rust tests                              |
| `cargo deny check`                                 | Rust dependency licenses and advisories |

Commit messages follow [Conventional Commits](https://www.conventionalcommits.org) and are
checked in CI:

```text
feat: add a new ENV helper
fix: preserve multiline values
chore: update dependencies
```

## CLI telemetry

The `envsift` CLI sends one anonymous event per command: the command name, success or error
code, a duration bucket, version, OS, architecture and whether it runs in CI. It never sends
env names, values, file paths or error messages. Turn it off with any of:

```bash
envsift telemetry disable
export ENVSIFT_TELEMETRY=0
export DO_NOT_TRACK=1
```

## Stack

- TanStack Start with statically prerendered routes
- React and TypeScript
- Tailwind CSS and shadcn/ui components built on Base UI
- Turborepo, pnpm workspaces and Vite+ (oxfmt, oxlint, Vitest), Playwright
- Rust (clap) for the `envsift` CLI

Active development happens on `dev`; `main` is the release branch.

EnvSift is available at [envsift.damnlabs.com](https://envsift.damnlabs.com). It is
a [Damn Labs](https://damnlabs.com) product by
[Pixelact Studio](https://pixelactstudio.com).

## License

EnvSift is open-source software licensed under the
[Apache License 2.0](./LICENSE).
