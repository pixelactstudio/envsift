import {
  BugIcon,
  CombineIcon,
  FileKeyIcon,
  FileSearchIcon,
  GaugeIcon,
  GitCompareArrowsIcon,
  HandshakeIcon,
  InboxIcon,
  LockKeyholeOpenIcon,
  RefreshCwIcon,
  SendIcon,
  WandSparklesIcon,
} from "lucide-react"

export const TOOLS = [
  {
    id: "compare",
    to: "/compare",
    nav: "Compare",
    title: "ENV Compare",
    description:
      "Find missing and changed variables across two or more environments.",
    icon: GitCompareArrowsIcon,
  },
  {
    id: "example",
    to: "/example",
    nav: "Example",
    title: ".env.example Generator",
    description: "Remove values and create a safe template for teammates.",
    icon: FileKeyIcon,
  },
  {
    id: "inspect",
    to: "/validator",
    nav: "Validate",
    title: "ENV Validator",
    description:
      "Catch invalid lines, duplicates, blanks, and missing references.",
    icon: FileSearchIcon,
  },
  {
    id: "merge",
    to: "/merge",
    nav: "Merge",
    title: "Merge & Clean",
    description: "Combine files with explicit precedence and stable ordering.",
    icon: CombineIcon,
  },
  {
    id: "format",
    to: "/format",
    nav: "Format",
    title: "ENV Formatter",
    description: "Normalize quotes, ordering, and duplicate assignments.",
    icon: WandSparklesIcon,
  },
  {
    id: "convert",
    to: "/convert",
    nav: "Convert",
    title: "Format Converter",
    description: "Convert ENV or JSON to JSON, shell, ENV, or Compose syntax.",
    icon: RefreshCwIcon,
  },
  {
    id: "score",
    to: "/score",
    nav: "Score",
    title: "ENV Hygiene Score",
    description:
      "Grade a .env file from 0 to 100 and get a fix for every finding.",
    icon: GaugeIcon,
  },
  {
    id: "why",
    to: "/why",
    nav: "Why",
    title: "Why Is My Env Var Undefined?",
    description:
      "Answer a few questions and get the likely cause, plus the fix.",
    icon: BugIcon,
  },
] as const

export const SHARE_TOOLS = [
  {
    id: "send",
    to: "/send",
    nav: "Send",
    title: "Send an Encrypted .env",
    description:
      "Encrypt an .env file to a GitHub user's SSH keys and share a link.",
    icon: SendIcon,
  },
  {
    id: "open",
    to: "/o",
    nav: "Open",
    title: "Open an Encrypted .env",
    description: "Decrypt an EnvSift link or file with your SSH key, locally.",
    icon: LockKeyholeOpenIcon,
  },
  {
    id: "request",
    to: "/request",
    nav: "Request",
    title: "Request Keys",
    description:
      "Send a form link; the answers come back encrypted to your key.",
    icon: InboxIcon,
  },
  {
    id: "handover",
    to: "/handover",
    nav: "Handover",
    title: "Project Handover",
    description:
      "Encrypt a project env to a client and generate a handover checklist.",
    icon: HandshakeIcon,
  },
] as const

export const ALL_TOOLS = [...TOOLS, ...SHARE_TOOLS] as const
