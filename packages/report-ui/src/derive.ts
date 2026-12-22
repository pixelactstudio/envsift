import { plural } from "./format"
import { SEVERITIES } from "./report"
import type {
  EnvFile,
  Finding,
  FindingKind,
  Machine,
  Report,
  SetupState,
  Severity,
  ShapeKind,
  Variable,
} from "./report"

const EXAMPLE_FILE = /\.(example|sample|template|dist|defaults)$/i

export function isExampleFile(file: EnvFile) {
  return (
    file.example ??
    (file.environment === "example" || EXAMPLE_FILE.test(file.path))
  )
}

export type VariableFlags = {
  /** Read in code but defined in no env file, or not in the example file. */
  missing: boolean
  /** Defined in an env file but never read. */
  unused: boolean
  secret: boolean
  /** A secret that reaches client code or uses a public prefix. */
  exposed: boolean
  /** Read from client code or carries a public prefix. */
  client: boolean
}

export type VariableSummary = {
  variable: Variable
  flags: VariableFlags
  /** Env files that define the variable, in report order. */
  definedIn: string[]
  /** Providers detected from value shapes, e.g. Stripe. */
  providers: string[]
  /** Most common shape kind across files. */
  shape?: ShapeKind
  mode?: "live" | "test"
  /** Distinct value fingerprints across non-example files. */
  distinctValues: number
  findings: Finding[]
  worstSeverity?: Severity
}

const MISSING_KINDS = new Set<Finding["kind"]>([
  "missing-in-example",
  "needed-not-set",
])
const UNUSED_KINDS = new Set<Finding["kind"]>(["unused"])
const EXPOSED_KINDS = new Set<Finding["kind"]>(["public-secret", "exposed"])

export function severityRank(severity: Severity) {
  return SEVERITIES.indexOf(severity)
}

export function worstSeverity(findings: readonly Finding[]) {
  let worst: Severity | undefined
  for (const finding of findings) {
    if (!worst || severityRank(finding.severity) < severityRank(worst)) {
      worst = finding.severity
    }
  }
  return worst
}

/** The names a finding is about: one, several or none. */
export function findingNames(finding: Finding): readonly string[] {
  return finding.variable ? [finding.variable] : (finding.variables ?? [])
}

export function findingsByVariable(findings: readonly Finding[]) {
  const map = new Map<string, Finding[]>()
  for (const finding of findings) {
    for (const name of findingNames(finding)) {
      const list = map.get(name)
      if (list) list.push(finding)
      else map.set(name, [finding])
    }
  }
  return map
}

function mostCommon<T>(values: readonly T[]) {
  const counts = new Map<T, number>()
  let best: T | undefined
  let bestCount = 0
  for (const value of values) {
    const next = (counts.get(value) ?? 0) + 1
    counts.set(value, next)
    if (next > bestCount) {
      best = value
      bestCount = next
    }
  }
  return best
}

export function summarizeVariable(
  variable: Variable,
  envFiles: readonly EnvFile[],
  findings: readonly Finding[],
  setup?: SetupState
): VariableSummary {
  const exampleFiles = new Set(
    envFiles.filter(isExampleFile).map((file) => file.path)
  )
  const definedIn = envFiles
    .map((file) => file.path)
    .filter((path) => variable.perFile[path]?.present)
  for (const [path, entry] of Object.entries(variable.perFile)) {
    if (entry.present && !definedIn.includes(path)) definedIn.push(path)
  }
  const entries = definedIn.flatMap((path) => {
    const entry = variable.perFile[path]
    return entry ? [{ path, entry }] : []
  })
  const shapes = entries.flatMap(({ entry }) =>
    entry.shape ? [entry.shape] : []
  )
  const providerNames = shapes.flatMap((shape) =>
    shape.provider ? [shape.provider] : []
  )
  const providers = [...new Set(providerNames)].sort()
  const modes = shapes.flatMap((shape) => (shape.mode ? [shape.mode] : []))
  const fingerprints = new Set(
    entries
      .filter(({ path }) => !exampleFiles.has(path))
      .flatMap(({ entry }) => (entry.fingerprint ? [entry.fingerprint] : []))
  )
  const kinds = new Set(findings.map((finding) => finding.kind))
  const used = variable.usages.length > 0
  const inExample =
    exampleFiles.size === 0 ||
    [...exampleFiles].some((path) => variable.perFile[path]?.present)
  const client =
    variable.public ||
    variable.usages.some((usage) => usage.context === "client")

  // Version 1 has no status, so it is worked out from the files and reads. In a
  // project that is not set up every name lacks a value, so that is not flagged.
  // The code can do without an optional name.
  const { status } = variable
  const lacksValue = status
    ? setup !== "not-set-up" &&
      !variable.optional &&
      (status === "missing" || status === "partly")
    : (used && definedIn.length === 0) || (used && !inExample)
  const neverRead = status ? status === "unused" : !used && definedIn.length > 0

  const flags: VariableFlags = {
    missing: lacksValue || [...kinds].some((kind) => MISSING_KINDS.has(kind)),
    unused: neverRead || [...kinds].some((kind) => UNUSED_KINDS.has(kind)),
    secret: variable.secretLike,
    exposed:
      (variable.secretLike && client) ||
      [...kinds].some((kind) => EXPOSED_KINDS.has(kind)),
    client,
  }

  const summary: VariableSummary = {
    variable,
    flags,
    definedIn,
    providers,
    distinctValues: fingerprints.size,
    findings: [...findings],
  }
  const shape = mostCommon(shapes.map((entry) => entry.kind))
  if (shape) summary.shape = shape
  if (modes.includes("live")) summary.mode = "live"
  else if (modes.includes("test")) summary.mode = "test"
  const worst = worstSeverity(findings)
  if (worst) summary.worstSeverity = worst
  return summary
}

