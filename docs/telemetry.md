# Telemetry

EnvSift measures which commands and tools people use so we know what to improve. Both the CLI
and the website send anonymous, allowlisted events to PostHog through our own host,
`https://e.damnlabs.com`. Neither ever sends env names, values, keys, file names, paths,
usernames, copied text or error messages.

The code is the source of truth: `crates/envsift-cli/src/telemetry.rs` for the CLI and
`apps/web/src/lib/analytics.ts` for the website.

## CLI

### What is sent

One event per command run, after the command finishes:

| Field                     | Example               | Notes                                       |
| ------------------------- | --------------------- | ------------------------------------------- |
| `event`                   | `cli command`         | Always this name.                           |
| `distinct_id`             | a random UUID v4      | The install id, see below.                  |
| `command`                 | `key publish`         | The command name only, never its arguments. |
| `result`                  | `success` or `error`  |                                             |
| `error_kind`              | `usage`, `io`, `null` | A fixed error code, never the message.      |
| `duration_ms_bucket`      | `<1s`                 | One of `<100`, `<1s`, `<10s`, `10s+`.       |
| `version`                 | `0.2.0`               | envsift version.                            |
| `os`                      | `linux`               | `linux`, `macos` or `windows`.              |
| `arch`                    | `x86_64`              | CPU architecture.                           |
| `ci`                      | `false`               | Whether the `CI` variable is set.           |
| `$lib`                    | `envsift-cli`         |                                             |
| `$process_person_profile` | `false`               | PostHog creates no person profile.          |

A command that exits with "found problems" (exit code 1) counts as `success`; only errors
(exit codes 2 and 3) are `error`. Usage errors that clap rejects before a command starts
(unknown flags, missing arguments) send nothing.

The request is a `POST` to `https://e.damnlabs.com/batch/` with the public project key. It runs
on a background thread with a 1.5 second timeout. At exit envsift waits at most 300 ms for it
and ignores every failure, so telemetry never slows a command down noticeably or breaks it.

### Install id

The first time telemetry is on, envsift writes `telemetry.json` to its config directory
(`~/.config/envsift` on Linux, the platform's config folder elsewhere, or
`ENVSIFT_CONFIG_DIR`) with a random UUID and prints this notice once on stderr:

```text
envsift sends anonymous usage stats (command name, result, duration, OS). Never env names or
values. Turn it off with `envsift telemetry disable` or ENVSIFT_TELEMETRY=0.
```

The id is not derived from anything on your machine. Delete the file to get a new one (this
also resets a saved `disable`).

### Opting out

Any one of these turns CLI telemetry off:

| How                         | Notes                                                                   |
| --------------------------- | ----------------------------------------------------------------------- |
| `envsift telemetry disable` | Saved in `telemetry.json`. `envsift telemetry enable` turns it back on. |
| `ENVSIFT_TELEMETRY=0`       | Also `false`, `off` or `no`. Wins over the saved setting.               |
| `DO_NOT_TRACK=1`            | Any non-empty value except `0`, `false`, `off` and `no`.                |
| A build without a key       | Builds made with an empty `ENVSIFT_TELEMETRY_KEY` never send anything.  |

`envsift telemetry status` shows whether telemetry is on and why (`--json` adds the install id
and the settings file path). When telemetry is off, envsift sends nothing, not even an opt-out
event.

Release builds compile in the public project key and host (`ENVSIFT_POSTHOG_KEY`,
`ENVSIFT_POSTHOG_HOST`). Builds from source use the same defaults; set
`ENVSIFT_TELEMETRY_KEY=` (empty) at build time for a binary that never sends anything. CI sets
`ENVSIFT_TELEMETRY=0`, and the tests use an injected transport that never touches the network.

## Website

### Cookieless mode

The site loads PostHog only when the build has a project key, and runs it with:

- `cookieless_mode: "always"`: no analytics identifier in cookies, `localStorage` or
  `sessionStorage`. PostHog hashes the IP address and user agent with a daily salt on its
  servers, then drops both, so a visitor cannot be recognized across days. The PostHog project
  must have cookieless mode turned on, or it discards every event.
- `person_profiles: "never"`, session recording, surveys, feature flags, exception capture,
  dead-click and rage-click capture all off.
