# Performance

How EnvSift's CLI and website are measured, what the numbers were before the performance
audit, and what changed.

## Method

All numbers come from the `Performance` workflow (`.github/workflows/perf.yml`) on GitHub-hosted
`ubuntu-latest` runners. Nothing is measured on a laptop.

- **Website.** Lighthouse CI 0.16 runs 3 times per page against the prerendered build served by
  `vp preview` (mobile emulation, simulated throttling, analytics off). The job summary shows
  the representative run per page; the full reports are in the `lighthouse-reports` artifact.
- **CLI, end to end.** `scripts/perf/cli-bench.sh` times the release binary with hyperfine:
  `envsift --version` (startup), and `scan`, `report --json-file` and `why` on a generated
  project of 3,000 source files (`scripts/perf/generate-scan-fixture.sh`), the pre-commit
  hook with 5 and with 500 staged files in a repository of 3,000
  (`scripts/perf/generate-hook-fixture.sh`), and `exec -- true` there without a key to fake and
  with one. Telemetry is off.
- **CLI, hot paths.** Criterion benches in `crates/envsift-core/benches/`: `scan` (scanner,
  report builder and parser over 5,000 files) and `scrub` (the `exec`/`mask` output scrubber, in
  MiB/s). They run in the same job; `scripts/perf/criterion-summary.sh` writes the table.

Runner noise is a few percent. Treat differences below 5% as noise.

## Baseline

