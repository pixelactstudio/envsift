/**
 * The EnvSift report model, versions 1 and 2.
 *
 * Mirrors `packages/rules/report.schema.json`. A report holds names, shapes
 * and salted fingerprints only. It never contains values. What version 2
 * added is optional: a missing field means unknown, not empty or zero.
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
  /** Whether it is a template. */
  example?: boolean
}

/** `not-set-up`: code reads variables, but no env file with values exists. */
export const SETUP_STATES = ["ready", "not-set-up"] as const

export type SetupState = (typeof SETUP_STATES)[number]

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

export const VARIABLE_STATUSES = [
  "set",
  "partly",
  "missing",
  "automatic",
  "unset",
  "unused",
] as const

export type VariableStatus = (typeof VARIABLE_STATUSES)[number]

/** An app that reads a variable. */
export type VariableApp = {
  app: string
  /** False when only a package the app uses reads it. */
  direct?: boolean
  /** Where its value comes from; null when no file sets it. */
  source?: { file: string; line?: number } | null
}

export type Variable = {
  name: string
  status?: VariableStatus
  /** The code can do without it: a schema or a default says so. */
  optional?: boolean
  apps?: VariableApp[]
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
  "needed-not-set",
  "misspelled",
  "missing-in-turbo",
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
  /** The apps it is about; left out when it is about all of them. */
  apps?: string[]
  /** Set instead of `variable` when it is about several names. */
  variables?: string[]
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

/** What a search of the machine left out. */
export type MachineSkipped = {
  /** Files over the size limit. */
  tooLarge: number
  /** Files, folders and stores that cannot be read. */
  unreadable: number
  /** The search stopped at its limit of files. */
  cutShort: boolean
}

export type Machine = {
  findings: MachineFinding[]
  /** Older reports do not say it. */
  skipped?: MachineSkipped
  /** Secrets left out on purpose, from the ignore list. */
  ignored?: number
}

export const GRADES = ["A", "B", "C", "D", "F"] as const

export type Grade = (typeof GRADES)[number]

/** Points the score lost for one reason. */
export type Loss = {
  title: string
  points: number
  kind?: string
  severity?: Severity
  /** Ids of the findings behind it. */
  findings?: string[]
  /** Left out when only a person can fix it. */
  command?: string
}

export type Score = {
  /** 0 to 100. */
  value: number
  grade: Grade
  /** Most points first. */
  losses?: Loss[]
}

/** An app that reads variables or loads env files. */
export type App = {
  /** Folder, "." for the root; also what `--app` takes. */
  app: string
  name?: string
  framework?: string
  /** False for a library that no app uses. */
  isApp?: boolean
  setup?: SetupState
  /** What it loads in development; the first one wins. */
  envFiles?: string[]
  /** The template that documents it. */
  example?: string
  /** Names its code reads. */
  variables?: number
  /** Of those, names that nothing sets. */
  withoutValue?: number
  score?: Score
}

/** A file the scan could not read, so its variables are not in the report. */
export type Unreadable = { file: string; reason?: string }

export type Report = {
  schemaVersion: 1 | 2
  generatedAt: string
  tool: { name: "envsift"; version: string }
  project: {
    name: string
    root: "."
    frameworks: string[]
    packageManagers: string[]
  }
  setup?: SetupState
  apps?: App[]
  envFiles: EnvFile[]
  variables: Variable[]
  findings: Finding[]
  unreadable?: Unreadable[]
  trace?: Trace
  team?: Team
  machine?: Machine
  score: Score
}