export function summarizeVariables(report: Report): VariableSummary[] {
  const byVariable = findingsByVariable(report.findings)
  return report.variables.map((variable) =>
    summarizeVariable(
      variable,
      report.envFiles,
      byVariable.get(variable.name) ?? [],
      report.setup
    )
  )
}

export type SeverityCounts = Record<Severity, number>

export function countBySeverity(findings: readonly Finding[]) {
  const counts: SeverityCounts = {
    critical: 0,
    high: 0,
    medium: 0,
    low: 0,
    info: 0,
  }
  for (const finding of findings) counts[finding.severity] += 1
  return counts
}

export function groupBySeverity(findings: readonly Finding[]) {
  const groups = SEVERITIES.map((severity) => ({
    severity,
    findings: findings.filter((finding) => finding.severity === severity),
  }))
  return groups.filter((group) => group.findings.length > 0)
}

export type ReportStats = {
  variables: number
  envFiles: number
  usages: number
  usageFiles: number
  secrets: number
  publicVariables: number
  missing: number
  unused: number
  exposed: number
  findings: SeverityCounts
  providers: string[]
}

export function reportStats(
  report: Report,
  summaries: readonly VariableSummary[] = summarizeVariables(report)
): ReportStats {
  const usageFiles = new Set<string>()
  let usages = 0
  for (const variable of report.variables) {
    usages += variable.usages.length
    for (const usage of variable.usages) usageFiles.add(usage.file)
  }
  const providers = new Set(summaries.flatMap((entry) => entry.providers))
  return {
    variables: report.variables.length,
    envFiles: report.envFiles.length,
    usages,
    usageFiles: usageFiles.size,
    secrets: summaries.filter((entry) => entry.flags.secret).length,
    publicVariables: summaries.filter((entry) => entry.variable.public).length,
    missing: summaries.filter((entry) => entry.flags.missing).length,
    unused: summaries.filter((entry) => entry.flags.unused).length,
    exposed: summaries.filter((entry) => entry.flags.exposed).length,
    findings: countBySeverity(report.findings),
    providers: [...providers].sort(),
  }
}

export type PackageReads = {
  by: string
  reads: number
  variables: string[]
  secrets: string[]
}

/** Groups reads by reader (`app` first, then packages by read count). */
export function readsByPackage(report: Report): PackageReads[] {
  const groups = new Map<string, PackageReads>()
  const secretNames = new Set(
    report.variables
      .filter((variable) => variable.secretLike)
      .map((variable) => variable.name)
  )
  for (const read of report.trace?.reads ?? []) {
    let group = groups.get(read.by)
    if (!group) {
      group = { by: read.by, reads: 0, variables: [], secrets: [] }
      groups.set(read.by, group)
    }
    group.reads += read.count
    if (!group.variables.includes(read.variable)) {
      group.variables.push(read.variable)
      if (secretNames.has(read.variable)) group.secrets.push(read.variable)
    }
  }
  return [...groups.values()].sort((left, right) => {
    if (left.by === "app") return -1
    if (right.by === "app") return 1
    return right.reads - left.reads || left.by.localeCompare(right.by)
  })
}

/** Findings ordered from most to least severe, stable within a severity. */
export function sortFindings(findings: readonly Finding[]) {
  return [...findings].sort(
    (left, right) => severityRank(left.severity) - severityRank(right.severity)
  )
}

