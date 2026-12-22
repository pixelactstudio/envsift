/**
 * The envsift command reference shown on /cli. Single source of truth for the
 * page; keep it in sync with `crates/envsift-cli/src/cli.rs`.
 */

export type CliGroupId = "understand" | "share" | "protect" | "ship" | "cli"

export type CliCommand = {
  /** Full command name, e.g. `team add`. */
  name: string
  usage: string
  summary: string
  example: string
  group: CliGroupId
}

export type InstallMethod = {
  id: "curl" | "powershell" | "npm" | "cargo"
  label: string
  command: string
}

export const INSTALL_METHODS: readonly InstallMethod[] = [
  {
    id: "curl",
    label: "macOS and Linux",
    command: "curl -fsSL https://envsift.damnlabs.com/install.sh | sh",
  },
  {
    id: "powershell",
    label: "Windows (PowerShell)",
    command: "irm https://envsift.damnlabs.com/install.ps1 | iex",
  },
  {
    id: "npm",
    label: "npm",
    command: "npm i -g @envsift/cli",
  },
  {
    id: "cargo",
    label: "Cargo (from source)",
    command:
      "cargo install --locked --git https://github.com/pixelactstudio/envsift envsift-cli",
  },
]

export type CliGroup = {
  id: CliGroupId
  title: string
  description: string
}

export const CLI_GROUPS: readonly CliGroup[] = [
  {
    id: "understand",
    title: "Understand",
    description: "See every variable, where it comes from and who reads it.",
  },
  {
    id: "share",
    title: "Share",
    description: "Send env files and keep team secrets encrypted in the repo.",
  },
  {
    id: "protect",
    title: "Protect",
    description: "Keep secrets out of git, agents, logs and shell history.",
  },
  {
    id: "ship",
    title: "Set up and ship",
    description: "Onboard faster and catch missing variables before deploys.",
  },
  {
    id: "cli",
    title: "CLI",
    description: "Telemetry and shell integration.",
  },
]

export const GLOBAL_FLAGS: readonly { flag: string; summary: string }[] = [
  { flag: "--json", summary: "Print JSON instead of text." },
  { flag: "--no-color", summary: "Disable colors. NO_COLOR is respected too." },
  { flag: "--quiet", summary: "Only print errors." },
  { flag: "--verbose", summary: "Print extra detail to stderr." },
  { flag: "-C <dir>", summary: "Run as if envsift was started in <dir>." },
]

export const EXIT_CODES: readonly { code: number; summary: string }[] = [
  { code: 0, summary: "Success." },
  { code: 1, summary: "Findings, or a check failed." },
  { code: 2, summary: "Usage error." },
  { code: 3, summary: "Runtime error." },
]

