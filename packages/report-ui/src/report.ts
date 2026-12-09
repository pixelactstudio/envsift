/**
 * The EnvSift report model, version 1.
 *
 * Mirrors `packages/rules/report.schema.json`. A report holds names, shapes
 * and salted fingerprints only. It never contains values.
 */

export const SHAPE_KINDS = [
  "url",
  "postgres-url",
  "mysql-url",
  "redis-url",
  "mongo-url",
  "jwt",
  "pem-private-key",
  "pem-certificate",
  "json",
  "base64",
  "hex",
  "uuid",
  "boolean",
  "number",
  "email",
  "secret",
  "text",
  "empty",
] as const

export type ShapeKind = (typeof SHAPE_KINDS)[number]

export type Shape = {
  kind: ShapeKind
  provider?: string
  mode?: "live" | "test"
  length: number
  public: boolean
  /** Only for URLs, never with credentials. */
  host?: string
  /** JWT `exp` or certificate `notAfter`, as an ISO date-time. */
  expiresAt?: string
}

export type EnvFile = {
  path: string
  /** development, production, test, example, ... */
  environment: string
  variables: number
  gitignored: boolean
  tracked: boolean
}

export type PerFileEntry = {
  present: boolean
  fingerprint?: string
  shape?: Shape
  line?: number
}

export const USAGE_CONTEXTS = [
  "server",
  "client",
  "build",
  "config",
  "unknown",
] as const

export type UsageContext = (typeof USAGE_CONTEXTS)[number]

export type Usage = {
  file: string
  line: number
  language: string
  context: UsageContext
}

export type Variable = {
  name: string
  /** Keyed by `envFiles[].path`. */
  perFile: Record<string, PerFileEntry>
  usages: Usage[]
  public: boolean
  secretLike: boolean
}

export const SEVERITIES = ["critical", "high", "medium", "low", "info"] as const

export type Severity = (typeof SEVERITIES)[number]

export const FINDING_KINDS = [
  "missing-in-example",
  "unused",
  "public-secret",
  "same-secret-across-envs",
  "weak-value",
  "expiring",
  "duplicate-key",
  "committed-env-file",
  "invalid-line",
  "live-key-in-dev",
  "exposed",
  "trace-unexpected-read",
] as const

export type FindingKind = (typeof FINDING_KINDS)[number]

export type Finding = {
  id: string
  severity: Severity
  kind: FindingKind
  title: string
  detail: string
  variable?: string
  file?: string
  line?: number
  fix?: string
  command?: string
}

export type TraceLoad = {
  file: string
  loader: string
  variables: number
  overrides: string[]
}

export type TraceRead = {
  variable: string
  /** `app` or a package name. */
  by: string
  count: number
}

export type Trace = {
  loads: TraceLoad[]
  reads: TraceRead[]
}

export type TeamEnvironment = {
  name: string
  members: string[]
  variables: number
}

export type Team = {
  environments: TeamEnvironment[]
}

export type MachineFinding = {
  location: string
  kind: string
  provider?: string
  fingerprint: string
  severity: string
}

export type Machine = {
  findings: MachineFinding[]
}

export const GRADES = ["A", "B", "C", "D", "F"] as const

export type Grade = (typeof GRADES)[number]

export type Score = {
  /** 0 to 100. */
  value: number
  grade: Grade
}

export type Report = {
  schemaVersion: 1
  generatedAt: string
  tool: { name: "envsift"; version: string }
  project: {
    name: string
    root: "."
    frameworks: string[]
    packageManagers: string[]
  }
  envFiles: EnvFile[]
  variables: Variable[]
  findings: Finding[]
  trace?: Trace
  team?: Team
  machine?: Machine
  score: Score
}
