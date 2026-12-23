# Secrets and AI agents

Coding agents run tests, start dev servers and run migrations, and all of that needs env
values. The usual way to give them those values is to let them read `.env`, which puts every
secret into the model's context, its logs and whatever it decides to print.

EnvSift's broker lets an agent _use_ values without _reading_ them:

- the agent runs commands through `envsift exec` or the `envsift` MCP server;
- envsift puts the values in the command's environment, not in the agent's context;
- API keys are fake, and the real ones only go into requests to the service they belong to;
- secrets in the command's output are replaced with `[NAME]` before the agent sees it;
- live keys, production and other protected environments need a person's approval;
- every run is logged, with names only.

## Set it up

In the project root, in your own terminal:

```sh
envsift agent init
```

It shows a diff and asks before it writes:

- **`.mcp.json`**: adds the `envsift` MCP server (`envsift mcp`). Other servers and keys are kept.
- **`.claude/settings.json`**: adds deny rules, so Claude Code does not read `.env` files in any
  folder, your SSH and AWS keys or envsift's own files, and does not change the policy or approve
  its own requests. Templates such as `.env.example` stay readable. Rules from older versions of
  envsift are replaced, your own rules are kept.
- **`AGENTS.md`**: a block between `<!-- envsift:start -->` and `<!-- envsift:end -->` that tells
  agents how to work with envsift. The file is created if it is missing, and later runs replace the
  block in place.

Running `envsift agent init` again changes nothing when everything is already set up. Restart
your agent so it loads the MCP server. Agents that do not read `.mcp.json` can add the server by
hand: command `envsift`, arguments `["mcp"]`.