export const CLI_COMMANDS: readonly CliCommand[] = [
  {
    name: "scan",
    usage: "envsift scan",
    summary:
      "List every env var mention in code and config, with file:line, client or server, and framework.",
    example: "envsift scan --json > env-usage.json",
    group: "understand",
  },
  {
    name: "why",
    usage: "envsift why <VAR>",
    summary:
      "Explain where a value comes from or why it is undefined: defining files, load order, shell overrides and usages.",
    example: "envsift why NEXT_PUBLIC_API_URL",
    group: "understand",
  },
  {
    name: "report",
    usage:
      "envsift report [--html <file>] [--json-file <file>] [--no-open] [--port <n>] [--machine] [--trace <file>]",
    summary:
      "Build a report with names, shapes and fingerprints only, then open it locally or export it.",
    example: "envsift report --html envsift-report.html",
    group: "understand",
  },
  {
    name: "trace",
    usage: "envsift trace [--out <file>] -- <command>",
    summary:
      "Run a command and record which env files load and which packages read which variables.",
    example: "envsift trace -- npm run dev",
    group: "understand",
  },
  {
    name: "send",
    usage:
      "envsift send [FILE|-] --to <user>... [--sign] [--out <file>] [--print-link]",
    summary:
      "Encrypt an env file to GitHub users' SSH keys. Prints a link or writes an .age file.",
    example: "envsift send .env --to octocat --sign",
    group: "share",
  },
  {
    name: "open",
    usage:
      "envsift open <LINK|FILE> [-i <identity>] [--print | --write <file> | --merge <file>]",
    summary:
      "Decrypt a link or file from envsift send with your SSH key, with a merge preview.",
    example: "envsift open envsift.envsift --merge .env",
    group: "share",
  },
  {
    name: "key",
    usage: "envsift key [--force]",
    summary:
      "Create your envsift key, or show it. For when your SSH key cannot decrypt age files or is not on GitHub.",
    example: "envsift key",
    group: "share",
  },
  {
    name: "key show",
    usage: "envsift key show",
    summary: "Print only your public key.",
    example: "envsift key show",
    group: "share",
  },
  {
    name: "key publish",
    usage: "envsift key publish [-y]",
    summary:
      "Publish your public key as a public gist, so senders find it by your GitHub username. Asks first.",
    example: "envsift key publish",
    group: "share",
  },
  {
    name: "key check",
    usage: "envsift key check <user>",
    summary: "Show the keys that a file sent to a GitHub user is encrypted to.",
    example: "envsift key check octocat",
    group: "share",
  },
  {
    name: "team init",
    usage: "envsift team init [--env <name>]",
    summary:
      "Start team mode and import the existing .env into encrypted files under .envsift/.",
    example: "envsift team init --env development",
    group: "share",
  },
  {
    name: "team add",
    usage:
      "envsift team add <user> [--env <name>]... [--age <recipient>] [--yes]",
    summary:
      "Add a teammate by GitHub username. Their keys are pinned after you confirm the fingerprints.",
    example: "envsift team add octocat --env development",
    group: "share",
  },
  {
    name: "team remove",
    usage: "envsift team remove <user> [--yes]",
    summary:
      "Remove a teammate, rotate the data key and print what they could read.",
    example: "envsift team remove octocat",
    group: "share",
  },
  {
    name: "team list",
    usage: "envsift team list",
    summary: "List members and the environments they can read.",
    example: "envsift team list",
    group: "share",
  },
  {
    name: "team status",
    usage: "envsift team status",
    summary:
      "Show environments, members and warnings such as changed GitHub keys.",
    example: "envsift team status",
    group: "share",
  },
  {
    name: "team pull",
    usage: "envsift team pull [--env <name>]",
    summary: "Decrypt an environment into a gitignored .env file.",
    example: "envsift team pull --env development",
    group: "share",
  },
  {
    name: "team set",
    usage: "envsift team set <VAR> [--env <name>]",
    summary: "Set a value from a hidden prompt or stdin.",
    example: "envsift team set STRIPE_SECRET_KEY --env production",
    group: "share",
  },
  {
    name: "team unset",
    usage: "envsift team unset <VAR> [--env <name>]",
    summary: "Remove a variable from an environment.",
    example: "envsift team unset LEGACY_API_KEY",
    group: "share",
  },
  {
    name: "team edit",
    usage: "envsift team edit [--env <name>]",
    summary:
      "Edit an environment in $EDITOR through a private temporary file that is wiped afterwards.",
    example: "envsift team edit --env production",
    group: "share",
  },
  {
    name: "team rotate-key",
    usage: "envsift team rotate-key [--env <name>]",
    summary: "Generate a new data key and re-encrypt every value.",
    example: "envsift team rotate-key --env production",
    group: "share",
  },
  {
    name: "run",
    usage: "envsift run [--env <name>] -- <command>",
    summary:
      "Run a command with decrypted team values in its environment. No file is written.",
    example: "envsift run --env development -- npm run dev",
    group: "share",
  },
  {
    name: "exposed",
    usage: "envsift exposed [--roots <dir>...] [--no-history]",
    summary:
      "Scan this machine for exposed secrets in shell history, tool configs and stray .env files. Fully offline.",
    example: "envsift exposed --roots ~/code",
    group: "protect",
  },
  {
    name: "guard install",
    usage: "envsift guard install",
    summary:
      "Install git hooks that block committing .env files and live secrets, and announce new variables after a pull.",
    example: "envsift guard install",
    group: "protect",
  },
  {
    name: "guard uninstall",
    usage: "envsift guard uninstall",
    summary: "Remove the envsift git hooks.",
    example: "envsift guard uninstall",
    group: "protect",
  },
  {
    name: "guard run",
    usage: "envsift guard run <pre-commit|post-merge|post-checkout>",
    summary: "Run one hook by hand. The installed hooks call this.",
    example: "envsift guard run pre-commit",
    group: "protect",
  },
  {
    name: "panic",
    usage: "envsift panic [--file <path>]",
    summary:
      "Committed a .env? Find it in history, print purge commands and walk through rotating each secret.",
    example: "envsift panic --file .env.production",
    group: "protect",
  },
  {
    name: "mask",
    usage: "envsift mask -- <command>",
    summary:
      "Run a command and replace secret values in its output with [VARNAME].",
    example: "envsift mask -- npm test",
    group: "protect",
  },
  {
    name: "agent init",
    usage: "envsift agent init [--yes]",
    summary:
      "Set up the secret broker for AI coding agents: MCP config, deny rules and AGENTS.md instructions.",
    example: "envsift agent init",
    group: "protect",
  },
  {
    name: "agent grant",
    usage: "envsift agent grant <env> [--minutes <n>]",
    summary: "Allow agents to use an environment's values for a limited time.",
    example: "envsift agent grant production --minutes 15",
    group: "protect",
  },
  {
    name: "agent revoke",
    usage: "envsift agent revoke <env>",
    summary: "End a grant early.",
    example: "envsift agent revoke production",
    group: "protect",
  },
  {
    name: "agent log",
    usage: "envsift agent log [--limit <n>]",
    summary: "Show which commands used which variables.",
    example: "envsift agent log",
    group: "protect",
  },
  {
    name: "exec",
    usage: "envsift exec [--env <name>] -- <command>",
    summary:
      "Run a command with broker values. Output is scrubbed and every run is logged.",
    example: "envsift exec --env development -- npm run migrate",
    group: "protect",
  },
  {
    name: "mcp",
    usage: "envsift mcp",
    summary:
      "Serve the secret broker over MCP (stdio). Agents see names and shapes, never values.",
    example: "envsift mcp",
    group: "protect",
  },
  {
    name: "setup",
    usage:
      "envsift setup [--yes | --dry-run] [--only <name>] [--from <file>] [--check] [--out <file>]",
    summary:
      "Fill in .env from .env.example. Asks only for what the app needs and saves each answer; --yes exits with 1 if something is missing.",
    example: "envsift setup",
    group: "ship",
  },
  {
    name: "drift",
    usage:
      "envsift drift [--vercel] [--netlify] [--cloudflare] [--railway] [--fly] [--github] [--env <name>]",
    summary:
      "Compare variable names on hosting platforms with .env.example and your code. Names only.",
    example: "envsift drift --vercel --env production",
    group: "ship",
  },
  {
    name: "check",
    usage: "envsift check [--base <ref>] [--github-comment]",
    summary:
      "Fail a pull request that reads new variables missing from .env.example. Used by the GitHub Action.",
    example: "envsift check --base origin/main",
    group: "ship",
  },
  {
    name: "chaos",
    usage:
      "envsift chaos --check <url|cmd> [--timeout <s>] [--jobs <n>] -- <command>",
    summary:
      "Remove one variable at a time to learn which ones your app really needs.",
    example: "envsift chaos --check http://localhost:3000/health -- npm start",
    group: "ship",
  },
  {
    name: "telemetry",
    usage: "envsift telemetry <enable|disable|status>",
    summary: "Show or change anonymous usage telemetry.",
    example: "envsift telemetry disable",
    group: "cli",
  },
  {
    name: "completions",
    usage: "envsift completions <shell>",
    summary:
      "Print shell completions for bash, zsh, fish, PowerShell or elvish.",
    example: "envsift completions zsh > ~/.zfunc/_envsift",
    group: "cli",
  },
]

export function commandsInGroup(group: CliGroupId) {
  return CLI_COMMANDS.filter((command) => command.group === group)
}

export function commandAnchor(command: Pick<CliCommand, "name">) {
  return `cmd-${command.name.replaceAll(" ", "-")}`
}
