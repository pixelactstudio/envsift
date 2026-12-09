# Secrets and AI agents

Coding agents run tests, start dev servers and run migrations, and all of that needs env
values. The usual way to give them those values is to let them read `.env`, which puts every
secret into the model's context, its logs and whatever it decides to print.

EnvSift's broker lets an agent _use_ values without _reading_ them:

- the agent runs commands through `envsift exec` or the `envsift` MCP server;
- envsift puts the values in the command's environment, not in the agent's context;
- secret values in the command's output are replaced with `[NAME]` before the agent sees it;
- production and other protected environments need a person's approval;
- every run is logged with names only.

## Set it up

In the project root, in your own terminal:

```sh
envsift agent init
```

It shows a diff and asks before it writes:

- **`.mcp.json`**: adds the `envsift` MCP server (`envsift mcp`). Other servers and keys are kept.
- **`.claude/settings.json`**: adds deny rules so Claude Code cannot read secrets directly:
  `Read(./.env*)`, `Read(~/.ssh/**)`, `Read(~/.aws/**)`, `Bash(cat .env*)`, `Bash(printenv*)`
  and `Bash(envsift agent grant*)`.
- **`AGENTS.md`**: a block between `<!-- envsift:start -->` and `<!-- envsift:end -->` that tells
  agents to use `envsift exec` and the MCP tools, never to read `.env*` files, never to ask for
  secrets in chat and never to run `envsift agent grant`. The file is created if it is missing,
  and later runs replace the block in place.

Running `envsift agent init` again changes nothing when everything is already set up. Restart
your agent so it loads the MCP server. Agents that do not read `.mcp.json` can add the server by
hand: command `envsift`, arguments `["mcp"]`.

## Where values come from

For an environment such as `development`, the broker uses:

1. **Team mode** when `.envsift/<environment>.env` exists (see `envsift team`). Values are
   decrypted in memory with your key.
2. Otherwise the project's **`.env*` files**, in the detected framework's load order (for
   `development`: `.env.development.local`, `.env.local`, `.env.development`, `.env`, as the
   framework defines it).

Values stay in memory (wiped when dropped) and are only ever passed to a child process's
environment.

## Policy: which environments agents may use

`.envsift/agent.toml` (commit it with the project):

```toml
[environments.development]
allow = "auto"   # use the values without asking

[environments.production]
allow = "grant"  # only while a person's grant is active, or after approval over MCP

[environments.staging]
allow = "deny"   # never
```

Without the file, or for environments it does not list, `development` is `auto` and every other
environment is `grant`.

## Grants

A person, not the agent, opens a time-limited window for a protected environment:

```sh
envsift agent grant production --minutes 15   # 1 to 1440 minutes, default 15
envsift agent revoke production                # end it early; no argument revokes all
```

A grant is a file (mode 0600) in envsift's state directory, keyed by a hash of the project's
absolute path, so a grant for one project does not open another. A grant cannot override
`deny`. Over MCP, when the client supports elicitation, `run_with_env` can instead ask you to
approve a single run of a protected environment.

## Running commands

```sh
envsift exec -- npm test
envsift exec --env production -- npm run migrate:status
```

`exec` checks the policy, loads the values, runs the command in the project root with the
values in its environment, streams its output through the scrubber and exits with the command's
exit code. A refused run exits with code 3 and is logged.

To hide secrets in the output of a command that already has its environment (a dev server, a
deploy script), use `mask`:

```sh
envsift mask -- docker compose config
```

`mask` hides every value from the project's env files, every team environment you can decrypt
and variables of the current environment whose name or value looks secret. It does not change
the command's environment.

## The MCP server

`envsift mcp` speaks MCP over stdio (protocol revision 2025-06-18; clients asking for 2025-03-26
or 2024-11-05 are accepted). Its tools never return a value:

| Tool            | What it does                                                                                                                                                             |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `env_describe`  | Variable names of an environment with the shape of each value (kind, provider, length, URL host), the files that define it and whether it looks secret.                  |
| `env_missing`   | Variables the code reads or `.env.example` lists that the environment does not define, with where they are used.                                                         |
| `run_with_env`  | Runs a command (argv array, or a string for the shell) with the values. Scrubbed stdout and stderr (64 KiB each), exit code, timeout 120 s by default and 600 s at most. |
| `request_value` | Asks you, through the client's elicitation prompt, to enter a value. It is saved to the team file or `.env` (kept gitignored) and never returned to the agent.           |

Every tool takes an optional `env` (default `development`). A tool asked for a `deny`
environment refuses. `request_value` needs a client that supports elicitation; otherwise it
tells the agent to ask you to run `envsift team set <NAME>` or edit `.env` yourself.

## The scrubber

`exec`, `mask` and `run_with_env` share one streaming scrubber. Each value of 6 bytes or more is
replaced with `[NAME]` in its raw form and in the encodings a program is likely to print:
base64 and base64url (padded and unpadded), lower- and uppercase hex, percent-encoding and JSON
string escaping. It works across chunk boundaries, so a value split between two writes is still
caught, and streaming gives the same result as scrubbing the whole output at once.

## The audit log

Every `exec` and `run_with_env` call, allowed or refused, appends one JSON line to
`agent-log.jsonl` in envsift's state directory: time, `exec` or `mcp`, project path,
environment, the variable names given to the command, the program (argv[0] only, never the
rest of the command line), the outcome (`ran`, `denied`, `not-granted`) and the exit code.

```sh
envsift agent log --limit 20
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
  dumps the environment or a stack trace with an API key all reach the agent as `[NAME]`,
  including common encodings of the value.
- **Casual direct reads.** The deny rules stop Claude Code from reading `.env*`, `~/.ssh` and
  `~/.aws` and from running `cat .env*` or `printenv`.
- **Silent production use.** Production needs a grant from a person, or a per-run approval
  prompt, and the agent is told not to grant itself (and denied the command in Claude Code).
- **Untraceable use.** The audit log records which environment and which variables each run
  received.

### What it cannot protect against

- **A command written to exfiltrate.** `run_with_env` and `exec` give real values to the
  command. A command that sends them over the network, writes them to a file the agent then
  reads, or transforms them in a way the scrubber does not know (reversed, split, encrypted,
  compressed) gets past the scrubber. Review what agents run, especially with production values.
- **Short values.** Values shorter than 6 bytes are not scrubbed, because they would match
  ordinary text.
- **Agents with full shell access.** Deny rules are only written for Claude Code, and only cover
  the listed patterns. An agent that can run arbitrary shell commands can read files by other
  means (`less .env`, a script, `envsift open`). The broker raises the bar; it is not a sandbox.
  Run untrusted agents in a container or VM without your secrets mounted.
- **Your own terminal.** Grants and approvals are only as good as the person giving them. An
  approval prompt shows the command; read it before you allow it.
- **Values already exposed.** If a secret was pasted into a chat, committed or printed before
  the broker was set up, rotate it (`envsift exposed` and `envsift panic` help find them).
- **The agent provider.** Names, shapes, file paths and scrubbed output still go to the model
  provider. They are not secret, but they describe your setup.

## Related commands

- [`envsift agent`, `exec`, `mcp` and `mask` reference](./cli.md#ai-agents)
- [`envsift team`](./cli.md#envsift-team) for encrypted values the broker can decrypt