- `respect_dnt: true`: browsers with the Do Not Track setting enabled send nothing.
- GeoIP enrichment disabled.
- Addresses reduced to origin and path wherever they appear, including web vital measurements
  and heatmap data: no query string and no `#` fragment (where `/o` links keep their encrypted
  payload).
- Text masking on, copied text never captured.

The only thing EnvSift itself stores in your browser is the selected theme.

### Events

A `before_send` filter drops every event that is not listed here and every property that is not
allowlisted for it.

| Event                    | Properties                                                                  |
| ------------------------ | --------------------------------------------------------------------------- |
| `tool opened`            | `tool`                                                                      |
| `input added`            | `tool`, `source` (paste, file, drop), `file_count` (1, 2, 3+)               |
| `tool completed`         | `tool`, `variable_count` (bucket), `result`                                 |
| `output copied`          | `tool`                                                                      |
| `output downloaded`      | `tool`                                                                      |
| `tool error`             | `tool`, `error_code` (fixed code)                                           |
| `webmcp tool called`     | `tool` (WebMCP tool name), `result`, `input_size` (bucket)                  |
| `recipient added`        | `tool`, `result` (found, no_keys, not_found, failure), `key_count` (bucket) |
| `payload encrypted`      | `tool`, `recipient_count` (bucket), `variable_count` (bucket)               |
| `payload opened`         | `tool`, `result`, `key_type`, `signature` (valid, invalid, unsigned)        |
| `request created`        | `tool`, `variable_count` (bucket)                                           |
| `install command copied` | `method` (curl, powershell, npm, cargo)                                     |
| `score computed`         | `grade` (A to F), `variable_count` (bucket), `has_example`                  |
| `score shared`           | `method` (download, clipboard_image, badge)                                 |
| `why diagnosed`          | `stack`, `diagnosis`, `side`, `when` (fixed choices)                        |

Buckets: counts are `0`, `1`, `2-10`, `11-50`, `51-100`, `101+` for variables and `0`, `1`, `2`,
`3+` for recipients and keys. Input sizes are `empty`, `small` (up to 1,000 characters),
`medium` (up to 10,000) and `large`.

`tool` is one of `compare`, `example`, `merge`, `format`, `convert`, `score`, `why`,
`send`, `open`, `request` or `report`. Error codes are `invalid_input`,
`file_read_failed`, `copy_failed`, `lookup_failed`, `encrypt_failed`, `decrypt_failed` and
`invalid_link`.

PostHog's automatic events are kept, each with its own list: `$pageview` and `$pageleave` (the
previous page's path, time on it and scroll depth), `$web_vitals` (name, value and rating of
each measurement, not the browser's performance entries) and heatmap coordinates
(`$$heatmap`). Clicks are captured only on links and buttons explicitly marked with
`data-ph-capture`, with the properties `action`, `destination`, `location` and `tool`.

Every kept event also carries the route, the kind of page (home, tool, guide, ...) and these
context properties: session, window and pageview ids, cleaned URL, path, host, browser and
version, OS and version, user agent, device type, viewport and screen size, browser language
prefix, cleaned referrer and referring domain, and the PostHog library and version.

### Cloudflare Web Analytics

Cloudflare Pages injects `static.cloudflareinsights.com/beacon.min.js` into every page at
the CDN edge, independently of EnvSift's own analytics. It sends to Cloudflare:

- Page address (without query string or fragment), page load time, and browser/OS name and
  version.
- The visitor's IP address, from which Cloudflare derives the country.

No cookies, `localStorage`, or `sessionStorage` are written. Cloudflare Web Analytics does
not respect the Do Not Track setting.

### Opting out

- Block `e.damnlabs.com` to suppress PostHog. PostHog also respects the Do Not Track setting.
- Block `static.cloudflareinsights.com` to suppress Cloudflare Web Analytics.
- Self-hosted or local builds send nothing unless `VITE_POSTHOG_KEY` is set, and are not
  served through Cloudflare Pages.

## Where data goes

Both the CLI and the website send to `https://e.damnlabs.com`, a reverse proxy in front of the
EnvSift PostHog project. How long events are kept follows that project's PostHog data retention
settings. Events hold no personal data, so there is nothing to tie them back to you.
