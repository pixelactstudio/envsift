# envsift command reference

`envsift` is a local CLI for env files. It reads your project and your machine, and sends
nothing anywhere unless a command says so below. Install it with the snippet in the
[README](../README.md#install). `envsift <command> --help` prints the same flags as this page.

- [Terminal app](#terminal-app): `ui`
- [Global flags and exit codes](#global-flags-and-exit-codes)
- [Env files](#env-files)
- [Understand](#understand): `scan`, `why`, `report`, `fix`
- [Share](#share): `send`, `open`, `key`
- [Team](#team): `team`, `run`
- [AI agents](#ai-agents): `agent`, `exec`, `mcp`, `mask`
- [Runtime](#runtime): `trace`
- [Protect this machine and repository](#protect-this-machine-and-repository): `exposed`,
  `guard`, `panic`
- [Set up and check](#set-up-and-check): `setup`, `drift`, `check`
- [Utilities](#utilities): `telemetry`, `completions`
- [Environment variables](#environment-variables)

## Terminal app

`envsift` without a command opens the terminal app; `envsift ui` does the same. Without a terminal,
for example in a script, `envsift` prints its help.

| Screen    | What it shows                                                                         |
| --------- | ------------------------------------------------------------------------------------- |
| Home      | The apps of the repository and what needs attention. Enter fixes the selected thing.  |
| Variables | Every name, where each app gets its value from, who reads it and which files list it. |
| Agents    | What AI agents run, live, and the commands that wait for you to allow them.           |
| Trace     | Runs a command and shows live who reads which variable, and what packages can see.    |
| Leaks     | Secrets that lie around on this machine, and which of them AI tools have seen.        |

Press `?` for every key, and `:` to find a command, an app or a variable by a few letters. The mouse
works too; hold Shift to select text. Env files are read again when they change; press `R` after
changing code. Colors follow `NO_COLOR` and `--no-color`. Where the locale is not a UTF-8 one, such
as `C`, the app draws with ASCII characters only. The window needs 60 columns and 16 lines.

The app shows names, files and what values look like. `r` shows the value of the selected variable
for eight seconds; it is hidden earlier when you move on or when the terminal loses the keyboard.
New values are written like `envsift setup` writes them: only your user can read the file, and git
ignores it. The app does not write through a link that leads out of the repository. `g` proposes a
random value, but not for a key that comes from a provider.

For a name that an example file or `turbo.json` lacks, an env file that git does not ignore, and a
misspelled name, Enter on Home first shows the lines that `envsift fix` would change. A second Enter
adds names; a rename needs `y`.

Only a person can open the app. For an AI agent, or a command that an agent runs, it does not start.
An answer to an agent counts like one in `envsift agent approve`, and only when the whole question
was on the screen for a moment. Agents also shows what `envsift agent status` prints, next to the log
or with Tab. `p` pauses every agent at once; pressing it twice lets them work again.

A traced command gets no input. `s` stops it, and it also ends when you quit the app. Afterwards `w`
saves what packages did in `.envsift/packages.toml`, like `envsift trace --save`. A run with code
that could not be seen, such as Bun code, is not saved and gets no check mark.

Leaks looks through your home folder only after you press Enter. Secrets are always masked there, and
the ones that an AI got and that your env files still have come first. When the search left files out,
for example because they are too large, it gets no check mark and `n` names them.

`o` opens a file with `$VISUAL` or `$EDITOR`.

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
be piped safely. Piped output is never shortened; in a terminal tables fit its width. In a terminal
whose locale is not a UTF-8 one, such as `C`, signs and lines are ASCII characters.

With `--json` an error is a JSON document too, next to the message on stderr:

```json
{
  "error": {
    "exitCode": 2,
    "kind": "usage",
    "message": "`envsift scan` has no option `--detials`",
    "next": "did you mean `--details`?",
    "usage": "envsift scan [OPTIONS] [NAME]...",
    "why": null
  }
}
```

`kind` is stable, so scripts can rely on it. `why`, `next` and `usage` are `null` when there is
nothing to add.

In the descriptions below, a field with a `?` is left out when it has no value. The others are
always there, with `null` or an empty list when there is nothing to say.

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

Names of files, folders and variables are quoted in the commands that EnvSift shows for copying,
also in `--json`. Where no quotes make a name safe, such as one with a line break, there is no
command.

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

`exec`, `why`, `setup`, the app and the MCP tools read values the way the library does that loads
the files of your app: `@next/env`, Vite, dotenv with or without dotenv-expand, Expo, Nuxt, Bun,
Wrangler, python-dotenv, Docker Compose, the Ruby gem, godotenv, or the loaders of Laravel and
Symfony. That decides where a value ends, which escapes count, and whether `${NAME}` is filled in,
from which files and in which order. The commands in `$(...)`, which some of them run, are never
run and stay as text. When nothing in the project says which library it is, `exec` and `why` tell
you about values that these libraries do not agree on.

Everything else, such as `send` and team mode, reads a file like dotenv:

- Quotes are `"`, `'` or backticks. A quoted value can have several lines. Only a comment may
  follow the closing quote.
- Without quotes, the value ends at the first `#`: `KEY=abc#def` is `abc`. Docker Compose, Python,
  Go and shells keep `abc#def`, so EnvSift warns about it. Put such values in quotes.
- In double quotes, `\n` and `\r` are line breaks. Other backslashes stay as they are, so `\"`
  keeps its backslash.
- `export KEY=value` and `KEY: value` work too.
- When a name is set twice, the last line wins.

A value no env file can hold, such as one with all three kinds of quotes, a line break and a `#`,
is refused instead of written wrongly.

## Understand

### `envsift scan`

```text
envsift scan [NAME]... [--missing] [--unused] [--undocumented] [--client] [--all] [--details]
             [--app <NAME|DIR>]
```

Lists every variable that code and config mention: JS/TS (`process.env`, `import.meta.env`,
`Bun.env`, `Deno.env`, t3-env, schemas such as `z.object({ ... }).parse(process.env)`, NestJS's
`ConfigService`, and `c.env` in Hono and Cloudflare Workers), Python with pydantic settings, Go with
struct tags such as `env:"API_KEY"`, Rust, Ruby, PHP, Java/Kotlin with Spring's `${API_KEY}`, C#,
Elixir, shell, Dockerfiles, Compose files, GitHub Actions workflows and actions, `wrangler.toml`,
`wrangler.jsonc`, `fly.toml`, Kubernetes manifests, `netlify.toml` and `vercel.json`. In JS/TS a
call such as `requireEnv("API_KEY")` counts when that function of the project reads
`process.env[name]`. Databases and other bindings of a Worker are no variables.

Names in comments do not count, nor do variables that a shell script sets itself. In JS/TS a name
with a public prefix such as `NEXT_PUBLIC_` always runs on the client. Dependency and build folders
are skipped, and so are files that `.gitignore` names, unless git tracks them. Files that could not
be read are listed below the table, and so is a language that envsift cannot read, such as Swift or
Dart, when code in it uses the env.

Each variable is shown with the file that sets it, where it runs (client, server, build, config),
where it is first read and how often. In a repository with several apps there is one table per app,
one for variables that several apps read, and one for libraries that no app uses. Code in a shared
package counts for every app whose manifest leads to the package. Other files count for the apps that
import them. Names that only tests, CI or scripts use (code in a folder called `scripts`) are counted,
not listed.

With more than 40 variables you get a summary: each app with its numbers, and at most ten names of
each group that needs attention, with the command that lists the others. `--all`, `--details`, a
`NAME` and the other filters always list everything.

Three words say how a variable without a value is doing, here, in `report` and in the terminal app:

- **missing**: the app does not start without it. The code checks it or a schema asks for it.
- **not set**: code reads it, and nothing says whether it is needed.
- **optional**: the code can do without it.

`NAME` keeps the names with this text in them. Upper and lower case are the same, and `*` stands for
anything: `envsift scan 'STRIPE_*'`.

| Flag                | Effect                                                                      |
| ------------------- | --------------------------------------------------------------------------- |
| `--missing`         | Only what an app does not start without and nothing sets. Counts the rest.  |
| `--unused`          | Only what env files and example files list but nothing reads.               |
| `--undocumented`    | Only what no example file or team file lists for the apps that read it.     |
| `--client`          | Only what code in the browser reads.                                        |
| `--all`             | Every variable, also those that only tests, scripts or CI workflows use.    |
| `--details`         | List every usage under its variable instead of the table.                   |
| `--app <NAME\|DIR>` | Only one app, by package name or folder. Inside an app this is the default. |

Variables that the system, a platform or a tool sets, such as `NODE_ENV` or `VERCEL_URL`, are never
missing or undocumented. A name that a library may read by itself, such as `AWS_REGION`, that
appears anywhere in the code, or whose env file only goes to containers (`env_file` in a Compose
file) is never unused. Neither is one that a package of the project is known to read, such as
`AI_GATEWAY_API_KEY` with `ai` 5 or later. A name that is only called like a package is listed with
"maybe read by stripe", and `fix` leaves it alone.

An example file only has to list what people have to set for an app: not what a library reads that
no app here uses, not what a file in git sets already, and not what only scripts, tests or CI read.

A name is optional, and so neither missing nor undocumented, when a schema calls it optional or has a
default for it, or when every read of it in the app has a default next to it, such as
`process.env.PORT ?? "3000"`, `os.getenv("PORT", "3000")`, `ENV.fetch("PORT", 3000)`,
`env::var("PORT").unwrap_or(...)`, `${PORT:-3000}` in a shell script or a Compose file,
`envDefault:"3000"` in a Go struct tag, `${PORT:3000}` in Spring, and the same in PHP, Kotlin, C#
and Elixir. One read without a default still needs the name, and an empty text,
`null` or `undefined` is no default. An empty line in an env file would take the place of the
default, so no command asks for one.

Exit codes: 0, or 2 when the root is not a directory or there is no such app.

`--json`: `{ root, filesScanned, apps: [{ app, name, framework?, isApp }], variables: [{ name,
status, setBy?, inShell, apps: [{ app, direct, source }], setIn, documentedIn, documented, optional,
neededBy?, missingIn, maybeReadBy?, scope?, contexts, usages }], total, hidden: { scripts, tests,
ci, optional, unclear }, unreadable: [{ file, reason }] }`. `status` is `set`, `partly` (another app
that reads it in its own code gets no value), `missing`, `automatic`, `unset` (only config, scripts,
tests or CI mention it) or `unused`. It is about the value only, so an `optional` name can have the
status `missing`; the apps that do not start without it are in `missingIn`. `total` counts every
variable, also those that only env files have. `hidden.optional` and `hidden.unclear` (nothing says
whether the code needs it) count what `--missing` leaves out. `documented` is false when an example
file should list the name and none does. `app` is a folder, `.` for the root. `source`, `setIn`,
`documentedIn` and `neededBy` hold `{ file, line }`.

```sh
envsift scan --missing
```

### `envsift why`

```text
envsift why [VAR]... [--mode <MODE>] [--details] [--app <NAME|DIR>]
```

Explains where a variable comes from, or why it is not set. Without `VAR` you pick it from a list.

It knows which env files each app loads: the load order of its framework (Next.js, Nuxt, Vite and
its relatives, Expo, NestJS, Node with dotenv, Bun, Cloudflare Workers, Docker Compose, Laravel,
Symfony, Rails, Django, Flask, FastAPI and more), files that code or config names, such as
`dotenv.config({ path: "../../.env" })`, scripts such as `dotenv -e ../.env -- next dev`, and
`env_file` of Compose services. The answer has:

- the file that wins, and files that are overridden, belong to another mode or to another app,
- every app that reads the variable, with the ones that get no value,
- what goes wrong: an empty line that hides a value, a shell variable that wins over the file, a
  value cut at `#`, `$NAME` that is not filled in, browser code that cannot see the variable, a
  secret with a prefix that sends it to the browser, a variable that Turborepo does not pass on,
- where code reads it, where the app stops without it or has a default, and similar names for a
  typing mistake,
- the file to add it to when it is not set, the same one that `envsift setup` writes. A library gets
  no env file: the answer names the apps that use it.

A new name with the prefix that sends it to the browser is only advised when code in the browser
reads the variable and no code on the server does.

Values are never shown, also not in part. You see what they look like, for example
`Stripe key [test]` or `Postgres URL on localhost`.

| Flag                | Effect                                                                              |
| ------------------- | ----------------------------------------------------------------------------------- |
| `--mode <MODE>`     | Mode that picks the env files, such as `production`. Default: the development mode. |
| `--details`         | List every place that reads the variable, instead of a count per package.           |
| `--app <NAME\|DIR>` | Answer for one app, by package name or folder. Inside an app this is the default.   |

Exit codes: 0 when every app that reads the variable in its own code gets a value, 1 when one does
not, 2 for a usage error.

`--json`: `{ root, variables: [{ variable, verdict, setBy, suggestions, apps, otherApps, usedIn,
namedIn, neededBy, optionalBy, documentedIn, publicPrefix, secretLike, known }] }`. `verdict` is
`set`, `partly`, `missing`, `automatic` or `unknown`. `neededBy` is where the app stops without the
variable, `optionalBy` is where a schema calls it optional or where the code has a default. Each
entry of `apps` is `{ app, name, framework, frameworkName, mode, direct, source, line, shape, shell,
files, hints }`. `source` is `shell`, the path of a file or `null`. The `status` of a file is `used`,
`overridden`, `unset`, `other-mode` (with `modes`), `other-app` (with `apps`) or `not-loaded`.

```sh
envsift why NEXT_PUBLIC_API_URL --mode production
```

### `envsift report`

```text
envsift report [--app <NAME|DIR>] [--html <FILE>] [--json-file <FILE>] [--no-open] [--port <N>]
               [--machine] [--trace <FILE>]
```

Says how the env setup of the project is doing: a score from 0 to 100 with a grade, what each
point was lost for, and the command that solves it. Then it opens the full report in your browser:
apps, env files, variables per file, usages and findings. The report holds names, what values look
like and salted fingerprints, never values or parts of them.

In a repository with several apps each app has a score of its own. Inside an app, or with `--app`,
the report is only about that app. Files that could not be read are named, because their variables
are missing. Variables and apps are counted as in [`scan`](#envsift-scan).

A repository without env files, such as a fresh clone, is "not set up yet". The score is then about
what is in the repository, and the next step is `envsift setup`.

By default it serves the report on `127.0.0.1` (random port) until you press Ctrl-C. With
`--html` or `--json-file` it writes the file instead and does not start a server.

| Flag                 | Effect                                                   |
| -------------------- | -------------------------------------------------------- |
| `--app <NAME\|DIR>`  | Look at one app of the repository, by name or folder.    |
| `--html <FILE>`      | Write a self-contained HTML report.                      |
| `--json-file <FILE>` | Write the report JSON.                                   |
| `--no-open`          | Serve without opening a browser.                         |
| `--port <N>`         | Port for the local server.                               |
| `--machine`          | Include secrets exposed on this machine (see `exposed`). |
| `--trace <FILE>`     | Merge a runtime trace recorded with `envsift trace`.     |

#### The score

It starts at 100. Names that a list lacks cost their share of the points the list is worth. For
everything else the first problem of a kind costs most, and there is a limit for each kind and
severity, so that one long list does not hide everything else. Information costs nothing.

| Problem                                                                                                                                       | Severity | Points                       |
| --------------------------------------------------------------------------------------------------------------------------------------------- | -------- | ---------------------------- |
| A key or a database address in git, or sent to the browser                                                                                    | critical | 40, then 15 each, at most 70 |
| A password in git, a live key in a development file, an expired value, one secret for development and production, a placeholder in production | high     | 15, then 5 each, at most 30  |
| A value the code needs, a typo in a name, a broken line, a file with secrets that git does not ignore, a live key in `.env`                   | medium   | 6, then 2 each, at most 15   |
| A name set twice, a placeholder in development                                                                                                | low      | 2, then 1 each, at most 10   |
| Names that no example file lists, names that `turbo.json` does not list                                                                       | low      | their share of 10            |
| Names in example files that nothing reads                                                                                                     | low      | their share of 5             |

A template is not a leak, unless it holds a real key. Files that projects keep in git on purpose
(`.env.development`, `.env.test`, `*.defaults`) are only a problem when they hold a key; passwords
of a local database are normal there. `turbo.json` counts where the project lists names in it and
does not run in loose mode.

Exit codes: 0, 2 for a bad project root, 3 when a file cannot be written or the server cannot
start. `--machine` names the places where secrets lie, so an AI agent is refused it. The report also
says how many files that search left out, because they are too large or cannot be read.

`--json`: prints the full report (schema in `packages/rules/report.schema.json`, version 2) and
exits without serving. A JSON file you write with `--json-file` can be opened on
[envsift.damnlabs.com/report](https://envsift.damnlabs.com/report), also one from an older version.

```sh
envsift report --html envsift-report.html
```

### `envsift fix`

```text
envsift fix [NAME]... [--only <KIND>] [--dry-run] [-y|--yes] [--app <NAME|DIR>]
```

Does what `envsift report` asks for. It shows the exact lines of each change and asks before it
makes it. Values are never changed and never shown (`…` stands for one). When a file changed after
you saw the plan, nothing is written.

| Kind        | What it does                                                                         | `--yes` |
| ----------- | ------------------------------------------------------------------------------------ | ------- |
| `example`   | Adds names that the code reads to the example file of the app, or makes one.         | few     |
| `gitignore` | Adds env files that git could pick up to `.gitignore`.                               | yes     |
| `turbo`     | Adds names to the list in `turbo.json` that the project already uses. Comments stay. | yes     |
| `git`       | Takes env files with secrets out of git, keeps them here and ignores them.           | asks    |
| `rename`    | Renames a variable with a typo to the name the code reads. Its value stays.          | asks    |
| `stale`     | Removes names that nothing reads from example files.                                 | asks    |

`NAME` keeps the changes about these variables; `*` stands for anything, as in `scan`.

`--yes` adds at most ten names to an example file, and only names that an app reads in its own code
or does not start without. With more names, or when only a shared package reads one, a person has to
look first. `stale` never offers a name that a package of the project may read by itself.

| Flag                | Effect                                                      |
| ------------------- | ----------------------------------------------------------- |
| `--only <KIND>`     | Only these kinds of changes. Repeat it, or use commas.      |
| `--dry-run`         | Show every change and make none.                            |
| `--yes`             | Make the safe changes without asking. The others still ask. |
| `--app <NAME\|DIR>` | Look at one app of the repository, by name or folder.       |

A file such as `.env.development` can be in git on purpose. When it holds the key of a provider and
git does not ignore it, `gitignore` asks about that file by itself, also with `--yes`, and says
where the key belongs. When git already has the file, `report` says what to do and `fix` leaves it
alone.

AI agents can run `envsift fix --yes`: it only adds a few names. The rest is refused for them, and
without a terminal it is left for later.

A file that a link leads out of the repository is never changed.

Exit codes: 0, 1 when a change could not be made (the others still are), 2 for a bad project root.

`--json`: `{"root", "fixes": [{"kind", "title", "file", "names", "isSafe", "warning"?, "command"?,
"changedFile", "changes": [{"line", "before"?, "after"?}], "done", "error"?: {"kind", "message",
"why", "next"}}]}`. Without `--yes` nothing is changed.

```sh
envsift fix --only example,turbo --yes
```

## Share

### `envsift send`

```text
envsift send [FILE|-] --to <USER>... [--only <NAME>...] [--except <NAME>...] [--expires <TIME>]
             [--note <TEXT>] [--sign | --no-sign] [-i <FILE>] [--out <FILE>] [--print-link]
             [--from <USER>] [-y]
```

Encrypts an env file (default `.env`, or stdin with `-`) to GitHub users. Recipient keys are
the `ssh-ed25519` and `ssh-rsa` keys on their GitHub profile, plus an age key from a public gist
file named `envsift.pub` (see `key`). The output is a link whose payload sits after the `#`, which
browsers never send to a server; `--out` writes a `.envsift` file instead, or a raw age file when
the name ends in `.age` (`age -d -i ~/.ssh/id_ed25519` can open it).

Before it encrypts, envsift shows the names of the variables that go out and the fingerprint of
every key that can open them. It warns about keys that work on live data and about secrets in
comments. In a terminal it asks whether to send all variables, some of them, or nothing.

**Recipients see who sent it.** envsift signs with your SSH key when that asks you nothing: the key
has no passphrase or is in the ssh agent, and it is on your GitHub profile, where recipients check
the signature. The link also holds your GitHub name, the names of the recipients, the time and the
number of variables, which whoever has the link can read.

A link with more than 2,000 characters does not fit into one message of some chats. In a terminal
envsift offers to write `env.envsift` instead, a file to attach.

This command talks to the GitHub API to fetch public keys. The plaintext never leaves your
machine.

| Flag                      | Effect                                                                                                                                |
| ------------------------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| `--to <USER>`             | GitHub username of a recipient. Required; repeat it for more recipients, or separate them with commas.                                |
| `--only <NAME>`           | Send only these variables, without the comments around them. `*` matches any text (`STRIPE_*`).                                       |
| `--except <NAME>`         | Send all variables but these, without the comments around them.                                                                       |
| `--expires <TIME>`        | Stop showing the values after this time: `30m`, `12h`, `7d` or `2w`.                                                                  |
| `--note <TEXT>`           | A message for the recipients, encrypted like the values.                                                                              |
| `--sign`                  | Sign, also when the SSH key needs its passphrase.                                                                                     |
| `--no-sign`               | Do not sign.                                                                                                                          |
| `-i`, `--identity <FILE>` | SSH key to sign with. Default: the one in `~/.ssh` or in the ssh agent that is on your GitHub profile.                                |
| `--out <FILE>`            | Write the payload to a file instead of printing a link.                                                                               |
| `--print-link`            | Print the link even when writing a file.                                                                                              |
| `--from <USER>`           | Your GitHub username, shown to recipients. Default: `ENVSIFT_GITHUB_USER`, `git config --global github.user`, or the account of `gh`. |
| `-y`, `--yes`             | Send every variable without asking.                                                                                                   |

There is no server that could delete a link, so `--expires` is a request and not a lock: from that
time on, `envsift open` and the website refuse to show the values, but whoever has a key and kept
the link can still decrypt it with other tools. Replace secrets that must stop working. A raw
`.age` file has no room for a signature, a note or an end date.

Links are compressed. They start with `v2`, which envsift 0.3 and older cannot open; links that
those versions made still open.

Exit codes: 0, 2 for bad input (such as `--sign` without a username), 3 for lookup or
encryption errors.

An AI agent cannot run `send`.

`--json`: `{ to, recipients, kind, vars?, names, from?, signed, expiresAt?, link?, out? }`.

```sh
envsift send .env.staging --to octocat,hubot --only 'STRIPE_*' --expires 7d
```

### `envsift open`

```text
envsift open [LINK|FILE|-] [-i <FILE>] [--print | --write <FILE> | --merge [FILE] | --app <NAME>]
             [--only <NAME>...] [--except <NAME>...] [-y]
```

Decrypts a link, a `.envsift` file or a raw `.age` file. Signed payloads are checked against the
sender's GitHub keys before anything is decrypted. In a terminal envsift asks what to do with
variables; otherwise the text is printed to stdout.

Run `envsift open` alone to paste the link. Then it is not in the history of your shell, and it can
have any length. Without a terminal the link or file comes from stdin.

envsift says when nobody signed a link. Before `--merge` replaces a value that you have with one
from such a link, it asks once more.

`--merge` puts every variable into the env file that your app takes it from: the file that wins in
the load order, which `envsift why` shows, and `.env` or the file you set up for new ones. It shows,
per file, which variables are new (`+`), change (`~`) or stay the same (`=`), and asks whether to
take all of them, only the new ones, or some. The rest of the files stays as it is. `--app` does the
same for another app of a monorepo. With `--merge <FILE>` everything goes into that file, and
envsift says when another file wins over it.

A file that is in git gets no values. When your framework loads a private file over it, such as
`.env.local`, the values go there; otherwise envsift asks first. It also asks before it writes
through a link that leads out of the project, because a cloned repository can contain one. `--yes`
answers neither question: name the file to write there. In a git repository, envsift also makes sure
that git ignores the files it writes.

A private key over several lines without quotes gives programs only its first line. `send` refuses
to send one, and `--merge` leaves it out.

| Flag                      | Effect                                                                                    |
| ------------------------- | ----------------------------------------------------------------------------------------- |
| `-i`, `--identity <FILE>` | SSH key or envsift identity to decrypt with.                                              |
| `--print`                 | Print the decrypted text to stdout (the default without a terminal).                      |
| `--write <FILE>`          | Write the decrypted text to a file.                                                       |
| `--merge [FILE]`          | Preview and merge the values, each into the env file that wins, or all of them into FILE. |
| `--app <NAME>`            | The same for another app of a monorepo: its name or its folder.                           |
| `--only <NAME>`           | Take only these variables. `*` matches any text.                                          |
| `--except <NAME>`         | Take all variables but these.                                                             |
| `-y`, `--yes`             | Do not ask before writing or merging.                                                     |

Without `-i`, envsift tries `ENVSIFT_IDENTITY`, your envsift identity, `~/.ssh/id_ed25519` and
`~/.ssh/id_rsa`. Passphrase-protected keys are prompted for.

Exit codes: 0, 2 for bad input, 3 when the payload cannot be read, checked or decrypted, or when
the sender's end date has passed.

`--json`: `{ from?, to, kind?, signature, note?, expiresAt?, text?, written?, merge?, files? }`.
`signature` is `verified`, `unsigned` or `unchecked`; `text` is included only when nothing is
written. After a merge, `files` has the names per file, `merge` those of all files, and `written` is
the first file.

```sh
envsift open ./from-octocat.envsift --merge
```

### `envsift key`

```text
envsift key [--force]
envsift key show
envsift key publish [-y]
envsift key check [USER]
envsift key backup <FILE>
envsift key restore <FILE>
```

Your envsift key opens what people send you. You need one when your SSH key cannot decrypt age
files (hardware keys, ECDSA keys), when you have no SSH key on GitHub, or when you want a separate
key for secrets.

| Command       | What it does                                                                                                                                                                                               |
| ------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `key`         | Create the key in the config directory (`identity.txt`), or show the one you have and the other keys on this machine that open what people send you. Asks first when your SSH key can already do the same. |
| `key show`    | Print only the public key.                                                                                                                                                                                 |
| `key publish` | Publish the public key as a public gist file named `envsift.pub`, so `envsift send --to <you>` finds it. Uses the GitHub CLI (`gh`) and asks first (`-y` skips).                                           |
| `key check`   | Show the keys that a file sent to a GitHub user is encrypted to. Without a name, your own, and which of them are on this machine.                                                                          |
| `key backup`  | Write a copy of the private key that only a passphrase opens. Asks for the passphrase, or makes one. Refused to AI agents.                                                                                 |
| `key restore` | Put the key from a backup, or from a copy of `identity.txt`, in its place. Refused to AI agents.                                                                                                           |

`--force` makes a new key. The old one is kept next to it as `identity.old-1.txt`, and `envsift
open` still uses it for what was sent to it. `key restore` keeps a key that it replaces in the same
way.

**To move to another machine**, run `envsift key backup ~/envsift-key.age`, copy the file, and run
`envsift key restore ~/envsift-key.age` there. The public key stays the same, so there is nothing to
publish again. The backup is an ordinary age file with a passphrase of at least 12 characters, and
`age -d` opens it too. Without a terminal the passphrase comes from stdin. Keep the file out of git:
whoever has it can guess the passphrase as often as they like.

`envsift init` is the old name of this command and still works. To set a project up, use
[`envsift setup`](#envsift-setup).

Exit codes: 0, 2 for bad input, 3 on errors (no key yet, `gh` missing or signed out, a user without
keys, a wrong passphrase).

`--json`: `key` prints `{ path, publicKey, created, previous?, others? }`, `key show` and `key
restore` the same without `others`, `key publish` `{ user, publicKey, published, alreadyPublished,
url?, otherKeys }`, `key check` `{ user, keys: [{ type, fingerprint, source, onThisMachine }],
warnings }`, `key backup` `{ file, publicKey }`.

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
`ENVSIFT_GITHUB_USER` or `git config --global github.user`; without one, your local public keys are used.

Exit codes: 0; `team status` exits 1 when a pinned key changed or a member has no key for an
environment; 2 for bad input; 3 for decryption and I/O errors.

`--json`: every subcommand prints what it did; `team status` prints `{ members, environments }`,
`team set` and `unset` `{ action, variable, env }`, and `team rotate-key` `{ action, envs }`.

```sh
envsift team add octocat --env development --env staging
```

## AI agents

These commands let coding agents use secrets without reading them. The workflow and the threat
model are in [agents.md](./agents.md).

### `envsift agent`

```text
envsift agent status
envsift agent init [-y]
envsift agent run -- <COMMAND>...
envsift agent approve [ID]
envsift agent grant <ENV> [--minutes <MINUTES>]
envsift agent trust
envsift agent revoke [ENV]
envsift agent pause
envsift agent resume
envsift agent unattended <on|off>
envsift agent log [--limit <N>]
```

| Subcommand   | What it does                                                                                                                                                                                            |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `status`     | What is protected from agents in this project, what is not, and the command that changes it. Names only.                                                                                                |
| `init`       | Add the `envsift` MCP server to `.mcp.json`, deny rules to `.claude/settings.json` and a block to `AGENTS.md`. Shows a diff and asks first (`-y` skips the question). Running it twice changes nothing. |
| `run`        | Run an agent, or any command, that cannot open your env files, see [Lock the agent in](./agents.md#lock-the-agent-in). Linux only.                                                                      |
| `approve`    | Answer commands that wait for your approval: once, for 15 minutes, or no. Without an id it goes through every waiting request, this project first, then the newest.                                     |
| `grant`      | Let agents use a protected environment, and live keys in it, for a limited time (default 15 minutes, at most 1440).                                                                                     |
| `trust`      | Review rules in `.envsift/agent.toml` that give agents more access, and let them count.                                                                                                                 |
| `revoke`     | Revoke the grant for one environment, or all grants. Without a name it also forgets the hosts you agreed to for [fake keys](./agents.md#fake-keys).                                                     |
| `pause`      | Keep every agent on this machine from your values. Commands that run already go on.                                                                                                                     |
| `resume`     | Let agents work again after `pause`.                                                                                                                                                                    |
| `unattended` | Let commands that set `ENVSIFT_UNATTENDED=1` run without asking on this machine. Only needed on servers that envsift does not recognize, see [CI and servers](./agents.md#ci-and-servers).              |
| `log`        | Print the audit log of agent runs; `--limit` shows the last N entries, `--verbose` adds the exact time and the variable names.                                                                          |

`approve`, `grant`, `trust`, `pause`, `resume` and `unattended on` only work for a person: in a
terminal, and not when an agent or a command run by envsift started them.

Exit codes: 0; 2 for an invalid environment name, an unknown request, out-of-range `--minutes`, or
a grant for an environment that the policy denies; 3 when no person is there to answer, or when the
system has no lock. `run` exits with the code of the command.

`--json`: `status` prints `{ project, paused, insideLock, outsideProject, lock, secretFiles, agents,
environments, fake, real, hosts, runs, waiting, gaps, unreadable: [{ file, reason }] }`. Each of
`environments` is `{ name, allow, because, grantedUntil, asksIn }`, about the folder it runs in;
`asksIn` lists the other apps whose commands have to ask for development values although those here
do not, as `{ folder, because }`. `unreadable` lists env files that could not be read.
`init` prints `{ changed }`, `approve` the waiting requests without asking (with an id, the answered
request), `grant` the grant (`env`, `project`, `grantedAt`, `expiresAt`), `trust` `{ trusted }`,
`revoke` `{ revoked, hosts }`, `pause` and `resume` `{ paused }` (since when, or `null`),
`unattended` `{ unattended }`, `log` the list of entries.

```sh
envsift agent approve
```

### `envsift exec`

```text
envsift exec [--env <NAME>] [-i <FILE>] [--raw] [--fake-keys] -- <COMMAND>...
```

Runs a command with the values of an environment (team mode first, else the project's `.env*`
files in the framework's load order, [read like the app reads them](#env-files)). Nothing is
written to disk. `envsift run` is another name for it. A variable of the files counts more than one
of your shell, also where another value refers to it as `${NAME}`.

The policy in `.envsift/agent.toml` decides whether the environment may be used. Protected
environments and live keys need approval: in your terminal you are asked right away, a command
started by an agent waits for `envsift agent approve`. Secrets in the command's output are replaced
with `[NAME]`; configuration stays readable. Every run, allowed or refused, is written to the audit
log (names only).

When the output goes to a terminal, the command sees one too and keeps its colors and progress. On
Windows it writes to a pipe.

A command that an agent started gets [fake keys](./agents.md#fake-keys) for every service that
EnvSift knows. The real key is only put into requests to that service.

| Flag                      | Effect                                                                                          |
| ------------------------- | ----------------------------------------------------------------------------------------------- |
| `--env <NAME>`            | Environment to load. Default: `development`, or the only environment of the team.               |
| `-i`, `--identity <FILE>` | SSH key or envsift identity to decrypt team values.                                             |
| `--raw`                   | Leave the output alone and connect the command to your terminal. Only for a person, not agents. |
| `--fake-keys`             | Give the command [fake keys](./agents.md#fake-keys). Always on for agents.                      |

| Variable                | Effect                                                                                                                                   |
| ----------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| `ENVSIFT_APPROVAL_WAIT` | Seconds to wait for an approval from another terminal. Default: 60, over MCP 45 at most.                                                 |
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
              [--live] [--for <TIME>] [--package <NAME>] [--var <NAME>] [--unused]
              [--raw] -- <COMMAND>...
envsift trace --compare <OLD> <NEW>
```

Runs a command and records which env files load, which variables are read and which programs
are started, and by whom: your app, a named npm, JSR or Python package (with version, file and
line), or a native program. It injects hooks through `NODE_OPTIONS` (`--require`,
Node.js 16 and newer), `PYTHONPATH` and, on Linux, `LD_PRELOAD` with `libenvsift_trace.so`
(found next to the binary or through `ENVSIFT_TRACE_LIB`; an empty value turns native tracing
off). The trace holds names, callers, file paths and program names, never values or a program's
arguments. A cloned repository can bring links, so `trace` does not empty `envsift-trace.jsonl`
when that is one, and `--save` asks before it writes the default allow file through a link that
leaves the repository (without a terminal it refuses). Paths that you name are not checked.

Deno 2.5 and newer records what its code reads itself (`DENO_AUDIT_PERMISSIONS`), and envsift
adds that to the trace; this needs Linux or macOS. Programs that Deno code starts are not seen.
While it records, Deno takes a stack trace at every permission check, which adds about 0.1 ms to
each: unnoticed in most programs, about a second for ten thousand of them. A file that Deno loads
itself (`--env-file`) is not listed under the env files loaded. While the output is scrubbed, Deno
cannot ask for a permission: give it the `--allow-*` flags, or use `--raw`.
Bun cannot be traced: `Bun.env` cannot be watched. When Bun runs code (not only a `node` script
through `bun run`), or Deno records nothing, the result says so, never reports that all is well,
and `--save` and `--check` fail.

The command reads your secrets itself, so its output is scrubbed like
[`envsift exec`](#envsift-exec)'s: secrets appear as `[NAME]`, and an agent sees no more than
with `exec`. In your own terminal, `--raw` leaves the output alone and connects the command to
the terminal. Agents cannot use it.

Afterwards it prints a summary to stderr, most important first:

- packages that can see secrets: they listed every variable, opened an env file themselves,
  started a program that got secrets, or read a secret their name gives them no reason to read;
- env files loaded, and what your app and each package read;
- variables in your env files that nothing read, directly or as `${NAME}` in a value that was.
  This cannot be told when your code or a settings library (pydantic-settings, dynaconf) reads
  every variable at once.

Env loaders (dotenv, `@next/env`, Vite, python-dotenv, pydantic-settings and others) are
expected to read the variables of the files they load, so that is not reported. What Node.js,
Python, package managers (npm, pnpm, Yarn) and native code read for their own needs is counted,
and listed with `--verbose`, as are all programs that were started.

| Flag                | Effect                                                                      |
| ------------------- | --------------------------------------------------------------------------- |
| `--save [<FILE>]`   | Add what packages did to the allow file. Default: `.envsift/packages.toml`. |
| `--check [<FILE>]`  | Fail when a package reads or starts something the allow file does not list. |
| `--summary <FILE>`  | Also write the result as JSON to FILE.                                      |
| `--out <FILE>`      | Where to write the trace (JSON lines). Default: `envsift-trace.jsonl`.      |
| `--raw`             | Do not scrub the output. Only for a person at a terminal.                   |
| `--live`            | Print each env file, read, listing and program as it happens.               |
| `--for <TIME>`      | Stop the command after this long (`500ms`, `10s`, `2m`).                    |
| `--package <NAME>`  | Show only what this package did, with where (`app` for your own code).      |
| `--var <NAME>`      | Show only who read this variable, with where.                               |
| `--unused`          | List every variable of your env files that nothing read.                    |
| `--compare <A> <B>` | Show what trace file B does that A did not, and the other way round.        |

`--for` is for servers, in CI too: `envsift trace --check --for 30s -- npm start`. The command
runs without input and in a process group of its own. After the time it gets Ctrl-C, and
SIGTERM and SIGKILL five seconds apart if something stays; on Windows the whole tree is ended.
Being stopped this way counts as success. A run with `--for` proves nothing about what a package
does later than that.

`--package` and `--var` change what is shown and written with `--json` or `--summary`, not the
trace file. `--compare` reads two trace files (`--out` of earlier runs) and runs nothing.

Exit codes: the command's exit code. With `--check`, 1 when the command succeeded but a package
did something new, and 2 when there is no allow file. With `--save` or `--check`, 3 when no
Node.js, Python or Deno process besides the package manager could be traced, or when part of the
run could not be seen, for example when `npm test` runs Bun. An install (`npm ci`, `npm install`, `pnpm install`, `yarn`) is checked by
its install scripts, so one that runs none passes. Ctrl-C stops a server and the result follows.

`--json`: `{ traceFile, exitCode, needsReview, check?, saved?, allowFile?, stoppedAfterSeconds?,
...summary }`. The command's standard output then goes to stderr, so stdout holds one JSON document.
Use `--summary` to keep the command's output where it is. Feed the trace file to
`envsift report --trace <FILE>`.

```sh
envsift trace -- npm run dev
envsift trace --save -- npm test     # write .envsift/packages.toml, then commit it
envsift trace --check -- npm test    # in CI, for example after dependency updates
envsift trace --live --for 30s -- npm start
envsift trace --out before.jsonl -- npm test   # update a dependency, trace to after.jsonl
envsift trace --compare before.jsonl after.jsonl
```

#### Package watch

The allow file says which package may read which variable and start which program:

```toml
version = 1

[npm]
"@prisma/client" = ["DATABASE_URL"]
debug = ["*"] # may see every variable: list them, open an env file, start anything
esbuild = ["run:esbuild"] # may start the program esbuild with secrets

[python]
boto3 = ["AWS_SECRET_ACCESS_KEY"]
```

Only what is worth reviewing is recorded: secrets (well-known ones, and names like `*_TOKEN`),
your own variables from env files and `.env.example`, listing the whole environment, opening an
env file, and starting a program that gets secrets, also from an install script. Public
variables and plain settings such as `NODE_ENV` and `PORT` are left out. A shell that runs one
command counts as that command (`sh -c env` is `run:env`), a shell that runs several as
itself (`run:sh`), and a worker that runs code from a string, or has its own environment or
flags, as `run:worker`. What code from a string does in a worker counts for the package that
started it. `--save` adds and never removes, so delete the entries you no longer
want. A failed check names the package, version, file and line, the command that accepts it, and
the one that runs with [fake API keys](./agents.md#fake-keys) instead.

Not checked: code a bundler copies into your app's own output counts as your app (`next build`
does this, `next dev` keeps the package names); Next.js middleware and `runtime = "edge"`
routes read a copy of the environment that is not watched; printing `process.env` with
`console.log` or `util.inspect` is not seen; what a started program then does with the
variables; native programs and package managers are not packages; and Turborepo's strict mode
drops `PYTHONPATH` and `BUN_OPTIONS`, so Python tasks under it are not traced and Bun there goes
unnoticed (add `BUN_OPTIONS` to `globalPassThroughEnv`).
`structuredClone(process.env)` fails under the trace.

#### Why there is no `--block`

`trace` reports reads and does not stop them. A hook that refused one would run in the same process
as the value, and a package could still get it another way: from the env file, through a program it
starts, or with native code. A blocked run would look protected without being so, and the package
worth blocking is the one that would try.

For packages that do not hide, `--check` does the job: it fails as soon as one does something new,
and you look before you accept it. What keeps a key from a package is not giving the program the
key at all: [`envsift exec --fake-keys`](./agents.md#fake-keys) hands it fakes of the API keys in
your env files, and puts the real ones only into requests to their own service. Database addresses,
signing secrets and keys that are only in your shell stay real, and a package that opens an env file
itself still reads the real ones. Deno can also refuse a variable (`--deny-env=NAME`), for the whole program,
not for one package.

## Protect this machine and repository

### `envsift exposed`

```text
envsift exposed [--ai] [--roots <DIR>...] [--no-history] [--only <KIND>...] [--since <DAY>]
                [--ignore <ID>...] [--no-ignore]
envsift exposed --redact <ID>...
envsift exposed --restore <DIR>
```

Has your AI already seen your secrets? An offline scan of this machine that answers that and
finds the other places secrets lie around. It changes nothing but its own list of ignored
secrets, unless you ask it to take a secret out of your AI chats. Values are only ever shown
masked: of a key in a provider's format, at most its first four and last three characters; of a
password or a private key, nothing.

**AI coding tools.** Chats, pasted text, file copies, saved command approvals and MCP configs of
Claude Code, Claude Desktop, Codex, Cursor, Gemini CLI, OpenCode, Copilot and VS Code, Windsurf,
Aider, Continue, Zed, Cline and Roo Code, in your home folder and your projects. For each secret
it says which tool holds it, the project, the date, how it got there (you typed it, the agent
read a file, a command printed it) and whether an env file of yours still holds the same value.
It says a model provider has received a secret only when it is in a chat; what a tool keeps in
configs, logs and file copies is listed apart. VS Code's local history is no AI tool's and only
shows in the full scan. Tools change their formats, so finding nothing is not proof. Stores that
cannot be read (compressed ones, Windsurf's chat files) are named, so they do not count as
checked. Files over the size limit, paths your user cannot read and a search that hit its file
limit are counted too, and then there is no check mark for finding nothing. `--verbose` names the
first of those paths.

**The rest.** Shell profiles, shell and database client histories, cloud and package manager
configs (`~/.aws/credentials`, `~/.npmrc`, `gh`, Terraform, gcloud, Azure, Stripe, Vercel,
Wrangler and more), `~/.docker/config.json`, `~/.netrc`, `~/.pgpass`, `~/.my.cnf`, kubeconfig,
unencrypted SSH keys, git remotes and credentials with tokens, `.env*`, `.envrc` and Terraform
files under your code folders and linked git worktrees, downloads, and clipboard histories.

Keys are recognised by their provider format, by the name they are assigned to and by being a
copy of a value in one of your env files, also when encoded. Fake keys made by envsift are not
reported, nor are sample keys such as `AKIAIOSFODNN7EXAMPLE`. A link to an env file is no copy: only
the file it leads to is a place. Advice that several secrets have in common is said once, below them.

**AI agents.** When an AI agent runs `exposed`, it gets counts by kind of place and severity, and
no paths, lines, hosts or masked values: a list of places would be a map to your secrets. A person
sees everything in their own terminal.

| Flag               | Effect                                                                                                                                                     |
| ------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--ai`             | Only check what AI coding tools hold.                                                                                                                      |
| `--roots <DIR>...` | Folders to search for `.env` files. Default: the project folder plus `~/code`, `~/projects`, `~/dev`, `~/src`, `~/Developer` and `~/work` when they exist. |
| `--no-history`     | Skip shell history files.                                                                                                                                  |
| `--only <KIND>...` | Only report these kinds of places, such as `ai-chat,shell-history`. `--help` lists them.                                                                   |
| `--since <DAY>`    | Only report what was seen or changed since a day: `2026-11-03`, or `7d`. Chats say when; other places go by the file's date.                               |
| `--ignore <ID>...` | Leave secrets out from now on, by the id each has in the result. Refused to AI agents.                                                                     |
| `--no-ignore`      | Report the ignored secrets too.                                                                                                                            |
| `--redact <ID>...` | Take secrets out of the chats and file copies of your AI tools. Asks first. Refused to AI agents.                                                          |
| `--restore <DIR>`  | Put back what `--redact` took out, from the folder of its copies. Asks first. Refused to AI agents.                                                        |

**Ignoring.** An id is made from the value with a salt of your machine, so the list in envsift's
config folder (`ignored-secrets`) does not say what the values are. Delete a line there to see
that secret again. An ignored secret is listed again when an env file still holds it and an AI
tool's chat of a later day has it (a chat without dates goes by its file). `report --machine` and
the app leave ignored secrets out too, and say how many.

**Taking a secret out of AI chats.** Rotate it first: the provider of the model already has it,
and only a new key makes the old one useless. Then `--redact <id>` shows which files hold it and
how often, and asks before it writes `*` over each copy. It keeps a private copy of every file it
changes, in envsift's state folder, and prints the command that puts them back. Those copies still
hold the secret: delete them when you are sure. Until you do, every `exposed` lists them.

- Do it before the new value goes into your env files. A password that no env file holds any more
  is often not recognised.
- Chats, logs and file copies are changed. A file keeps its length and the time it was last
  changed, so a tool goes on adding to it, and rewinding to an earlier copy of a file writes the
  `*` back.
- Configs, saved approvals and databases (such as the chat stores of Cursor and VS Code) are left
  alone and named: change them in the tool.
- A file that changed since it was read, or that a running program has open, is left alone and
  named. Close your AI tools first.
- It works only in a terminal: there is no flag that says yes.

`CLAUDE_CONFIG_DIR`, `CODEX_HOME` and `COPILOT_HOME` are honoured. Exit codes: 0 when nothing is
found, 1 when something is.

`--json`: `{ score, exposures, files, roots, ai, fakes, ignored, skipped, skippedPaths }`. Each
exposure has an `id`, `locations` (`source`, `path`, `line`, and for AI tools `tool`, `project`,
`date`, `how`, `file`), `inUse`, `action` and, for one listed although ignored, `ignoredOn`.
`skipped` is `{ tooLarge, unreadable, cutShort }`. For an agent: `{ secrets, seenByAi, places,
severities, unreadableAiStores, ignored, skipped, note }`.

```sh
envsift exposed --ai
```

### `envsift guard`

```text
envsift guard install
envsift guard uninstall
envsift guard scan [PATH]
envsift guard allow <PATH[:LINE]>... [--reason <TEXT>]
envsift guard run <pre-commit|commit-msg|pre-push|post-merge|post-checkout>
```

Git hooks that keep secrets out of commits and pushes. `install` writes `pre-commit`,
`commit-msg`, `pre-push`, `post-merge` and `post-checkout` hooks that call `envsift guard run
<hook>`. It chains existing hooks, writes into `.husky/` or `core.hooksPath` when you use them,
and prints config to paste when Lefthook or the pre-commit framework manages your hooks.
`uninstall` removes only what envsift installed. If you installed the hooks with an earlier
version, run `install` again to add the new ones.

- `pre-commit` checks the lines the commit adds; in a merge, only those new against both sides.
  It **blocks** a **copy of a secret from a local env file**, also encoded, live provider keys,
  private keys, database URLs with a strong password for a remote host, and Google API keys and
  JSON web tokens that are not public or sample ones. A staged env file is judged by what it
  holds: blocked when it has a secret, a warning when it has only settings, and nothing when it is
  encrypted (dotenvx). It **warns**, and lets the commit through, about what it is not sure of:
  values that only their name marks as secret, copies of other generated values, public browser
  keys, provider keys in tests and stories, and private keys, tokens and database URLs in tests or
  documentation. In lock files, translations and vendored code only provider keys and env copies
  count; sample keys, ids and typed filler are left alone. UTF-16 files are read; what it cannot
  check (binary, over 10 MB or unreadable) is named.
- `commit-msg` blocks the same secrets in the commit message.
- `pre-push` checks the lines added by each commit that the remote does not have, so a secret
  that a later commit removed is still found, and names the commit. It reads the newest 500
  commits of a push and says when there are more. With the pre-commit framework only the first
  branch of a push is checked. `git push --no-verify` skips it once.
- A false positive: `envsift guard allow <path>:<line>` writes it to `.guard-allow` with a
  fingerprint of the value, so that the same value in that file is let through and a new one is
  not. Commit the file. `envsift:allow` on a line works too, also in env files. `git commit
  --no-verify` skips the check once. An AI agent cannot run `guard allow`, and when its commit is
  blocked it is told to ask the person instead.
- `guard allow` is for values that are not secrets: `.guard-allow` is committed and its salt is
  public, so a weak value in it can be guessed. Change a real secret instead of allowing it.
- Guard is a safety net, not a barrier against AI agents: one can still use `git commit
  --no-verify` or edit `.guard-allow` by hand.
- `post-merge` and `post-checkout` print variables that `.env.example` or the team files gained
  and your local `.env` lacks.

`guard scan` runs the same checks on every file git tracks or would add, in the repository or
below `PATH`, several at a time, and shows how far it is.

Exit codes: 0; `guard run pre-commit`, `commit-msg`, `pre-push` and `guard scan` exit 1 when
something is blocked.

`--json`: checks print `{ blocked, warnings, filesChecked, allowed, skipped, commitsNotChecked }`. A
finding of `pre-push` has the `commit` that added it. `guard install` and `uninstall` print `{
hooks: [{ hook, status, path }], byHand }`. `status` is `created`, `added` (to your own hook),
`updated`, `unchanged`, `removed` or `not-shell` (your own hook is no shell script, so nothing was
written). `byHand` is the file of Lefthook or pre-commit that you have to change yourself, or
`null`. `guard allow` lists the findings that it lets through.

```sh
envsift guard install
envsift guard scan
```

### `envsift panic`

```text
envsift panic [--file <PATH>] [-y]
envsift panic done <VARIABLE>...
```

For when an `.env` file was committed. Finds every env file (`.env*`, `*.env`, `.dev.vars*`) ever
committed on any ref or stash, including on branches that were merged and in merge commits, lists
the commits, authors and dates and the secrets in those blobs, prints the commands to purge them
(`git filter-repo` or BFG, force-push, what collaborators must do), warning first when there are
stashes, which the steps can delete, then walks you through a rotation checklist with revoke links.
Progress is saved in `.envsift/panic-state.json`, which it adds to `.gitignore` and says so. A shallow clone lacks older commits:
`panic` says so instead of calling the history clean. It never fetches, so for a partial clone it
says how many versions it could not read, and how to get them.

The purge commands rewrite a throwaway clone next to the repository (`<name>-purge.git`), so your
uncommitted work and env files stay where they are. When a remote has the files, the clone is of
the remote and is force-pushed back to it. Push work that is only here first, ask everyone not to
push until you are done (the force-push overwrites what they push), and take the protection off a
protected branch, then clone again. When several remotes have the files, each is cleaned from a
clone of its own; when only a tag leads to them, only `origin` (or the one remote) is, and `panic`
names the others to check. When nothing was pushed, the clone is of your folder and its branches
and tags are fetched back: run `git reset` in any other worktree that `panic` names.

For each file it also says, from this clone alone, which remote branches (as of the last fetch),
tags and local branches still lead to it, which of them still have a secret in their files, and
which leaked values an env file of yours still holds.

`panic done <VARIABLE>` ticks a secret off the checklist, or `path:VARIABLE` for one file only,
and warns when an env file still holds the committed value. An AI agent cannot run it, and `panic`
does not ask one what is rotated.

| Flag            | Effect                                                         |
| --------------- | -------------------------------------------------------------- |
| `--file <PATH>` | Look for one committed file. Default: every env file.          |
| `-y`, `--yes`   | Do not ask about each secret; print the checklist and save it. |

It judges a file by what it holds, as `guard` does. An env file with only comments or settings is
named as one in which no secret was found, not counted as a leak, and a link to an env file is left
out. With `--file` that file is shown whatever it holds.

Exit codes: 0 when no secret is found in an env file in history, 1 when one is or when a partial
clone lacks versions of such a file, and 1 for a `--file` that was committed.

`--json`: `{ files, harmless, commands, checklist, shallow }`. `harmless` are the paths of committed
env files in which no secret was found. Each file has `unread`, `reach`
(`{ pushed, tags, local, holding }`), and each of its `leaks` has `inUse`, the env file, when the
value is still there.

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

**Without an example file** it starts from the variables that the code reads and has no default for.
At the end it offers to write `.env.example` with their names and no values, so that the next person
gets them from there. An example file that is not complete works the same way: `setup` also asks for
a name that only the code has when the app stops without it, or when there are only a few of them,
and offers to add it to the example file. `envsift fix --only example` adds all of them. With
`--yes` or `--dry-run`, a name that is not in the example file only counts as missing when the app
stops without it.

Every answer is saved right away. Press Ctrl-C at any time and run `envsift setup` again to go on.
While it asks: Enter takes the suggestion or skips, Esc skips, `<` goes back, and `gen` makes a
random secret where one works, as long as the comment above the variable asks for (`must be 32
characters`).

A value is checked when you enter it. One that does not have the declared type is refused. When a
well known variable gets something that does not look like its usual value, such as a publishable
key for `STRIPE_SECRET_KEY`, or a key that works on live data, `setup` says so; Enter again uses the
value anyway. At the end it offers to check that the local databases and services answer.

**Stand-ins** are example values that are no real keys, such as `RESEND_API_KEY=resend-api-key`, and
passwords that everybody knows, such as `ADMIN_PASSWORD=password`, unless a local service takes
them. The app starts with them, so they are written like other values, and `setup` lists them: replace them
when you use what they are for. The next `envsift setup` asks for them; Enter keeps them.

Existing lines are never changed unless you name the variable with `--only`. If a variable gets a
value in the file while `setup` asks for it, that value stays and the question comes again. The file
is replaced in one step, so a full disk or a crash leaves the old one. `.env` is kept out of git,
and values in `.env.local`, `.env.development` and `.env.development.local` count as set. When the
file is a link that leads out of the project, `setup` asks before it writes there; with `--yes` it
stops, unless `--out` names the file. Passwords and other secrets are never printed.

**A file that is in git gets no values**, the same as with `envsift open --merge`. Many projects
have a `.env` with harmless values in git on purpose. When your framework loads a private file over
it, such as `.env.local`, the values go there, and `setup` says so. Otherwise it asks first; with
`--yes` it writes nothing and exits with 1, unless `--out` names the file.

**`--out` copies no values that nobody asked for.** What the app takes from another file already,
such as `.env.local`, can be a secret. So `setup --out new.env` does not write it, and says which
file has it. `envsift setup --out new.env --from .env.local` writes a full copy.

**In a repository with several apps**, `envsift setup` fills in the example file of the folder you
are in. At the root of a repository where each app has its own, it asks which ones to set up.
`--app web` picks one from anywhere, by name or folder, and `--all` takes every folder with an
example file, except tests and examples, or every app when there is no example file at all.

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
schemas, `ENV.fetch`, `${NAME:?}` in a Compose file, or a default next to every read, which makes a
variable optional); and the words in the example file ("optional", a heading such as "REQUIRED"). If
nothing says so and only a few variables are blank, it asks for all of them.

**Where values come from**, in order: `--from` files, team mode, `@from compose:<service>`,
`@generate`, a command in the comment (`openssl rand -base64 32`), the value in the example file, a
Compose service that fits the name and publishes its port, and a random value for well known
secrets. For a well known secret with a default in a Compose file (`${AUTH_SECRET:-secret}`), the
random value comes first. Placeholders such as `your-api-key` are not used; a secret with a
placeholder gets a random value when the comment or its name says how to make one. For a blank
variable the app does not need, guesses are only suggested, because a value can switch a feature on.
For the same reason, a variable that is in the env file without a value counts as left blank when
nothing says that the app needs it, and a value in the example file does not come back.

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
| `--dry-run`               | Show what `--yes` would write and what is still needed. Counts more than 12 values. Changes nothing.       |
| `--only <NAME>`           | Only these variables, also when they have a value. Separate names with commas; `*` matches any text.       |
| `--from <FILE>`           | Take values from another env file on this machine. Repeat it for more files.                               |
| `--check`                 | Check that the databases and services in the file answer. Only connects to this machine and sends nothing. |
| `--env <NAME>`            | Team environment to take values from. Default: `development`.                                              |
| `-i`, `--identity <FILE>` | SSH key or envsift identity that opens team values.                                                        |

Exit codes: 0; 1 when a value the app needs is still missing, when the file is in git and nobody can
be asked, or when `--check` finds a service that does not answer; 2 for bad input; 3 for errors.

`--json`: `{ app?, example, file, dryRun, written, filled: [{ name, source }], kept, keptIn,
missing: [{ name, reason, section?, docs? }], skipped, standIns, unlisted, gitignoreUpdated, checks?
}`. `source` is `file:<path>`, `team`, `compose:<service>`, `generated`, `default` or `input`.
`example` is `null` without an example file, `keptIn` are the files that have the values in `kept`,
`standIns` are values that are no real keys, and `unlisted` are names that the code needs and no
example file has. When the file is in git and nothing was written, `error` has `{ kind: "in_git",
message, why, next }`. With `--all` or several `--app`, there is one such object per env file in `{
files: [...] }`.

```sh
envsift setup --app web
envsift setup --dry-run
envsift setup --yes --from ../old-checkout/.env
envsift setup --only "STRIPE_*"
```

### `envsift drift`

```text
envsift drift [--vercel] [--netlify] [--cloudflare] [--railway] [--fly] [--github] [--env <NAME>]
              [--app <NAME|DIR>]
```

Shows which variables the platforms that run your apps lack, for each app and each environment, with
the command that adds each one. It only compares names. Some APIs send values along; envsift drops
them right away and never shows them.

Your repository says where it is deployed: each app is compared with the project that its own folder
is linked to, or that the root is linked to when there is one app. Without flags, every platform
that is found this way and whose token is set is asked. The others are listed with what is missing:
a token, or a link. A flag says that a platform has to answer.

| Flag           | Platform                    | Token                           | Project from                                                                           |
| -------------- | --------------------------- | ------------------------------- | -------------------------------------------------------------------------------------- |
| `--vercel`     | Vercel                      | `VERCEL_TOKEN`                  | `VERCEL_PROJECT_ID` and `VERCEL_ORG_ID`, `.vercel/project.json` or `.vercel/repo.json` |
| `--netlify`    | Netlify                     | `NETLIFY_AUTH_TOKEN`            | `NETLIFY_SITE_ID` or `.netlify/state.json`                                             |
| `--cloudflare` | Cloudflare Pages or Workers | `CLOUDFLARE_API_TOKEN`          | wrangler config, and `CLOUDFLARE_ACCOUNT_ID`                                           |
| `--railway`    | Railway                     | `RAILWAY_TOKEN` (project token) | the token, and `RAILWAY_SERVICE_ID` when no service has the name of the app            |
| `--fly`        | Fly.io                      | `FLY_API_TOKEN`                 | `FLY_APP` or `fly.toml`                                                                |
| `--github`     | GitHub Actions              | `GITHUB_TOKEN` or `GH_TOKEN`    | `GITHUB_REPOSITORY` or the `origin` remote                                             |

A name is _missing_ when an example file lists it and the code that runs in the app reads it, or
when the app does not start without it. Those of the second kind come first in the commands. The
code of an app is its own and that of the packages it uses, without tests, scripts and stories. When
an app has an example file of its own, one further up only counts for names that the app's own code
reads. Without an example file every name that this code reads counts, and when envsift finds no
read at all, every name in the example file of the app. A note says so then, or that nothing is
known. Names that the platform sets itself never do.

Some apps read their variables through an object of their own, such as `settings.read("JWT_SECRET")`.
A name from the app's own example file that its code only has as a word counts as missing too. Nobody
can tell whether it is a read, so the page lists these names in a line of their own: "Named in the
code, not read in a way EnvSift knows". Comments, docs, tests and config files do not count.

A schema that asks for a name in production only, as in
`process.env.NODE_ENV === "production" ? z.string() : z.string().optional()`, makes it one that the
app does not start without.

EnvSift cannot tell which feature an app is used with. When it asks for a name that you do not need,
write `# optional` above it in the example file.

A name that the code can do without is not missing. It is _optional_ (see
[`envsift scan`](#envsift-scan)), the code asks first whether it is there, as in
`if (process.env.SENTRY_DSN)`, or it is only compared with a value, as in `FLAG === "true"`. The
page counts these names and `--json` lists them. A comment or decorator in the example file that
calls such a name required makes it count, unless the code has a default.

A name is _extra_ when the platform has it but nothing in the repository mentions it. GitHub is
compared with the `secrets.X` and `vars.X` in `.github/workflows`.

Variables that a team shares (Vercel, Netlify, a GitHub organization) and those that `netlify.toml`,
`fly.toml` or a wrangler config sets count as present. A value for one git branch only does not. When
the token cannot read the shared ones, a note says that such a name can be listed as missing.

Every environment that is deployed and has variables is compared: production, preview and your own on
Vercel, the deploy contexts of Netlify, production and preview of Cloudflare Pages, and one Worker
per environment of a wrangler config. `development` on Vercel and `dev` on Netlify only feed local
tools, so they are compared when you ask for them with `--env <NAME>`. `--app` compares one app; in
the folder of an app this is the default.

Exit codes: 0 when nothing drifted, 1 when something did, 2 when no platform could be asked, 3 when
one, or a part of it such as one Worker, gave no answer. The other answers are still shown. A Worker
that is not deployed yet is a note.

`--json`: `{ drift, providers: [{ provider, app, target, foundIn, environment?, names, missing,
neededToStart, namedInCode, optional, extra, commands }], notChecked: [{ provider, app, foundIn?,
reason }], errors, notes }`, with one entry in `providers` for each environment. `errors` looks like
`notChecked`. `names` is a count, `neededToStart` lists those of `missing` that the app does not
start without, `namedInCode` those that the code only has as a word, and `commands` add what is
`missing`. Where a command needs the value, it has `<value>`.

```sh
VERCEL_TOKEN=<your-token> envsift drift --vercel --env production
```

### `envsift check`

```text
envsift check [--base <REF>] [--app <NAME|DIR>] [--markdown] [--github-comment]
```

The pull request check. It compares the working tree with the merge base of `--base` (default: the
pull request's base branch, or `origin`'s default branch) and reports:

- variables that code starts to read and that no example file (`.env.example`, `.env.schema`) or
  team file lists, with the example file they belong in and whether the app stops without them. In a
  repository with several apps that is the file of the app that reads them. A variable that moved
  to another file is not new, and an optional one (see [`envsift scan`](#envsift-scan)) can stay out.
- names in example files that lost their last reader, or were added without one. They are a warning
  and do not fail the check.
- new variables that `turbo.json` does not list for an app that reads them, as a warning.
- changed files that could not be read.
- platform drift, when platform tokens are set, see [`envsift drift`](#envsift-drift).

| Flag                | Effect                                                                                                              |
| ------------------- | ------------------------------------------------------------------------------------------------------------------- |
| `--base <REF>`      | Git ref to compare with.                                                                                            |
| `--app <NAME\|DIR>` | Only what one app runs, by package name or folder. Inside an app this is the default.                               |
| `--markdown`        | Print the text of the pull request comment.                                                                         |
| `--github-comment`  | Create or update one pull request comment per app (needs `GITHUB_TOKEN`, `GITHUB_REPOSITORY`, `GITHUB_EVENT_PATH`). |

In GitHub Actions it also adds annotations to the changed lines and writes the markdown to the job
summary.

Exit codes: 0 when the check passes, 1 when a new variable is undocumented or a platform drifted, 2
outside a git repository or when the base is not found, 3 in a partial clone that lacks files of the
base. `git fetch --refetch --no-filter` loads them; `check` lets git do that only in a CI job.

`--json`: `{ app, base, baseRef, example, changedFiles, variables: [{ name, file, line, context,
apps, documented, optional, example, required, notInTurbo }], stale: [{ name, file, line }], drift,
driftErrors, driftNotes, unreadable: [{ file, reason }], passed }`. A variable is missing when it is
neither `documented` nor `optional`.

The [GitHub Action](./github-action.md) runs this command on pull requests.

```sh
envsift check --base origin/main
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
