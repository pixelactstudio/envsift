import { describe, expect, it } from "vite-plus/test"

import {
  CLI_COMMANDS,
  CLI_GROUPS,
  commandAnchor,
  commandsInGroup,
  INSTALL_METHODS,
} from "./cli-commands"

const EXPECTED_COMMANDS = [
  "scan",
  "why",
  "report",
  "trace",
  "send",
  "open",
  "key",
  "key show",
  "key publish",
  "key check",
  "team init",
  "team add",
  "team remove",
  "team list",
  "team status",
  "team pull",
  "team set",
  "team unset",
  "team edit",
  "team rotate-key",
  "run",
  "exposed",
  "guard install",
  "guard uninstall",
  "guard run",
  "panic",
  "mask",
  "agent init",
  "agent grant",
  "agent revoke",
  "agent log",
  "exec",
  "mcp",
  "setup",
  "drift",
  "check",
  "chaos",
  "telemetry",
  "completions",
]

describe("CLI command reference", () => {
  it("lists every command once", () => {
    const names = CLI_COMMANDS.map((command) => command.name)

    expect(new Set(names).size).toBe(names.length)
    expect([...names].sort()).toEqual([...EXPECTED_COMMANDS].sort())
  })

  it("gives every command a unique anchor", () => {
    const anchors = CLI_COMMANDS.map(commandAnchor)

    expect(new Set(anchors).size).toBe(anchors.length)
    expect(commandAnchor({ name: "team rotate-key" })).toBe(
      "cmd-team-rotate-key"
    )
  })

  it("puts every command in a known group", () => {
    const total = CLI_GROUPS.reduce(
      (sum, group) => sum + commandsInGroup(group.id).length,
      0
    )

    expect(total).toBe(CLI_COMMANDS.length)
  })

  it("starts usage and examples with the binary name", () => {
    for (const command of CLI_COMMANDS) {
      expect(command.usage.startsWith(`envsift ${command.name}`)).toBe(true)
      expect(command.example.startsWith("envsift ")).toBe(true)
    }
  })

  it("offers the four install methods", () => {
    expect(INSTALL_METHODS.map((method) => method.id)).toEqual([
      "curl",
      "powershell",
      "npm",
      "cargo",
    ])
  })
})