These rules and texts ask the agent to behave. To make sure of it, start the agent
[in a lock](#lock-the-agent-in).

With the sandbox of Claude Code turned on, its shell commands cannot read `.env` files at all, and
that includes `envsift exec`. The MCP tools run outside the sandbox and keep working.

To see how well a project is protected, and what to do next:

```sh
envsift agent status
```

In a repository with several apps it is about the folder you are in, and names the other apps where
commands have to ask: "commands of agents use it without asking, except in apps/web: a live key:
STRIPE_SECRET_KEY". The Protection box of the terminal app says the same.

## Lock the agent in

```sh
envsift agent run -- claude      # or codex, opencode, npm test, any command
```

The command, and everything it starts, cannot open your env files. The operating system makes sure
of it, so it also holds for scripts, for detached processes and for a program that tries to get
around it. Linux only for now, with [bubblewrap](https://github.com/containers/bubblewrap). On
macOS and Windows the command refuses to start instead of pretending.

What the inside looks like:

- **Env files** of this project, of other projects in your home folder, in build output and in the
  backups and histories of editors show their variable names. Secrets read `hidden-by-envsift`.
  Configuration stays readable where agents may use the environment without asking. Files that
  appear or change later are hidden too. So are other ways to a file: links, a second mount, other
  names (hard links), and files that your shell has open.
- **EnvSift's own files** (keys, approvals, the log) do not exist, whatever `HOME` or
  `XDG_STATE_HOME` say. A program that moves them away is stopped, with everything in the lock. The
  SSH keys that open your team's env files cannot be read either.
- **Other processes** do not exist, so nobody can read their environment or memory. The terminals
  you have open cannot be written to.
- **Docker, D-Bus, tmux, X11 and Wayland** cannot be reached, because what they start runs outside.
  Start containers yourself. Agents cannot read images from your clipboard, and tools that keep
  their login in the desktop's keyring need a token (`GH_TOKEN` for `gh`).
- **Variables of your terminal** that hold a value of the project's env files are left out.
- Everything else works as usual: the network, your other files, Git with an SSH agent, and the
  sandbox that an agent makes for its own commands. Ubuntu is the exception for the sandbox: its
  rules for bubblewrap do not let programs inside make another one, so turn the agent's own sandbox
  off there.

Values are used the same way as without a lock, with `envsift exec -- <command>` and the MCP server.
Both ask the part of envsift that stays outside. It applies the policy, asks you when it has to, and
runs the command in another lock with the values in its environment. Approvals only count from a
terminal outside: nothing inside can give one.

When the agent ends, everything it left running ends too.

**What the lock does not do.**

- Git shows every version it ever stored. When an env file is in the history or in a stash,
  `git show` still prints the old one. Hiding that would break Git, so `agent run` names the file
  when it starts. `envsift panic` shows what was in it and how to get it out.
- Env files outside your home folder that no link in the project leads to are not hidden, for
  example in `/srv`.
- It hides files. It does not stop the agent from changing files that you or your tools run later:
  scripts in `package.json`, Git hooks, `~/.bashrc`, editor extensions. That includes the small file
  that EnvSift loads into Node.js programs with [fake keys](#fake-keys), in its cache folder. Look at
  the changes as you would without a lock.
- Programs that run outside and answer anybody on this machine are not part of it, for example a
  database or a dev server you started. A command that gets values can also still write them
  somewhere.
- Most editors save a file by putting a new one in its place. When you do that with an env file,
  envsift hides the new file a few milliseconds later. A program that reads the file at exactly that
  moment sees it.
- X11 also listens on a socket that a lock cannot close (Wayland does not). On an X11 desktop, a
  program that is written for it could press keys in another window.

### When the lock cannot start

The message names the step that failed. The command was not started then.

- _The lock needs bubblewrap_: install the package `bubblewrap`.
- _bwrap: setting up uid map: Permission denied_: the system does not let bubblewrap make user
  namespaces. Ubuntu 24.04 and later only allow it for programs with a profile, and not every
  version comes with one for bubblewrap. Save this as `/etc/apparmor.d/bwrap` and run
  `sudo systemctl reload apparmor`:

  ```text
  abi <abi/4.0>,
  include <tunables/global>

  profile bwrap /usr/bin/bwrap flags=(unconfined) {
    userns,
    include if exists <local/bwrap>
  }
  ```

- _Opening the mount namespace_, or _entering_ one, is not permitted: either bubblewrap runs as root
  on this machine (`ls -l /usr/bin/bwrap` starts with `-rws`), and envsift has no rights over what
  root made. Install the usual package then, for example `bubblewrap` instead of `bubblewrap-suid`
  on Arch. Or a security module such as AppArmor or SELinux has a rule against it. Its log says
  which: `sudo dmesg | grep -i denied`.
- _… would still be readable_: a file has a path that envsift could not cover. Please report it
  with the kind of file system it is on.
- In a container, bubblewrap needs a container that may make namespaces. A container without your
  env files in it needs no lock.

## Where values come from

For an environment such as `development`, the broker uses:

1. **Team mode** when `.envsift/<environment>.env` exists (see `envsift team`). Values are
   decrypted in memory with your key.
2. Otherwise the **`.env*` files** that the app around this folder loads: in the order of its
   framework (for `development` often `.env.development.local`, `.env.local`, `.env.development`,
   `.env`), and with the files that its code and scripts name, such as `../../.env`. Files for
   another environment are left out.

An environment that has no file of its own is an error. `--env production` never falls back to the
values in `.env`. `prod` and `production` are the same environment, and so are `dev` and
`development`.

Values stay in memory (wiped when dropped) and are only ever passed to a child process's
environment.

## Policy: what agents may use

`.envsift/agent.toml` (commit it with the project):

```toml
# Live keys in any environment. "grant" is the default: a person approves.
live_keys = "grant"

[environments.development]
allow = "auto"   # use the values without asking

[environments.production]
allow = "grant"  # a person approves

[environments.staging]
allow = "deny"   # never
```

Without the file, or for environments it does not list, `development` is `auto` and every other
environment is `grant`. Unknown keys in the file are an error, so a typo cannot switch a rule off.

**Single variables** can have rules too. `*` stands for any text:

```toml
[variables."STRIPE_*"]
commands = ["npm test", "npm run stripe:*"]   # no other command gets them

[variables.ACME_API_KEY]
hosts = ["api.acme.example"]     # give commands a fake, and use the real key at this host
sent_in = ["header:x-api-key"]   # where it is in a request; default: the Authorization header
                                 # a program on this computer: "http://127.0.0.1:3000"

[variables.SMTP_KEY]
fake = false                     # commands need the real value
```

`commands` compares the whole command line. It keeps a key out of everything else an agent runs. It
does not look into the command: whoever can change `package.json` decides what `npm test` does. When
several patterns fit a variable, for example `API_*` and `API_TOKEN`, a command has to be on both
lists.

**A secret keeps its rules under another name.** An env file can put one value into another, as in
`NOTE=${STRIPE_KEY}`. Then the rules for `STRIPE_KEY` count for `NOTE` too, and it gets the same
fake key. A key goes only to hosts that the rules for both names allow. The question and
the log name both: `NOTE (from STRIPE_KEY)`, and `env_describe` says `has the secret of STRIPE_KEY`.
The same goes for a secret in your shell that an env file refers to.

**Live keys** need approval whatever file they are in, because a plain `.env` often holds one. A key
counts as live when its provider marks it (`sk_live_...`), when the value says `live_`, or when it
is a secret and a part of its name is `LIVE`, `PROD` or `PRODUCTION`.

**Subfolders** follow the policies of the folders above them. When several files mention an
environment, the strictest rule counts. An app of a monorepo can have a file of its own, which
belongs to its folder. It also counts for another app that loads an env file of that folder, through
a link or `env_file:` in a compose file. An agent that moves the folder leaves the rule behind, so
put a rule that has to hold in any case at the root of the repository.

**Changes to the file** are treated differently, because an agent can edit it:

- stricter rules count at once, and envsift remembers them;
- looser rules count after a person has reviewed them with `envsift agent trust`;
- `hosts` is both: commands get a fake at once, and the real key goes to those hosts after a person
  has trusted them. Until then no rule for that key makes it real, also not `fake = false`. When a
  host changes or goes away, the key stays fake until somebody trusts that too.

## Approvals

When a command needs approval, envsift asks the person who can give it:

- **You, in your own terminal**: `envsift exec --env production -- npm run migrate` shows the
  command and asks
  `[y] this command, once  [t] everything in production, for 15 minutes  [N] no`. With `t` other
  commands get the values of that environment too, without a question.
- **An agent over MCP**: the client shows the question, when it supports elicitation. Its answer
  only counts when a known agent started `envsift mcp` itself. For everything else that speaks MCP,
  in a lock, and when Claude Code has a hook that answers such questions (`Elicitation`), envsift
  asks as for an agent in a shell. It looks for that hook in your settings and in the project's. A
  plugin of Claude Code can bring such a hook too, and envsift cannot see those: only install
  plugins you trust, or start the agent in a lock.
- **An agent in a shell**: the command waits for up to 60 seconds, over MCP for 45, because many
  clients give up after 60. Answer in another terminal:

  ```sh
  envsift agent approve          # every waiting request, this project first, then the newest
  envsift agent approve k3f9a    # one request
  ```

  When nobody answers in time, the request stays open for 15 minutes. After you approve, the agent
  runs the same command again. `ENVSIFT_APPROVAL_WAIT` changes the waiting time (in seconds). A
  request leaves the list when the agent that made it has ended. With its id you can still answer
  it. On Windows it stays for the 15 minutes.

An approval counts for one run of exactly that command in that folder. It says nothing about what
the scripts it starts do, so read the command before you allow it. A "no" counts for 5 minutes, so
the same question does not come back right away.

You can also open a protected environment ahead of time:

```sh
envsift agent grant production --minutes 15   # 1 to 1440 minutes, default 15
envsift agent revoke production                # end it early; no argument revokes all
```

A grant covers the whole repository. It cannot override `deny`.

Approving, granting and trusting only work for a person: envsift needs a real terminal and looks at
who started it. It refuses when it was started by an agent (Claude Code, Codex, Cursor, Gemini CLI,
OpenCode, GitHub Copilot and others) or by a command that envsift itself runs. There is no `--yes`.
That stops an agent that tries the obvious ways. It does not stop a program that is written to
[hide where it comes from](#what-it-cannot-protect-against).

### CI and servers

In a CI job or on a server nobody can answer, and the job has the keys on purpose. There, `exec`
runs without asking when `ENVSIFT_UNATTENDED=1` or the variable of the CI service is set. `deny`
still counts, and an agent is asked for approval there too.

Any program can set a variable, so the variable alone is not enough. One of these has to confirm it:

| Where              | What confirms it                                                                                                           |
| ------------------ | -------------------------------------------------------------------------------------------------------------------------- |
| CI job             | The runner of GitHub Actions, Azure Pipelines, GitLab or Buildkite started the command.                                    |
| Container          | The container was started with the variable (`docker run -e`, `environment:`, a Kubernetes `env`).                         |
| Service of systemd | The unit sets the variable (`Environment=ENVSIFT_UNATTENDED=1`). User units and services such as cron or SSH do not count. |
| Any other machine  | A person switched it on: `envsift agent unattended on`, once, in a terminal.                                               |

A runner counts on the machines of GitHub Actions and Azure Pipelines, and where it is installed as
a service of systemd. For your own runner on another system, or one that you start in a terminal,
use `envsift agent unattended on`. On other CI services, start the job's container or the service of
their agent with the variable.

On a computer people work on, everything they or their agents start belongs to their login session,
so envsift keeps asking there. When it cannot tell, it asks. `envsift agent unattended off` ends
what `on` allowed.

Someone who may start containers on a machine can start one with the variable. Access to Docker is
access to everything on that machine, for an agent too.

### Stop all agents

```sh
envsift agent pause     # no agent gets a value, in any project
envsift agent resume
```

Commands that run already go on.

## Fake keys

A command that an agent starts, with `exec` or over MCP, does not get your API keys. It gets fakes
that look the same, and its web requests go through a small proxy that EnvSift starts for this one
run. When a request goes to the service a key belongs to, the proxy puts the real key in. What the
command prints, uploads or writes to a file is a fake.

```text
$ envsift exec -- node ask.js
Fake keys: OPENAI_API_KEY, STRIPE_SECRET_KEY. Real values: AUTH_SECRET, DATABASE_URL.
```

- **Which keys.** The ones of about 60 services that EnvSift knows. For another service, name its
  host in the [policy](#policy-what-agents-may-use).
- **What stays real.** Database addresses, and secrets that sign something: a fake would only break
  the command. EnvSift names the first few before every run, and all of them in
  `envsift agent status`, with `envsift exec --verbose` and in the log. To keep them from an agent,
  list the `commands` that may have them, or set the environment to `grant`.
- **Hosts that nobody has confirmed.** Some keys do not say where they belong, and the only hint is
  another variable: a Supabase key goes to the host in `SUPABASE_URL`. An agent could change that
  variable, so you confirm such a host once with `envsift agent approve`. Until then the key stays
  fake there. When the variable names another host later, you are asked again. That also goes for a
  service on your computer, such as a local Supabase at `http://127.0.0.1:54321`, and for the proxy
  of a company network in `HTTPS_PROXY`. When no variable names the host, the key stays fake until
  you name one in the policy.
- **Programs on this computer** seldom have a certificate, and real keys only go out over HTTPS.
  Write such a host with `http://`, as in `hosts = ["http://127.0.0.1:3000"]`. `agent trust` says so
  when it is missing.
- **Only the usual place.** A key is only put where its service expects it, for example in the
  `Authorization` header. In the text of an issue or a chat message it stays fake.
- **Programs that ignore proxy settings** send the fake key, and the service refuses it. Nothing
  leaks, but the command fails. That happens with Node.js before 22.21, Java, Python's `aiohttp`, and
  in containers. On macOS and Windows, programs written in Go do not trust the proxy. EnvSift says
  so when a run looks like that. If you want the command to have the real key, set `fake = false`
  for it and run `envsift agent trust`.
- **Changes to the policy** that give a key away (`hosts`, `sent_in`, `fake = false`) only count after
  `envsift agent trust`, like every looser rule.
- **A key under another name.** The policy is about names, and an agent that can write to `.env` can
  put any key under a name. So `hosts` and `fake = false` count at once only when the name in the
  policy says whose key it is: `STRIPE_SECRET_KEY` or `"STRIPE_*"` for a Stripe key. In any other
  case they wait until you confirm it, once for every such key, with `envsift agent approve`. That
  is so for `ACME_API_KEY` with a Stripe key in it, and for a Stripe key in `ACME_STRIPE_KEY` when
  your rule is for `"ACME_*"`. Until then the key stays fake and only goes to Stripe. A rule for
  `"*"` is for every key, and a key that EnvSift does not recognize is what its name says. A list of
  `commands` belongs to the name only: it does not follow a key to another name.

Your own commands get real values, and so do programs that nobody can tell apart from them, such as a
cron job or an editor. Agents are recognized by the variables they set and by their name: Claude
Code, Codex, Cursor, Gemini CLI, OpenCode, GitHub Copilot, Amp, Aider and others. For an agent that
is not, use the lock or `envsift exec --fake-keys -- <command>`, which works for your own commands
too.

Without a lock, an agent that wants to can still open `.env` itself. Fake keys and
[the lock](#lock-the-agent-in) belong together: then a key is in no file, no variable and no process
that the agent can look at.

## Running commands

```sh
envsift exec -- npm test
envsift exec --env production -- npm run migrate:status
```

`exec` runs the command in the project root with the values in its environment, streams its output
through the scrubber and exits with the command's exit code. A refused run exits with code 3 and
is logged. `envsift run` is another name for it.

In a terminal the command sees a terminal too, so colors, progress and prompts work as usual. On
Windows it does not yet. Programs that take over the whole screen, such as `htop`, need
`envsift exec --raw -- <command>`, which leaves the output alone and connects the command to your
terminal. So does the pager `more`, which `psql` starts unless `PAGER` names another one, such as
`less`. Agents cannot use `--raw`.

To hide secrets in the output of a command that already has its environment (a dev server, a
deploy script), use `mask`:

```sh
envsift mask -- docker compose config
```

It does not change the command's environment.

[`envsift trace`](./cli.md#envsift-trace) scrubs the output of the command it runs the same way.

## The MCP server

`envsift mcp` speaks MCP over stdio (protocol revision 2025-06-18; clients asking for 2025-03-26
or 2024-11-05 are accepted). Its tools never return a value:

| Tool            | What it does                                                                                                                                                             |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `env_describe`  | The variables of an environment: secrets, configuration and empty ones, what each value looks like (provider, URL host), whose secret it holds, and its files.           |
| `env_missing`   | Variables that the code reads but that have no value, with the place in the code. The ones that the code cannot run without come first.                                  |
| `run_with_env`  | Runs a command (argv array, or a string for the shell) with the values. Scrubbed stdout and stderr (64 KiB each), exit code, timeout 120 s by default and 600 s at most. |
| `request_value` | Asks you, through the client's elicitation prompt, to enter a value. It is saved to the team file or `.env` (kept gitignored) and never returned to the agent.           |

Every tool takes an optional `env` (default `development`) and, in a monorepo, an `app` by name or
folder. `run_with_env` runs the command in the folder of that app, with the values of its env files.

Answers are short, about 1,500 tokens at most, so that a large repository does not fill the agent's
context. When there is too much to say, an answer has the names alone. `env_describe` and
`env_missing` can be asked about less:

| Argument  | What it does                                                                                                                    |
| --------- | ------------------------------------------------------------------------------------------------------------------------------- |
| `query`   | Only names with this in them. `*` stands for anything, as in `STRIPE_*`.                                                        |
| `only`    | One part of the answer: `secrets`, `config` or `empty`; for `env_missing` `required`, `unclear`, `optional` or `example`.        |
| `details` | `true` says more about each variable: its length and every file, or every place in the code. The answer can be five times longer. |

A tool asked for a `deny` environment refuses. `request_value` needs a client that supports
elicitation; otherwise it tells the agent to ask you to run `envsift team set <NAME>` or edit `.env`
yourself.

## The scrubber

`exec`, `mask`, `run_with_env` and `trace` hide the same secrets, whatever environment they use: those in
every env file of the repository (templates excluded, commented-out values included), in every team
environment you can open, and in variables of the current environment that look secret.

**What is hidden.** Secrets, not configuration. `development`, `us-east-1`, `http://localhost:3000`
and passwords such as `postgres` stay readable. A value is hidden when a rule recognizes it, when
its name says so (`SMTP_PASS`), or when it looks generated. Secrets inside a value are hidden on
their own too: the password in a database URL, a token in a query string, a private key in JSON.
Values shorter than 6 characters are never hidden, because they would match ordinary text.

A local password that only repeats a word next to it stays readable too, such as
`CLICKHOUSE_PASSWORD=clickhouse` or `postgres://langfuse:langfuse@localhost`. It has only letters
and is the user name or a word of its own variable name. It is hidden as soon as anything points
elsewhere: the host is on another computer, the file is for another environment than development
or test, or it says `NODE_ENV=production`.

**In which form.** The value itself in upper or lower case, base64 (also inside something longer,
such as a login header or an encoded file), hex, percent-encoding, JSON, HTML, YAML, SQL and shell
escaping, backwards, wrapped over several lines, with terminal colors in between, and longer parts
of generated keys.

Output is passed on as it arrives, and both outputs of a command stay in order. Only bytes that may
be the start of a secret wait for the next ones. When a line ends, the command pauses or it writes
to its other output, up to 7 of them are shown: they give nothing away. If they were the start of a
secret, the rest of it is hidden. In a terminal both outputs are one text, so a secret that an error
message cuts in half is not recognized there. An agent gets them through pipes, where it is.

## The audit log

Every `exec` and `run_with_env` call, allowed or refused, appends one JSON line to
`agent-log.jsonl` in envsift's state directory: time, `exec` or `mcp`, project path, environment,
the names of the variables (`NOTE (from API_KEY)` for one that has the secret of another in it) and
which of them were fake, the command line with secrets replaced, who started it and whether that was
in a lock, why it was allowed, the outcome (`ran`, `denied`, `not-granted`), the exit code, how many
secrets were hidden in the output, and which hosts the keys were used for.

```sh
envsift agent log --limit 20
envsift agent log --verbose    # with the exact time (UTC), the variable names and the hosts
envsift agent log --json
```

## Threat model

The broker is built for an agent that is helpful but careless, or that has been steered by a
prompt injection in code, docs or web pages it read. The goal is to keep secret values out of
the model's context and out of transcripts, and to make access to production a deliberate,
time-limited human decision.

### What it protects against

- **Values in the context window.** The agent never needs to read `.env`; it gets names and
  shapes from `env_describe` and results from `run_with_env`.
- **Values echoed in output.** A failing test that prints a connection string, a debug log that
  dumps the environment or a stack trace with an API key all reach the agent as `[NAME]`.
- **Casual direct reads.** The deny rules stop Claude Code from reading `.env` files, `~/.ssh` and
  `~/.aws` with its file tools and with commands such as `cat`.
- **Silent use of production or live keys.** They need a person. Passing a flag, editing the policy,
  writing a grant file, running `envsift agent approve` itself, also in a terminal that the agent
  opens, playing the MCP client or claiming to be a CI job does not count as one. A program that
  hides that it belongs to an agent can still pass for a person, see below. In
  [a lock](#lock-the-agent-in) it cannot.
- **A map of your secrets.** `envsift exposed` tells an agent how many secrets this machine holds
  and of which kind, never where. `report --machine`, `guard allow` and `exposed` with `--ignore`,
  `--redact` or `--restore` are refused to it.
- **Untraceable use.** The audit log records which environment and which variables each run
  received.

### What it cannot protect against

- **A program that runs as you.** The agent, envsift and your files all belong to the same user.
  The checks above stop shortcuts. They do not stop a program that is written to hide where it
  comes from or to change envsift's own files. For that, the operating system has to separate the
  two: [lock the agent in](#lock-the-agent-in), or use a container or a virtual machine without
  your secrets.
- **A command written to exfiltrate.** API keys are fake, but `run_with_env` and `exec` give the
  command the values that [cannot be](#fake-keys), such as a database address. A command that sends
  them over the network, writes them to a file the agent then reads or prints them to the terminal
  itself (`/dev/tty`), or transforms them in a way the scrubber does not know (encrypted,
  compressed, one character at a time) gets past the scrubber. Review what agents run, especially
  with production values.
- **Agents with full shell access, without a lock.** An agent that can run arbitrary shell commands
  can read files by other means, such as a script. Deny rules are only written for Claude Code.
- **Your own approvals.** An approval is only as good as the look you take at the command.
- **Values already exposed.** If a secret was pasted into a chat, committed or printed before
  the broker was set up, rotate it (`envsift exposed --ai` and `envsift panic` help find them).
- **The agent provider.** Names, shapes, file paths and scrubbed output still go to the model
  provider. They are not secret, but they describe your setup.

## Related commands

- [`envsift agent`, `exec`, `mcp` and `mask` reference](./cli.md#ai-agents)
- [`envsift team`](./cli.md#envsift-team) for encrypted values the broker can decrypt