export const KIND_LABELS: Record<FindingKind, string> = {
  "public-secret": "Secrets with a public prefix",
  "committed-env-file": "Env files git can commit",
  "live-key-in-dev": "Live keys in development files",
  "same-secret-across-envs": "Secrets shared between environments",
  "weak-value": "Placeholder or weak values",
  expiring: "Expired or expiring values",
  "duplicate-key": "Variables set twice in one file",
  "invalid-line": "Lines that cannot be parsed",
  "missing-in-example": "Missing from the example file",
  unused: "Never read",
  exposed: "Secrets exposed outside the project",
  "trace-unexpected-read": "Unexpected reads by packages",
  "needed-not-set": "Needed to start, but not set",
  misspelled: "Names that look misspelled",
  "missing-in-turbo": "Not listed in turbo.json",
}

/** Used when the findings of a group do not share one fix. */
const KIND_ACTIONS: Record<FindingKind, string> = {
  "public-secret":
    "Drop the public prefix, use these on the server only, then rotate them.",
  "committed-env-file":
    "Remove them from git, add them to .gitignore and rotate their secrets.",
  "live-key-in-dev": "Use test keys in development files.",
  "same-secret-across-envs": "Give each environment its own value.",
  "weak-value": "Generate a random value for each.",
  expiring: "Issue new ones and replace them.",
  "duplicate-key": "Keep one assignment of each name.",
  "invalid-line": "Fix the lines below so they can be read.",
  "missing-in-example": "Add these names to the example file.",
  unused: "Remove what nothing outside this project needs.",
  exposed: "Rotate these keys and delete the copies.",
  "trace-unexpected-read": "Check why each package needs these values.",
  "needed-not-set": "Set them: `envsift setup` asks for each one.",
  misspelled: "Rename each one to the name the code reads.",
  "missing-in-turbo": "List them under `env` or `globalEnv` in turbo.json.",
}

export type FindingGroup = {
  id: string
  kind: FindingKind
  severity: Severity
  findings: Finding[]
  /** What to do, once, for the whole group. */
  action: string
  /** Shell commands that do it, when the findings carry them. */
  commands: string[]
  /** `NAME=` lines to paste into the example file. */
  lines?: string
}

/** `git rm` takes every path at once; other commands stay one each. */
function mergeCommands(commands: string[]) {
  if (commands.length === 0) return commands
  // The longer prefix first, or a second `--` would end up in the middle.
  for (const prefix of ["git rm --cached -- ", "git rm --cached "]) {
    if (commands.every((command) => command.startsWith(prefix))) {
      const paths = commands.map((command) => command.slice(prefix.length))
      return [prefix + paths.join(" ")]
    }
  }
  return commands
}

/** One group per severity and kind, most severe first. */
export function groupFindings(findings: readonly Finding[]): FindingGroup[] {
  const groups = new Map<string, Finding[]>()
  for (const finding of sortFindings(findings)) {
    const id = `${finding.severity}-${finding.kind}`
    const list = groups.get(id)
    if (list) list.push(finding)
    else groups.set(id, [finding])
  }
  return [...groups].map(([id, list]) => {
    const { kind, severity } = list[0]!
    const fixes = [...new Set(list.map((finding) => finding.fix))]
    const group: FindingGroup = {
      id,
      kind,
      severity,
      findings: list,
      action: (fixes.length === 1 && fixes[0]) || KIND_ACTIONS[kind],
      commands: mergeCommands([
        ...new Set(list.flatMap((finding) => finding.command ?? [])),
      ]),
    }
    if (kind === "missing-in-example") {
      // These lines are copied, so only what can be a name goes in.
      const all = list.flatMap(findingNames)
      const names = new Set(all.filter((name) => /^[\w.-]+$/.test(name)))
      if (names.size > 0) {
        group.lines = [...names].map((name) => `${name}=`).join("\n")
      }
    }
    return group
  })
}

/** What the search of the machine left out, in one line. */
export function notChecked({ skipped }: Machine) {
  if (!skipped) return undefined
  const left: string[] = []
  if (skipped.tooLarge > 0) {
    left.push(`${plural(skipped.tooLarge, "file")} over the size limit`)
  }
  if (skipped.unreadable > 0) {
    left.push(`${plural(skipped.unreadable, "path")} that cannot be read`)
  }
  if (skipped.cutShort) left.push("what came after the file limit")
  return left.length > 0 ? `Not checked: ${left.join(", ")}.` : undefined
}

/** What a person chose to leave out of the search, in one line. */
export function leftOnPurpose({ ignored }: Machine) {
  if (!ignored) return undefined
  return `Left out on purpose: ${plural(ignored, "ignored secret")}.`
}