Perf run `48182317848` on `feat/ops-setup` (PR #22), December 2026.

### Website (Lighthouse, mobile)

| Page | Performance | LCP | TBT | CLS | JS (transfer) | Total weight |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `/` | 100 | 1.06 s | 2 ms | 0 | 187 KB | 310 KB |
| `/compare` | 100 | 1.06 s | 7 ms | 0.017 | 203 KB | 311 KB |
| `/example` | 100 | 1.06 s | 0 ms | 0 | 201 KB | 306 KB |
| `/validator` | 100 | 0.91 s | 0 ms | 0 | 200 KB | 302 KB |
| `/merge` | 92 | 1.06 s | 3 ms | 0.185 | 202 KB | 313 KB |
| `/format` | 100 | 1.06 s | 1 ms | 0 | 201 KB | 309 KB |
| `/convert` | 100 | 1.06 s | 2 ms | 0 | 201 KB | 308 KB |

The newer pages (`/score`, `/why`, `/send`, `/report`, `/cli`) were not measured yet.

Findings:

- The entry chunk (`index-*.js`) was 499 KB raw, 159 KB gzip, on every page, so most of each
  page's JavaScript. The root layout rendered `WebMcp`, which imported the whole env engine
  (`@envsift/core`), the secret rules JSON and the `why` data statically. Every page paid for
  them, including the home page, and compiled every secret rule pattern at startup even when no
  browser agent was present.
- `/merge` lost 8 points to layout shift (CLS 0.185). On a phone-width screen the toolbar above
  the editors wraps differently once Inter replaces the fallback font, which pushes the
  editors down. The font file was only discovered after the stylesheet was parsed.
- Already fine: routes are code split by the TanStack router plugin; age/SSH crypto (203 KB raw)
  and the report sample load with `import()`; PostHog loads with `import()` after hydration, in
  its own chunk, and not at all without a project key; hashed assets under `/assets/*` are served
  `immutable` by `public/_headers`.

### CLI

| Measurement | Result |
| --- | ---: |
| `envsift --version` (startup) | 1.2 ms ± 0.1 |
| `envsift scan`, 3,000 files | 27.5 ms ± 0.5 |
| Release build time (cold cache) | 38 s |

Findings:

- Startup is dominated by process creation; clap parses once and nothing initializes eagerly.
  Telemetry runs after the command on a background thread with a 1.5 s request timeout, and the
  process waits at most 300 ms for it at exit. It never blocks the command itself.
- The scanner compiles its patterns once (`LazyLock`), walks in parallel with `ignore`, skips
  files over 1 MiB and reads each file once. The secret rules run a keyword prefilter (one
  `RegexSet` over the rules' literal keywords), so only rules whose keywords occur are run.
- Report building looked up each variable's usages and values with a linear search per name.
  `Document::unique_entries` called `get` per key, which is also a linear search. Both are
  quadratic: harmless on small projects, visible on monorepos with thousands of usages.
- The `exec`/`mask` output pumps read 8 KiB at a time, so a busy child process needed up to 8
  read and write calls per 64 KiB pipe refill.
- Criterion benches existed for the scanner and the parser but no workflow ran them. The
  scrubber and the report builder had none.

## Changes

| Area | Change | Why |
| --- | --- | --- |
| Web | `WebMcp` loads its tools with `import()` only when `document.modelContext` exists | Removes the env engine, secret rules and why data from the entry chunk of every page |
| Web | `DEFAULT_SECRET_RULES` is built with a `/* @__PURE__ */` call and `@envsift/core` declares `"sideEffects": false` | Pages that import the engine but not the rules (compare, merge, format, ...) drop the rules JSON and the pattern compilation |
| Web | Preload the Latin Inter woff2 and add an `Inter Fallback` face (local Arial or Liberation Sans with Inter's metrics) | The font arrives with the stylesheet, and when it swaps in the text keeps its size, so lines do not rewrap |
| Web | Lighthouse also measures `/score`, `/why`, `/send`, `/report` and `/cli`; the summary adds LCP, TBT, CLS and JS bytes | The newer pages are covered, and regressions show up per metric |
| Core | `Document::unique_entries` and the report's variable table index by name once | Linear instead of quadratic in entries and usages |
| CLI | Output pump buffer 8 KiB to 64 KiB | One read and one write per pipe refill on Linux |
| CLI | Release profile: `lto = "fat"`, `codegen-units = 1`, `opt-level = 3`, `strip = true`; `panic` stays `unwind` | Whole-program optimization for a smaller, faster binary; build time only matters for releases. Unwinding keeps a panic on a background thread (telemetry, output pumps) from aborting the command |
| CI | The perf job runs the criterion benches; new benches for the scrubber (MiB/s, whole input and 64 KiB chunks) and for building a report over 5,000 files | Hot paths without a measurement now have one |

Not changed, on purpose:

- PostHog already loads after hydration in its own chunk. Delaying it further (idle callback)
  would drop events tracked before it loads.
- `envsift trace` writes one line per `getenv` with a single `write(2)` and no buffering, so no
  read is lost when the traced program crashes or calls `exec`. The cost per read is one
  syscall.
- The scanner already sits at about 9 µs per file end to end; its regexes rely on the `regex`
  crate's own literal prefilters.

## Results

From Performance run `48190313085` on this pull request (head `ee61206`). Lighthouse
values are the median of three mobile runs per page.

### Website

| Page         | Perf |    LCP |   TBT | CLS | JS transfer |  Total |
| ------------ | ---: | -----: | ----: | --: | ----------: | -----: |
| `/`          |  100 | 1.06 s | 14 ms |   0 |      171 KB | 294 KB |
| `/compare`   |  100 | 1.06 s | 18 ms |   0 |      190 KB | 298 KB |
| `/example`   |  100 | 1.06 s |  6 ms |   0 |      188 KB | 294 KB |
| `/validator` |  100 | 0.91 s |  3 ms |   0 |      187 KB | 289 KB |
| `/merge`     |  100 | 1.06 s |  8 ms |   0 |      188 KB | 300 KB |
| `/format`    |  100 | 1.06 s | 12 ms |   0 |      188 KB | 297 KB |
| `/convert`   |  100 | 1.06 s |  4 ms |   0 |      188 KB | 295 KB |
| `/score`     |  100 | 1.06 s |  7 ms |   0 |      199 KB | 305 KB |
| `/why`       |  100 | 0.91 s |  2 ms |   0 |      191 KB | 291 KB |
| `/send`      |  100 | 1.06 s |  4 ms |   0 |      192 KB | 299 KB |
| `/report`    |  100 | 1.06 s | 20 ms |   0 |      179 KB | 272 KB |
| `/cli`       |  100 | 1.06 s | 25 ms |   0 |      172 KB | 288 KB |

- `/merge` went from 92 to 100: its layout shift dropped from 0.185 to 0 with the font
  preload and the metric-matched fallback.
- Every page now transfers about 13–16 KB less JavaScript (for example `/` 187 KB to
  171 KB), because the WebMCP tools no longer ship in the entry chunk.

### CLI

| Command                       | Before          | After           |
| ----------------------------- | --------------: | --------------: |
| `envsift --version`           | 1.2 ms ± 0.1    | 1.4 ms ± 0.0    |
| `envsift scan` (3,000 files)  | 27.5 ms ± 0.5   | 31.3 ms ± 0.7   |
| `envsift report --json-file`  | not measured    | 45.8 ms ± 0.7   |
| `envsift why SERVICE_VAR_1`   | not measured    | 40.2 ms ± 0.9   |

The before and after CLI numbers come from two separate runs on shared GitHub runners,
whose hardware can differ, so they are not directly comparable. This audit claims no CLI
speed-up from them. The criterion benches below are the baseline for future runs:

| Bench                                   |     Time | Throughput |
| --------------------------------------- | -------: | ---------: |
| `scanner/scan 5k files`                 | 30.07 ms |            |
| `scanner/report 5k files`               | 39.23 ms |            |
| `parse 1k entries`                      | 430.5 µs |            |
| `scrubber/scrub 4 MiB at once`          | 13.71 ms |  292 MiB/s |
| `scrubber/scrub 4 MiB in 64 KiB chunks` | 11.50 ms |  348 MiB/s |
| `build a scrubber for 50 variables`     | 617.7 µs |            |

### Pre-commit hook

`guard run pre-commit` in a repository of 3,000 files, 20 runs each. Before is Performance run
`51129491045`, when the hook started `git` for every staged file. After is run `51129660381`,
with one `git diff` and one `git cat-file` for the whole commit.

| Staged files |        Before |         After |
| -----------: | ------------: | ------------: |
|            5 | 35.2 ms ± 0.8 | 22.5 ms ± 0.5 |
|          500 |  1278 ms ± 13 |    112 ms ± 2 |
