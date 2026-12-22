import {
  ClipboardListIcon,
  GaugeIcon,
  InboxIcon,
  LockKeyholeOpenIcon,
  MessageCircleQuestionIcon,
  SendIcon,
  TerminalIcon,
} from "lucide-react"
import type { LucideIcon } from "lucide-react"

import { TOOLS } from "@/constants/tools"

export type HomeEntry = {
  id: string
  to: string
  title: string
  description: string
  cta: string
  icon: LucideIcon
}

export type HomeGroupId = "files" | "share" | "check" | "cli"

export type HomeGroup = {
  id: HomeGroupId
  title: string
  description: string
  entries: readonly HomeEntry[]
}

// Score and why live in the Check group, not with the file tools.
const CHECK_TOOL_IDS: readonly string[] = ["score", "why"]

// "Open validate" does not read, so each file tool names its own action.
const FILE_ACTIONS: Partial<Record<string, string>> = {
  compare: "Compare files",
  example: "Make an example",
  inspect: "Validate a file",
  merge: "Merge files",
  format: "Format a file",
  convert: "Convert a file",
}

const FILE_TOOLS = TOOLS.filter((tool) => !CHECK_TOOL_IDS.includes(tool.id))
const FILE_ENTRIES: readonly HomeEntry[] = FILE_TOOLS.map((tool) => ({
  id: tool.id,
  to: tool.to,
  title: tool.title,
  description: tool.description,
  cta: FILE_ACTIONS[tool.id] ?? tool.title,
  icon: tool.icon,
}))

export const HOME_GROUPS: readonly HomeGroup[] = [
  {
    id: "files",
    title: "Files",
    description: "Compare, check and clean .env files in this tab.",
    entries: FILE_ENTRIES,
  },
  {
    id: "share",
    title: "Share",
    description: "Move env files between people without pasting secrets.",
    entries: [
      {
        id: "send",
        to: "/send",
        title: "Send",
        description: "Encrypt an env file in the browser and share a link.",
        cta: "Send a file",
        icon: SendIcon,
      },
      {
        id: "request",
        to: "/request",
        title: "Request",
        description: "Ask a teammate for the values you are missing.",
        cta: "Request values",
        icon: InboxIcon,
      },
      {
        id: "open",
        to: "/o",
        title: "Open",
        description: "Decrypt a link or file you received with your SSH key.",
        cta: "Open a link",
        icon: LockKeyholeOpenIcon,
      },
    ],
  },
  {
    id: "check",
    title: "Check",
    description: "See how healthy a project's env setup is.",
    entries: [
      {
        id: "score",
        to: "/score",
        title: "Score",
        description: "Grade an env file for risky and missing values.",
        cta: "Get a score",
        icon: GaugeIcon,
      },
      {
        id: "why",
        to: "/why",
        title: "Why",
        description: "Find out why a variable is undefined and how to fix it.",
        cta: "Explain a variable",
        icon: MessageCircleQuestionIcon,
      },
      {
        id: "report",
        to: "/report",
        title: "Report",
        description: "Open a report from envsift report. It stays in the tab.",
        cta: "Open a report",
        icon: ClipboardListIcon,
      },
    ],
  },
  {
    id: "cli",
    title: "CLI",
    description: "Run the same checks in your terminal and in CI.",
    entries: [
      {
        id: "cli",
        to: "/cli",
        title: "envsift CLI",
        description: "Install the CLI and browse every command.",
        cta: "Install the CLI",
        icon: TerminalIcon,
      },
    ],
  },
]
