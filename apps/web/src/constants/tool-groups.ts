import {
  ClipboardListIcon,
  InboxIcon,
  LockKeyholeOpenIcon,
  SendIcon,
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

export type HomeGroupId = "files" | "share"

export type HomeGroup = {
  id: HomeGroupId
  title: string
  description: string
  entries: readonly HomeEntry[]
}

// "Open validate" does not read, so each file tool names its own action.
const FILE_ACTIONS: Partial<Record<string, string>> = {
  compare: "Compare files",
  example: "Make an example",
  score: "Check a file",
  merge: "Merge files",
  format: "Format a file",
  convert: "Convert a file",
  why: "Explain a variable",
}

const FILE_ENTRIES: readonly HomeEntry[] = [
  ...TOOLS.map((tool) => ({
    id: tool.id,
    to: tool.to,
    title: tool.title,
    description: tool.description,
    cta: FILE_ACTIONS[tool.id] ?? tool.title,
    icon: tool.icon,
  })),
  {
    id: "report",
    to: "/report",
    title: "Report",
    description: "Open a report from envsift report. It stays in the tab.",
    cta: "Open a report",
    icon: ClipboardListIcon,
  },
]

export const HOME_GROUPS: readonly HomeGroup[] = [
  {
    id: "files",
    title: "Check and clean",
    description:
      "Free in your browser: nothing is uploaded and no account is needed.",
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
]
