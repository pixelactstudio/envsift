import { SEVERITIES } from "./report"
import type {
  EnvFile,
  Finding,
  Report,
  Severity,
  ShapeKind,
  Variable,
} from "./report"

const EXAMPLE_FILE = /\.(example|sample|template|dist|defaults)$/i

export function isExampleFile(file: EnvFile) {
  return file.environment === "example" || EXAMPLE_FILE.test(file.path)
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

const MISSING_KINDS = new Set<Finding["kind"]>(["missing-in-example"])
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

export function findingsByVariable(findings: readonly Finding[]) {
  const map = new Map<string, Finding[]>()
  for (const finding of findings) {
    if (!finding.variable) continue
    const list = map.get(finding.variable)
    if (list) list.push(finding)
    else map.set(finding.variable, [finding])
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
  findings: readonly Finding[]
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

  const flags: VariableFlags = {
    missing:
      (used && definedIn.length === 0) ||
      (used && !inExample) ||
      [...kinds].some((kind) => MISSING_KINDS.has(kind)),
    unused:
      (!used && definedIn.length > 0) ||
      [...kinds].some((kind) => UNUSED_KINDS.has(kind)),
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
      byVariable.get(variable.name) ?? []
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
