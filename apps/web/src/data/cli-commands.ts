/**
 * The /cli page. The commands and global flags are in `cli-commands.json`:
 * `crates/envsift-cli/tests/web_cli_page.rs` checks them against the CLI.
 */
import reference from "./cli-commands.json"

export type CliGroupId = "agents" | "understand" | "share" | "protect" | "setup"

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
    id: "agents",
    title: "AI agents",
    description: "Let coding agents use secrets without reading them.",
  },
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
    description: "Keep secrets out of git, and find the ones lying around.",
  },
  {
    id: "setup",
    title: "Set up",
    description: "Fill in a new checkout, then tune the CLI.",
  },
]

export const GLOBAL_FLAGS: readonly { flag: string; summary: string }[] =
  reference.globalFlags

export const EXIT_CODES: readonly { code: number; summary: string }[] = [
  { code: 0, summary: "Success." },
  { code: 1, summary: "Findings, or a check failed." },
  { code: 2, summary: "Usage error." },
  { code: 3, summary: "Runtime error, or a run nobody approved." },
]

export const CLI_COMMANDS = reference.commands as readonly CliCommand[]

export function commandsInGroup(group: CliGroupId) {
  return CLI_COMMANDS.filter((command) => command.group === group)
}

export function commandAnchor(command: Pick<CliCommand, "name">) {
  return `cmd-${command.name.replaceAll(" ", "-")}`
}
