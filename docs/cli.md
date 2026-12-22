# envsift command reference

`envsift` is a local CLI for env files. It reads your project and your machine, and sends
nothing anywhere unless a command says so below. Install it with the snippet in the
[README](../README.md#install). `envsift <command> --help` prints the same flags as this page.

- [Global flags and exit codes](#global-flags-and-exit-codes)
- [Env files](#env-files)
- [Understand](#understand): `scan`, `why`, `report`
- [Share](#share): `send`, `open`, `key`
- [Team](#team): `team`, `run`
- [AI agents](#ai-agents): `agent`, `exec`, `mcp`, `mask`
- [Runtime](#runtime): `trace`
- [Protect this machine and repository](#protect-this-machine-and-repository): `exposed`,
  `guard`, `panic`
- [Set up and check](#set-up-and-check): `setup`, `drift`, `check`, `chaos`
- [Utilities](#utilities): `telemetry`, `completions`
- [Environment variables](#environment-variables)

## Global flags and exit codes

These flags work with every command, before or after the command name:

| Flag              | Effect                                                       |
| ----------------- | ------------------------------------------------------------ |
| `--json`          | Print one JSON document on stdout instead of text.           |
| `--no-color`      | Disable colors. `NO_COLOR` is respected too.                 |
| `-q`, `--quiet`   | Only print errors.                                           |
| `--verbose`       | Print extra detail to stderr. Cannot be used with `--quiet`. |
| `-C <DIR>`        | Run as if envsift was started in `DIR` (the project root).   |
| `-h`, `--help`    | Print help.                                                  |
| `-V`, `--version` | Print the version.                                           |

Data goes to stdout and messages (warnings, hints, errors) go to stderr, so `--json` output can
be piped safely. Piped output is never shortened; in a terminal tables fit its width.

With `--json` an error is a JSON document too, next to the message on stderr:

```json
{
  "error": {
    "exitCode": 2,
    "kind": "usage",
    "message": "`envsift scan` has no option `--detials`",
    "next": "did you mean `--details`?",
    "usage": "envsift scan [OPTIONS]",
    "why": null
  }
}
```

`kind` is stable, so scripts can rely on it. `why`, `next` and `usage` are `null` when there is
nothing to add.

Names and paths from a repository are shown with control and invisible characters escaped, for
example `\u{1b}`.

| Code  | Meaning                                                                         |
| ----- | ------------------------------------------------------------------------------- |
| 0     | Success.                                                                        |
| 1     | The command ran and found problems (a failed check, drift, a blocked commit).   |
| 2     | Usage error: bad flags or arguments, or a project the command cannot work with. |
| 3     | Runtime error: I/O, network, decryption, a refused agent run.                   |
| other | `run`, `exec`, `mask` and `trace` exit with the code of the command they ran.   |

Apart from `envsift open`, which prints what you decrypt, commands never print values in full.
Where one shows a value it is masked, for example `sk_t••••abc`.

## Env files

These files count as env files, up to eight folders below the root:

- `.env` and `.env.<name>`
- `<name>.env`, for example `docker.env`
- `.dev.vars` and `.dev.vars.<name>` (Cloudflare Workers)
- `.env-<environment>`, for example `.env-production` or `.env_local`

A name that ends in `example`, `sample`, `template`, `dist`, `defaults` or `schema` is a template,
also after another name, with `-` or `_`, or without the first dot: `.env.staging.example`,
`.env-template`, `env.example`. Links count when they lead to a file in the same
repository. Dependency and build folders, and encrypted copies such as `.env.age`, are skipped.

Values are read the way dotenv reads them, which most apps use to load their files:

- Quotes are `"`, `'` or backticks. A quoted value can have several lines. Only a comment may
  follow the closing quote.
- Without quotes, the value ends at the first `#`: `KEY=abc#def` is `abc`. Docker Compose and shells
  keep `abc#def`, so EnvSift warns about it. Put such values in quotes.
- In double quotes, `\n` and `\r` are line breaks. Other backslashes stay as they are, so `\"`
  keeps its backslash.
- `export KEY=value` and `KEY: value` work too.
- When a name is set twice, the last line wins.

A value no env file can hold, such as one with all three kinds of quotes, a line break and a `#`,
is refused instead of written wrongly.

## Understand

### `envsift scan`

```text
envsift scan [--details]
```

Lists every env var mention in code and config: JS/TS (`process.env`, `import.meta.env`,
`Bun.env`, `Deno.env`, t3-env and schemas such as `z.object({ ... }).parse(process.env)`), Python
with pydantic settings, Go, Rust, Ruby, PHP, Java/Kotlin, C#, Elixir, shell, Dockerfiles, Compose
files, GitHub Actions workflows and actions, `wrangler.toml`, `wrangler.jsonc`, `fly.toml`,
Kubernetes manifests, `netlify.toml` and `vercel.json`. Names in comments do not count, nor do
variables that a shell script sets itself. In JS/TS a name with a public prefix such as
`NEXT_PUBLIC_` always runs on the client. The walk respects `.gitignore` and skips
dependency and build folders. Each variable is shown with where it runs (client, server, build,
config), its number of uses and where it is first seen. In terminals with link support a click on
a location opens the file.

| Flag        | Effect                                                    |
| ----------- | --------------------------------------------------------- |
| `--details` | List every usage under its variable instead of the table. |

Exit codes: 0, or 2 when the root is not a directory.

`--json`: `{ filesScanned, variables: [{ name, contexts, usages: [{ file, line, language,
context, ... }] }] }`.

```sh
envsift scan --details
```

### `envsift why`

```text
envsift why <VAR> [--mode <MODE>]
```

Explains where a variable's value comes from, or why it is undefined. It detects the framework
(Next.js, Nuxt, Vite and its relatives, Expo, NestJS, Node with dotenv, Bun, Cloudflare Workers,
Docker Compose, Laravel, Symfony, Rails, Django, Flask, FastAPI and more, or generic), walks its env file load order and shows which file wins, which
files are overridden, skipped or missing, whether the shell overrides them, where the code reads
the variable (client or server), public prefix rules such as `NEXT_PUBLIC_` and `VITE_`, restart or
rebuild hints, and spelling suggestions for names that do not exist. Values are only shown masked.

| Flag            | Effect                                                                                                    |
| --------------- | --------------------------------------------------------------------------------------------------------- |
| `--mode <MODE>` | Mode that picks the env files, such as `production` or `test`. Default: the framework's development mode. |

Exit codes: 0 when the variable is defined, 1 when it is not.

`--json`: `{ variable, framework, mode, defined, source, shell, files: [{ file, status, reason,
line, masked, shape }], usages, publicPrefix, secretLike, hints, suggestions, known }`. `status`
is one of `wins`, `overridden`, `unset`, `missing`, `skipped`, `not-loaded`.

```sh
envsift why NEXT_PUBLIC_API_URL --mode production
```

### `envsift report`

```text
envsift report [--html <FILE>] [--json-file <FILE>] [--no-open] [--port <N>] [--machine]
               [--trace <FILE>]
```

Builds a report of the project's env setup and opens it in your browser: env files, variables
per file, usages, findings (missing from `.env.example`, unused, secrets with a public prefix,
the same secret in several environments, weak values, expiring keys, committed env files, live
keys in development and more) and a score from 0 to 100 with a grade. The report holds names,
value shapes and salted fingerprints, never values.

By default it serves the report on `127.0.0.1` (random port) until you press Ctrl-C. With
`--html` or `--json-file` it writes the file instead and does not start a server.

| Flag                 | Effect                                                   |
| -------------------- | -------------------------------------------------------- |
| `--html <FILE>`      | Write a self-contained HTML report.                      |
| `--json-file <FILE>` | Write the report JSON.                                   |
| `--no-open`          | Serve without opening a browser.                         |
| `--port <N>`         | Port for the local server.                               |
| `--machine`          | Include secrets exposed on this machine (see `exposed`). |
| `--trace <FILE>`     | Merge a runtime trace recorded with `envsift trace`.     |

Exit codes: 0, 2 for a bad project root, 3 when a file cannot be written or the server cannot
start.

`--json`: prints the full report (schema in `packages/rules/report.schema.json`) and exits
without serving. A JSON file you write with `--json-file` can be opened on
[envsift.damnlabs.com/report](https://envsift.damnlabs.com/report).

```sh
envsift report --html envsift-report.html
```

## Share

### `envsift send`

```text
envsift send [FILE|-] --to <USER>... [--only <NAME>...] [--except <NAME>...] [--expires <TIME>]
             [--note <TEXT>] [--sign] [-i <FILE>] [--out <FILE>] [--print-link] [--from <USER>] [-y]
```

Encrypts an env file (default `.env`, or stdin with `-`) to GitHub users. Recipient keys are
the `ssh-ed25519` and `ssh-rsa` keys on their GitHub profile, plus an age key from a public gist
file named `envsift.pub` (see `key`). The output is a link whose payload sits after the `#`, which
browsers never send to a server; `--out` writes a `.envsift` file instead, or a raw age file when
the name ends in `.age` (`age -d -i ~/.ssh/id_ed25519` can open it).

Before it encrypts, envsift shows the names of the variables that go out and the fingerprint of
every key that can open them. It warns about keys that work on live data and about secrets in
comments. In a terminal it asks whether to send all variables, some of them, or nothing.

This command talks to the GitHub API to fetch public keys. The plaintext never leaves your
machine.

| Flag                      | Effect                                                                                                                      |
| ------------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| `--to <USER>`             | GitHub username of a recipient. Required; repeat it for more recipients, or separate them with commas.                      |
| `--only <NAME>`           | Send only these variables, without the comments around them. `*` matches any text (`STRIPE_*`).                             |
| `--except <NAME>`         | Send all variables but these, without the comments around them.                                                             |
| `--expires <TIME>`        | Stop showing the values after this time: `30m`, `12h`, `7d` or `2w`.                                                        |
| `--note <TEXT>`           | A message for the recipients, encrypted like the values.                                                                    |
| `--sign`                  | Sign the payload with your SSH key so recipients can check it came from you.                                                |
| `-i`, `--identity <FILE>` | SSH key used for `--sign`. Default: `~/.ssh/id_ed25519`.                                                                    |
| `--out <FILE>`            | Write the payload to a file instead of printing a link.                                                                     |
| `--print-link`            | Print the link even when writing a file.                                                                                    |
| `--from <USER>`           | Your GitHub username, shown to recipients. Default: `ENVSIFT_GITHUB_USER` or `git config github.user`. Needed for `--sign`. |
| `-y`, `--yes`             | Send every variable without asking.                                                                                         |

There is no server that could delete a link, so `--expires` is a request and not a lock: from that
time on, `envsift open` and the website refuse to show the values, but whoever has a key and kept
the link can still decrypt it with other tools. Replace secrets that must stop working. A raw
`.age` file has no room for a signature, a note or an end date.

Links are compressed. They start with `v2`, which envsift 0.3 and older cannot open; links that
those versions made still open.

Exit codes: 0, 2 for bad input (such as `--sign` without a username), 3 for lookup or
encryption errors.

`--json`: `{ to, recipients, kind, vars, names, signed, expiresAt, link, out }`.

```sh
envsift send .env.staging --to octocat,hubot --only 'STRIPE_*' --expires 7d
```

### `envsift open`

```text
envsift open <LINK|FILE> [-i <FILE>] [--print | --write <FILE> | --merge [FILE] | --app <NAME>]
             [--only <NAME>...] [--except <NAME>...] [-y]
```

Decrypts a link, a `.envsift` file or a raw `.age` file. Signed payloads are checked against the
sender's GitHub keys before anything is decrypted. In a terminal envsift asks what to do with
variables; otherwise the text is printed to stdout.

`--merge` and `--app` show which variables are new (`+`), change (`~`) or stay the same (`=`), and
ask whether to take all of them, only the new ones, or some. The rest of the file stays as it is.
In a git repository, envsift also makes sure that git ignores the file it writes, and warns when
the file is tracked already.

| Flag                      | Effect                                                                               |
| ------------------------- | ------------------------------------------------------------------------------------ |
| `-i`, `--identity <FILE>` | SSH key or envsift identity to decrypt with.                                         |
| `--print`                 | Print the decrypted text to stdout (the default without a terminal).                 |
| `--write <FILE>`          | Write the decrypted text to a file.                                                  |
| `--merge [FILE]`          | Preview and merge the decrypted values into a file. Default: `.env`.                 |
| `--app <NAME>`            | The same for the env file that this app of a monorepo loads: its name or its folder. |
| `--only <NAME>`           | Take only these variables. `*` matches any text.                                     |
| `--except <NAME>`         | Take all variables but these.                                                        |
| `-y`, `--yes`             | Do not ask before writing or merging.                                                |

Without `-i`, envsift tries `ENVSIFT_IDENTITY`, your envsift identity, `~/.ssh/id_ed25519` and
`~/.ssh/id_rsa`. Passphrase-protected keys are prompted for.

Exit codes: 0, 2 for bad input, 3 when the payload cannot be read, checked or decrypted, or when
the sender's end date has passed.

`--json`: `{ from, to, kind, signature, note, expiresAt, text, written, merge }`. `signature` is
`verified`, `unsigned` or `unchecked`; `text` is included only when nothing is written.

```sh
envsift open ./from-octocat.envsift --merge
```

### `envsift key`

```text
envsift key [--force]
envsift key show
envsift key publish [-y]
envsift key check <USER>
```

Your envsift key opens what people send you. You need one when your SSH key cannot decrypt age
files (hardware keys, ECDSA keys), when you have no SSH key on GitHub, or when you want a separate
key for secrets.

| Command       | What it does                                                                                                                                                     |
| ------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `key`         | Create the key in the config directory (`identity.txt`), or show the one you have.                                                                               |
| `key show`    | Print only the public key.                                                                                                                                       |
| `key publish` | Publish the public key as a public gist file named `envsift.pub`, so `envsift send --to <you>` finds it. Uses the GitHub CLI (`gh`) and asks first (`-y` skips). |
| `key check`   | Show the keys that a file sent to a GitHub user is encrypted to.                                                                                                 |

`--force` makes a new key. The old one is kept next to it as `identity.old-1.txt`, because
whatever was sent to it can only be opened with it.

`envsift init` is the old name of this command and still works. To set a project up, use
[`envsift setup`](#envsift-setup).

Exit codes: 0, 2 for bad input, 3 on errors (no key yet, `gh` missing or signed out, a user without
keys).

`--json`: `key` and `key show` print `{ path, publicKey, created, previous }`, `key publish`
`{ user, publicKey, published, alreadyPublished, url, otherKeys }`, `key check`
`{ user, keys: [{ type, fingerprint, source }], warnings }`.

```sh
envsift key publish
```

## Team

### `envsift team`

```text
envsift team [-i <FILE>] <init|add|remove|list|status|pull|set|unset|edit|rotate-key>
```

Team mode keeps encrypted env files in the repository under `.envsift/`: `team.toml` (members
and their environments), `keys.lock` (pinned keys) and one `<environment>.env` per environment.
Each environment has its own data key, wrapped for every member's pinned keys. Variable names
stay readable in diffs; values are encrypted (XChaCha20-Poly1305).

`-i`, `--identity <FILE>` works with every subcommand and picks the key used to decrypt.

| Subcommand                                                            | What it does                                                                                                      |
| --------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| `init [--env <NAME>] [--user <USER>]`                                 | Start team mode and import the existing `.env`. `--env` defaults to `development`.                                |
| `add <USER> [--env <NAME>]... [--age <RECIPIENT>] [--no-github] [-y]` | Add a member by GitHub username, show and pin their keys. `--no-github` uses only `--age` (CI machines, servers). |
| `remove <USER> [-y]`                                                  | Remove a member, rotate the data keys, re-encrypt and print the offboarding list.                                 |
| `list`                                                                | List members and their environments.                                                                              |
| `status`                                                              | Show pinned keys and warn when they changed on GitHub.                                                            |
| `pull [--env <NAME>] [-y]`                                            | Write `.env` (or `.env.<environment>`) from the team files and keep it gitignored.                                |
| `set <VAR> [--env <NAME>]`                                            | Set a value from a hidden prompt or stdin.                                                                        |
| `unset <VAR> [--env <NAME>]`                                          | Remove a variable.                                                                                                |
| `edit [--env <NAME>]`                                                 | Decrypt to a private temp file, open `$EDITOR`, re-encrypt, delete the temp file.                                 |
| `rotate-key [--env <NAME>]`                                           | New data key and re-encryption for one environment, or all of them.                                               |

`--env` defaults to `development`, or to the only environment there is. `--user` defaults to
`ENVSIFT_GITHUB_USER` or `git config github.user`; without one, your local public keys are used.

Exit codes: 0; `team status` exits 1 when a pinned key changed or a member has no key for an
environment; 2 for bad input; 3 for decryption and I/O errors.

`--json`: every subcommand prints what it did; `team status` prints `{ members, environments }`.

```sh
envsift team add octocat --env development --env staging
```

## AI agents

These commands let coding agents use secrets without reading them. The workflow and the threat
model are in [agents.md](./agents.md).

### `envsift agent`

```text
envsift agent init [-y]
envsift agent approve [ID]
envsift agent grant <ENV> [--minutes <MINUTES>]
envsift agent trust
envsift agent revoke [ENV]
envsift agent unattended <on|off>
envsift agent log [--limit <N>]
```

| Subcommand   | What it does                                                                                                                                                                                            |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `init`       | Add the `envsift` MCP server to `.mcp.json`, deny rules to `.claude/settings.json` and a block to `AGENTS.md`. Shows a diff and asks first (`-y` skips the question). Running it twice changes nothing. |
| `approve`    | Answer commands that wait for your approval: once, for 15 minutes, or no. Without an id it goes through every waiting request.                                                                          |
| `grant`      | Let agents use a protected environment, and live keys in it, for a limited time (default 15 minutes, at most 1440).                                                                                     |
| `trust`      | Review rules in `.envsift/agent.toml` that give agents more access, and let them count.                                                                                                                 |
| `revoke`     | Revoke the grant for one environment, or all grants.                                                                                                                                                    |
| `unattended` | Let commands that set `ENVSIFT_UNATTENDED=1` run without asking on this machine. Only needed on servers that envsift does not recognize, see [CI and servers](./agents.md#ci-and-servers).              |
| `log`        | Print the audit log of agent runs; `--limit` shows the last N entries, `--verbose` adds the variable names.                                                                                             |

`approve`, `grant`, `trust` and `unattended on` only work for a person: in a terminal, and not when an agent or a
command run by envsift started them.

Exit codes: 0; 2 for an invalid environment name, an unknown request, out-of-range `--minutes`, or
a grant for an environment that the policy denies; 3 when no person is there to answer.

`--json`: `init` prints `{ changed }`, `approve` the waiting requests without asking (with an id,
the answered request), `grant` the grant (`env`, `project`, `grantedAt`, `expiresAt`), `trust`
`{ trusted }`, `revoke` `{ revoked }`, `unattended` `{ unattended }`, `log` the list of entries.

```sh
envsift agent approve
```

### `envsift exec`

```text
envsift exec [--env <NAME>] [-i <FILE>] [--raw] -- <COMMAND>...
```

Runs a command with the values of an environment (team mode first, else the project's `.env*`
files in the framework's load order). Nothing is written to disk. `envsift run` is another name
for it.

The policy in `.envsift/agent.toml` decides whether the environment may be used. Protected
environments and live keys need approval: in your terminal you are asked right away, a command
started by an agent waits for `envsift agent approve`. Secrets in the command's output are replaced
with `[NAME]`; configuration stays readable. Every run, allowed or refused, is written to the audit
log (names only).

| Flag                      | Effect                                                                                          |
| ------------------------- | ----------------------------------------------------------------------------------------------- |
| `--env <NAME>`            | Environment to load. Default: `development`, or the only environment of the team.               |
| `-i`, `--identity <FILE>` | SSH key or envsift identity to decrypt team values.                                             |
| `--raw`                   | Leave the output alone and connect the command to your terminal. Only for a person, not agents. |

| Variable                | Effect                                                                                                                                   |
| ----------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| `ENVSIFT_APPROVAL_WAIT` | Seconds to wait for an approval from another terminal. Default: 60.                                                                      |
| `ENVSIFT_UNATTENDED`    | Set it to `1` where nobody can approve. It counts in CI jobs, containers and services, see [CI and servers](./agents.md#ci-and-servers). |

Exit codes: the command's exit code; 2 when the environment does not exist; 3 when the policy
denies it or nobody approved.

```sh
envsift exec -- npm test
```

### `envsift mcp`

```text
envsift mcp
```

Serves the secret broker over MCP (JSON-RPC 2.0 on stdio, protocol revision 2025-06-18) until the
client closes stdin. Tools: `env_describe`, `env_missing`, `run_with_env` and `request_value`.
Add it with `envsift agent init`, or by hand: command `envsift`, args `["mcp"]`.

Exit codes: 0 when the client disconnects.

### `envsift mask`

```text
envsift mask [-i <FILE>] -- <COMMAND>...
```

Runs a command and replaces secrets in its output with `[NAME]`: those in every env file of the
repository, in every team environment you can decrypt, and in variables of the current environment
that look secret. Configuration such as `development` stays readable. The command gets the
environment it would get anyway; only its output changes. Values shorter than 6 characters are not
hidden.

| Flag                      | Effect                                              |
| ------------------------- | --------------------------------------------------- |
| `-i`, `--identity <FILE>` | SSH key or envsift identity to decrypt team values. |

Exit codes: the command's exit code.

```sh
envsift mask -- docker compose config
```

## Runtime

### `envsift trace`

```text
envsift trace [--save [<FILE>] | --check [<FILE>]] [--summary <FILE>] [--out <FILE>]
              -- <COMMAND>...
```

Runs a command and records which env files load and which variables are read, and by whom: your
app, a named npm package or Python distribution (with version, file and line), or a native
program. It injects hooks through `NODE_OPTIONS`, `PYTHONPATH` and, on Linux, `LD_PRELOAD` with
`libenvsift_trace.so` (found next to the binary or through `ENVSIFT_TRACE_LIB`; an empty value
turns native tracing off). The trace holds names, callers and file paths, never values.

Afterwards it prints a summary to stderr, most important first:

- packages that can see secrets: they listed every variable, opened an env file themselves, or
  read a secret their name gives them no reason to read;
- env files loaded, and what your app and each package read;
- variables in your env files that nothing read, directly or as `${NAME}` in a value that was.

Env loaders (dotenv, `@next/env`, Vite, python-dotenv, pydantic-settings and others) are
expected to read the variables of the files they load, so that is not reported. What Node.js,
Python, package managers (npm, pnpm, Yarn) and native code read for their own needs is counted,
and listed with `--verbose`.

| Flag               | Effect                                                                       |
| ------------------ | ---------------------------------------------------------------------------- |
| `--save [<FILE>]`  | Add what packages read to the allow file. Default: `.envsift/packages.toml`. |
| `--check [<FILE>]` | Fail when a package reads something the allow file does not list.            |
| `--summary <FILE>` | Also write the result as JSON to FILE.                                       |
| `--out <FILE>`     | Where to write the trace (JSON lines). Default: `envsift-trace.jsonl`.       |

Exit codes: the command's exit code. With `--check`, 1 when the command succeeded but a package
read something new, and 2 when there is no allow file. With `--save` or `--check`, 3 when no
Node.js or Python process besides the package manager could be traced, for example when
`npm test` runs Bun.

`--json`: `{ traceFile, exitCode, needsReview, check, saved, ...summary }`. The command's
standard output then goes to stderr, so stdout holds one JSON document. Use `--summary` to keep
the command's output where it is. Feed the trace file to `envsift report --trace <FILE>`.

```sh
envsift trace -- npm run dev
envsift trace --save -- npm test     # write .envsift/packages.toml, then commit it
envsift trace --check -- npm test    # in CI, for example after dependency updates
```

#### Package watch

The allow file says which package may read which variable:

```toml
version = 1

[npm]
"@prisma/client" = ["DATABASE_URL"]
debug = ["*"] # may see every variable: list them, or open an env file

[python]
boto3 = ["AWS_SECRET_ACCESS_KEY"]
```

Only what is worth reviewing is recorded: secrets (well-known ones, and names like `*_TOKEN`),
your own variables from env files and `.env.example`, listing the whole environment, and
opening an env file. Public variables and plain settings such as `NODE_ENV` and `PORT` are left
out. `--save` adds and never removes, so delete the entries you no longer want. A failed check
names the package, version, file and line, and the command that accepts it.

Not checked yet: a program that a package starts, such as `sh -c env`, gets every variable,
and `--check` does not fail on it. Without an `env` option the trace does not even see the
start, because Node.js and Python then copy the environment natively.

Also not checked: code a bundler copies into your app's own output counts as your app;
printing `process.env` with `console.log` or `util.inspect` is not seen; native programs and
package managers are not packages; Bun and Deno are not traced; and Turborepo's strict mode
drops `PYTHONPATH`, so Python tasks under it are not traced. `structuredClone(process.env)`
fails under the trace.

## Protect this machine and repository

### `envsift exposed`

```text
envsift exposed [--roots <DIR>...] [--no-history]
```

Read-only, offline scan of this machine for exposed secrets: cloud and package manager
credentials (`~/.aws/credentials`, `~/.npmrc`, `~/.docker/config.json`, `~/.netrc`,
`~/.git-credentials`, `gh` and kube config and more), unencrypted SSH private keys, shell
histories, `.env*` files under your code folders, service account JSON in Downloads and git
remotes with embedded tokens. Findings are masked, de-duplicated by fingerprint, scored, and
come with fix hints.

| Flag               | Effect                                                                                                                                                     |
| ------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--roots <DIR>...` | Folders to search for `.env` files. Default: the project folder plus `~/code`, `~/projects`, `~/dev`, `~/src`, `~/Developer` and `~/work` when they exist. |
| `--no-history`     | Skip shell history files.                                                                                                                                  |

Exit codes: 0 when nothing is found, 1 when something is.

```sh
envsift exposed --no-history
```

### `envsift guard`

```text
envsift guard install
envsift guard uninstall
envsift guard run <pre-commit|post-merge|post-checkout>
```

Git hooks that keep secrets out of commits. `install` writes `pre-commit`, `post-merge` and
`post-checkout` hooks that call `envsift guard run <hook>`. It chains existing hooks, writes into
`.husky/` or `core.hooksPath` when you use them, and prints config to paste when Lefthook manages
your hooks. `uninstall` removes only what envsift installed.

- `pre-commit` blocks staged `.env*` files (except `.example`, `.sample`, `.template` and
  `.envsift/*`) and staged lines that match a live secret rule. Add `envsift:allow` to a line
  for a false positive, or skip the check once with `git commit --no-verify`.
- `post-merge` and `post-checkout` print variables that `.env.example` or the team files gained
  and your local `.env` lacks.

Exit codes: 0; `guard run pre-commit` exits 1 when it blocks the commit.

```sh
envsift guard install
```

### `envsift panic`

```text
envsift panic [--file <PATH>] [-y]
```

For when an `.env` file was committed. Finds every `.env*` file ever committed on any ref, lists
the commits, authors and dates and the secrets in those blobs, prints the commands to purge them
(`git filter-repo`, force-push, what collaborators must do), then walks you through a rotation
checklist with revoke links. Progress is saved in `.envsift/panic-state.json` (gitignored).

| Flag            | Effect                                                         |
| --------------- | -------------------------------------------------------------- |
| `--file <PATH>` | Look for one committed file. Default: every `.env*` file.      |
| `-y`, `--yes`   | Do not ask about each secret; print the checklist and save it. |

Exit codes: 0 when no env file with real values is in history, 1 when one is.

`--json`: `{ files, commands, checklist }`.

```sh
envsift panic --file .env.production
```

## Set up and check

### `envsift setup`

```text
envsift setup [EXAMPLE | --app <NAME> | --all] [--out <FILE>] [-y | --dry-run] [--only <NAME>]
              [--from <FILE>] [--check] [--env <NAME>] [-i <FILE>]
```

Fills in `.env` from `.env.example` (and `.env.schema`), and asks only for what the app needs:

1. It lists the values that need no answer and writes them after one question.
2. It asks for the values the app needs to start, with a link to get each one.
3. It offers the other blank variables by group. Skip them if you like.

Every answer is saved right away. Press Ctrl-C at any time and run `envsift setup` again to go on.
While it asks: Enter takes the suggestion or skips, Esc skips, `<` goes back, and `gen` makes a
random secret.

Existing lines are never changed unless you name the variable with `--only`. If a variable gets a
value in the file while `setup` asks for it, that value stays and the question comes again. The file
is replaced in one step, so a full disk or a crash leaves the old one. `.env` is kept out of git,
and values in `.env.local`, `.env.development` and `.env.development.local` count as set.
Passwords and other secrets are never printed.

**In a repository with several apps**, `envsift setup` fills in the example file of the folder you
are in. At the root of a repository where each app has its own, it asks which ones to set up.
`--app web` picks one from anywhere, by name or folder, and `--all` takes every folder with an
example file, except tests and examples.

- The file to write is the one the app really loads: its own `.env`, or the one at the root when the
  app reads that with `dotenv`, `--env-file`, a script or Nx. Apps that share a file are set up
  together.
- When an app does not load the shared file, it gets its own one with only the variables that its
  code reads.
- Only the code of that app, and of the packages it uses, decides what it needs.
- A random secret that another app has already is used again, because one app signs what the other
  one checks. Other values of the same name are only suggested.

**What the app needs** is decided by, in order: a decorator (`@required`, `@optional`); the code (a
check at the top of a file that stops the app, zod, valibot, envalid, yup, Joi and pydantic
schemas, `ENV.fetch`, `${NAME:?}` in a Compose file); and the words in the example file ("optional",
a heading such as "REQUIRED"). If nothing says so and only a few variables are blank, it asks for
all of them.

**Where values come from**, in order: `--from` files, team mode, `@from compose:<service>`,
`@generate`, a command in the comment (`openssl rand -base64 32`), the value in the example file, a
Compose service that fits the name and publishes its port, and a random value for well known
secrets. For a well known secret with a default in a Compose file (`${AUTH_SECRET:-secret}`), the
random value comes first. Placeholders such as `your-api-key` are not used; a secret with a
placeholder gets a random value when the comment or its name says how to make one. For a blank
variable the app does not need, guesses are only suggested, because a value can switch a feature on.

`.env.example` comments can carry decorators:

| Decorator                                                         | Meaning                                                                                                |
| ----------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------ |
| `@required`, `@optional`                                          | Whether the app needs it. Without either, a decorated file means `@required`.                          |
| `@sensitive`, `@public`                                           | Whether typing is hidden. Guessed from the name otherwise.                                             |
| `@type=<type>`                                                    | `url`, `port`, `email`, `number`, `integer`, `boolean`, `uuid`, `hex`, `base64`, `json`, `enum(a, b)`. |
| `@pattern <regex>`                                                | What the whole value has to match. Takes the rest of the line.                                         |
| `@docs <url>`                                                     | Where to get a value. Any link in the comment works too.                                               |
| `@generate hex:N`, `base64:N` or `uuid`                           | Make a random value.                                                                                   |
| `@from compose:<service>`                                         | Take the address or credentials of a Compose service.                                                  |
| `@defaultRequired`, `@defaultSensitive` before the first variable | Defaults for the whole file.                                                                           |

Other tags, such as `@see`, are left alone. `.env.schema` files written for Varlock work too: types
with options, `@docs(...)`, `@required=forEnv(dev)`, `@defaultRequired=infer`, and values computed by
functions, which are not asked for.

```sh
# @required @sensitive @from compose:db
DATABASE_URL=
SESSION_SECRET= # @generate hex:32
```

| Flag                      | Effect                                                                                                     |
| ------------------------- | ---------------------------------------------------------------------------------------------------------- |
| `EXAMPLE`                 | Another example file, such as `.env.dev.example`.                                                          |
| `--app <NAME>`            | Set up this app, by name or folder. Repeat it for more.                                                    |
| `--all`                   | Set up every app that has an example file.                                                                 |
| `--out <FILE>`            | File to write. Default: the one the app loads, or the name of `EXAMPLE` without `.example`.                |
| `-y`, `--yes`             | Write every value that needs no answer, and list the ones still needed.                                    |
| `--dry-run`               | Show what would be written and what is still needed. Changes nothing.                                      |
| `--only <NAME>`           | Only these variables, also when they have a value. Separate names with commas; `*` matches any text.       |
| `--from <FILE>`           | Take values from another env file on this machine. Repeat it for more files.                               |
| `--check`                 | Check that the databases and services in the file answer. Only connects to this machine and sends nothing. |
| `--env <NAME>`            | Team environment to take values from. Default: `development`.                                              |
| `-i`, `--identity <FILE>` | SSH key or envsift identity that opens team values.                                                        |

Exit codes: 0; 1 when a value the app needs is still missing or `--check` finds a service that does
not answer; 2 for bad input; 3 for errors.

`--json`: `{ app, example, file, dryRun, written, filled: [{ name, source }], kept, missing: [{ name,
reason, section, docs }], skipped, gitignoreUpdated, checks }`. `source` is `file:<path>`, `team`,
`compose:<service>`, `generated`, `default` or `input`. With `--all` or several `--app`, there is one
such object per env file in `{ files: [...] }`.

```sh
envsift setup --app web
envsift setup --dry-run
envsift setup --yes --from ../old-checkout/.env
envsift setup --only "STRIPE_*"
```

### `envsift drift`

```text
envsift drift [--vercel] [--netlify] [--cloudflare] [--railway] [--fly] [--github] [--env <NAME>]
```

Compares variable names on hosting platforms with your project. A variable is _missing_ when
`.env.example` needs it (not `@optional`) and the platform lacks it, and _extra_ when the
platform has it but neither `.env.example` nor the code mentions it. GitHub is compared with the
`secrets.X` and `vars.X` references in `.github/workflows`. Only names are requested; Railway's
API returns values, which envsift drops right away.

Without flags, every platform whose token is set is checked.

| Flag           | Platform                    | Token                           | Project from                               |
| -------------- | --------------------------- | ------------------------------- | ------------------------------------------ |
| `--vercel`     | Vercel                      | `VERCEL_TOKEN`                  | `.vercel/project.json`                     |
| `--netlify`    | Netlify                     | `NETLIFY_AUTH_TOKEN`            | `.netlify/state.json` or `NETLIFY_SITE_ID` |
| `--cloudflare` | Cloudflare Pages or Workers | `CLOUDFLARE_API_TOKEN`          | wrangler config                            |
| `--railway`    | Railway                     | `RAILWAY_TOKEN` (project token) | the token's project and environment        |
| `--fly`        | Fly.io                      | `FLY_API_TOKEN`                 | `fly.toml` `app` or `FLY_APP`              |
| `--github`     | GitHub Actions              | `GITHUB_TOKEN` or `GH_TOKEN`    | `GITHUB_REPOSITORY` or the `origin` remote |

`--env <NAME>` picks the platform environment to compare, such as `production`.

Exit codes: 0 when nothing drifted, 1 when something did, 2 when no platform token is set.

`--json`: `{ drift, providers }`.

```sh
VERCEL_TOKEN=<your-token> envsift drift --vercel --env production
```

### `envsift check`

```text
envsift check [--base <REF>] [--github-comment]
```

The pull request check. It compares the working tree with the merge base of `--base` (default:
the pull request's base branch, or `origin`'s default branch), scans the changed files for
variables they start reading, and reports those that neither `.env.example`, `.env.schema` nor
the team files list. When platform tokens are set, platform drift is included. It prints
GitHub-flavored markdown and, in GitHub Actions, writes it to the job summary.

| Flag               | Effect                                                                                                             |
| ------------------ | ------------------------------------------------------------------------------------------------------------------ |
| `--base <REF>`     | Git ref to compare with.                                                                                           |
| `--github-comment` | Create or update one sticky pull request comment (needs `GITHUB_TOKEN`, `GITHUB_REPOSITORY`, `GITHUB_EVENT_PATH`). |

Exit codes: 0 when the check passes, 1 when a new variable is undocumented or a platform drifted.

`--json`: the outcome (`base`, `example`, `changedFiles`, `variables`, `drift`) plus `passed`.

The [GitHub Action](./github-action.md) runs this command on pull requests.

```sh
envsift check --base origin/main
```

### `envsift chaos`

```text
envsift chaos --check <URL|CMD> [--timeout <DURATION>] [--jobs <N>] [--break]
              [--port-env <VAR>] [--schema <zod|json>] -- <COMMAND>...
```

Learns which variables your app really needs. It starts the app once with every value (the
baseline), then once per variable with that variable removed, and waits for the health check:
an HTTP URL that must answer 2xx, or a command that must exit 0. Each variable is classified as
`required`, `optional` or `unknown`, with the first error line the app printed (values
redacted). The whole process tree is stopped after each run.

| Flag                   | Effect                                                                                 |
| ---------------------- | -------------------------------------------------------------------------------------- |
| `--check <CHECK>`      | Health check: a URL or a command. Required.                                            |
| `--timeout <DURATION>` | How long to wait for the health check, such as `500ms`, `20s` or `2m`. Default: `20s`. |
| `--jobs <N>`           | Runs in parallel. Default: 1. Without `--port-env`, runs stay one at a time.           |
| `--break`              | Also try an invalid value for each variable.                                           |
| `--port-env <VAR>`     | Variable that holds the port, offset for parallel runs.                                |
| `--schema <FORMAT>`    | Print a schema of the required variables: `zod` or `json`.                             |

Exit codes: 0; 2 for bad flags; 3 when the baseline run fails the health check.

`--json`: `{ baseline, variables, required, schema }`. With `--schema` in text mode only the
schema goes to stdout, so you can redirect it to a file.

```sh
envsift chaos --check http://localhost:3000/health --port-env PORT --jobs 4 -- npm start
```

## Utilities

### `envsift telemetry`

```text
envsift telemetry <enable|disable|status>
```

Shows or changes anonymous usage telemetry. `status` explains why telemetry is on or off. See
[telemetry.md](./telemetry.md) for exactly what is sent.

`--json`: `enable` and `disable` print `{ preference }`; `status` prints `{ enabled, preference,
reason, installId, configFile }`.

```sh
envsift telemetry disable
```

### `envsift completions`

```text
envsift completions <bash|elvish|fish|powershell|zsh>
```

Prints shell completions to stdout.

```sh
envsift completions zsh > "${fpath[1]}/_envsift"
```

## Environment variables

| Variable                                                                                       | Effect                                                                                               |
| ---------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------- |
| `ENVSIFT_TELEMETRY`                                                                            | `0`, `false`, `off` or `no` turns telemetry off.                                                     |
| `DO_NOT_TRACK`                                                                                 | Any non-empty value other than `0`/`false`/`off`/`no` turns telemetry off.                           |
| `NO_COLOR`                                                                                     | Any non-empty value disables colors, like `--no-color`.                                              |
| `CLICOLOR_FORCE`                                                                               | Any non-empty value keeps colors in a pipe, for example for `less -R`.                               |
| `COLUMNS`                                                                                      | Width to use when stdout is not a terminal.                                                          |
| `ENVSIFT_CONFIG_DIR`                                                                           | Config directory (telemetry settings, envsift identity).                                             |
| `ENVSIFT_STATE_DIR`                                                                            | State directory (agent audit log, grants).                                                           |
| `ENVSIFT_IDENTITY`                                                                             | Default key for decryption (`open`, `team`, `run`, `exec`, `mask`, `setup`).                         |
| `ENVSIFT_GITHUB_USER`                                                                          | Your GitHub username for `send --from` and `team init --user`.                                       |
| `GITHUB_TOKEN`, `GH_TOKEN`                                                                     | Raise GitHub API rate limits for key lookups; used by `drift --github` and `check --github-comment`. |
| `ENVSIFT_GITHUB_API`                                                                           | GitHub API base URL for key lookups (tests, GitHub Enterprise).                                      |
| `ENVSIFT_TRACE_LIB`                                                                            | Path of `libenvsift_trace.so` for `trace`; empty turns native tracing off.                           |
| `VERCEL_TOKEN`, `NETLIFY_AUTH_TOKEN`, `CLOUDFLARE_API_TOKEN`, `RAILWAY_TOKEN`, `FLY_API_TOKEN` | Platform tokens for `drift` and `check`.                                                             |
| `EDITOR`                                                                                       | Editor for `team edit`.                                                                              |

Defaults for the config and state directories follow each platform's conventions, for example
`~/.config/envsift` on Linux.
