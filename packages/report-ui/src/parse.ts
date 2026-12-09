import {
  FINDING_KINDS,
  GRADES,
  SEVERITIES,
  SHAPE_KINDS,
  USAGE_CONTEXTS,
} from "./report"
import type {
  EnvFile,
  Finding,
  Machine,
  MachineFinding,
  PerFileEntry,
  Report,
  Shape,
  Team,
  Trace,
  Usage,
  Variable,
} from "./report"

export const REPORT_ELEMENT_ID = "envsift-report"

export type ParseResult =
  | { ok: true; report: Report }
  | { ok: false; error: string }

class ReportError extends Error {}

type Json = Record<string, unknown>

function fail(path: string, expected: string): never {
  throw new ReportError(`${path || "report"} must be ${expected}.`)
}

function object(value: unknown, path: string): Json {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    fail(path, "an object")
  }
  return value as Json
}

function string(value: unknown, path: string): string {
  if (typeof value !== "string") fail(path, "a string")
  return value
}

function optionalString(value: unknown, path: string): string | undefined {
  return value === undefined ? undefined : string(value, path)
}

function boolean(value: unknown, path: string): boolean {
  if (typeof value !== "boolean") fail(path, "true or false")
  return value
}

function count(value: unknown, path: string, minimum = 0): number {
  if (
    typeof value !== "number" ||
    !Number.isInteger(value) ||
    value < minimum
  ) {
    fail(path, `a whole number of at least ${minimum}`)
  }
  return value
}

function optionalLine(value: unknown, path: string): number | undefined {
  return value === undefined ? undefined : count(value, path, 1)
}

function array<T>(
  value: unknown,
  path: string,
  item: (value: unknown, path: string) => T
): T[] {
  if (!Array.isArray(value)) fail(path, "a list")
  return value.map((entry, index) => item(entry, `${path}[${index}]`))
}

function strings(value: unknown, path: string): string[] {
  return array(value, path, string)
}

function oneOf<T extends string>(
  value: unknown,
  path: string,
  options: readonly T[]
): T {
  if (typeof value !== "string" || !options.includes(value as T)) {
    fail(path, `one of ${options.join(", ")}`)
  }
  return value as T
}

function withOptional<T extends object>(
  base: T,
  optional: Record<string, unknown>
): T {
  const result: Record<string, unknown> = {}
  Object.assign(result, base)
  for (const [key, value] of Object.entries(optional)) {
    if (value !== undefined) result[key] = value
  }
  return result as T
}

function parseShape(value: unknown, path: string): Shape {
  const input = object(value, path)
  return withOptional<Shape>(
    {
      kind: oneOf(input.kind, `${path}.kind`, SHAPE_KINDS),
      length: count(input.length, `${path}.length`),
      public: boolean(input.public, `${path}.public`),
    },
    {
      provider: optionalString(input.provider, `${path}.provider`),
      mode:
        input.mode === undefined
          ? undefined
          : oneOf(input.mode, `${path}.mode`, ["live", "test"] as const),
      host: optionalString(input.host, `${path}.host`),
      expiresAt: optionalString(input.expiresAt, `${path}.expiresAt`),
    }
  )
}

function parseEnvFile(value: unknown, path: string): EnvFile {
  const input = object(value, path)
  return {
    path: string(input.path, `${path}.path`),
    environment: string(input.environment, `${path}.environment`),
    variables: count(input.variables, `${path}.variables`),
    gitignored: boolean(input.gitignored, `${path}.gitignored`),
    tracked: boolean(input.tracked, `${path}.tracked`),
  }
}

function parsePerFile(value: unknown, path: string): PerFileEntry {
  const input = object(value, path)
  const fingerprint = optionalString(input.fingerprint, `${path}.fingerprint`)
  if (fingerprint !== undefined && !/^[0-9a-f]{16}$/.test(fingerprint)) {
    fail(`${path}.fingerprint`, "16 lowercase hex characters")
  }
  return withOptional<PerFileEntry>(
    { present: boolean(input.present, `${path}.present`) },
    {
      fingerprint,
      shape:
        input.shape === undefined
          ? undefined
          : parseShape(input.shape, `${path}.shape`),
      line: optionalLine(input.line, `${path}.line`),
    }
  )
}

function parseUsage(value: unknown, path: string): Usage {
  const input = object(value, path)
  return {
    file: string(input.file, `${path}.file`),
    line: count(input.line, `${path}.line`, 1),
    language: string(input.language, `${path}.language`),
    context: oneOf(input.context, `${path}.context`, USAGE_CONTEXTS),
  }
}

function parseVariable(value: unknown, path: string): Variable {
  const input = object(value, path)
  const perFileInput = object(input.perFile, `${path}.perFile`)
  const perFile: Record<string, PerFileEntry> = {}
  for (const [file, entry] of Object.entries(perFileInput)) {
    perFile[file] = parsePerFile(entry, `${path}.perFile["${file}"]`)
  }
  return {
    name: string(input.name, `${path}.name`),
    perFile,
    usages: array(input.usages, `${path}.usages`, parseUsage),
    public: boolean(input.public, `${path}.public`),
    secretLike: boolean(input.secretLike, `${path}.secretLike`),
  }
}

function parseFinding(value: unknown, path: string): Finding {
  const input = object(value, path)
  return withOptional<Finding>(
    {
      id: string(input.id, `${path}.id`),
      severity: oneOf(input.severity, `${path}.severity`, SEVERITIES),
      kind: oneOf(input.kind, `${path}.kind`, FINDING_KINDS),
      title: string(input.title, `${path}.title`),
      detail: string(input.detail, `${path}.detail`),
    },
    {
      variable: optionalString(input.variable, `${path}.variable`),
      file: optionalString(input.file, `${path}.file`),
      line: optionalLine(input.line, `${path}.line`),
      fix: optionalString(input.fix, `${path}.fix`),
      command: optionalString(input.command, `${path}.command`),
    }
  )
}

function parseTrace(value: unknown, path: string): Trace {
  const input = object(value, path)
  return {
    loads: array(input.loads, `${path}.loads`, (entry, entryPath) => {
      const load = object(entry, entryPath)
      return {
        file: string(load.file, `${entryPath}.file`),
        loader: string(load.loader, `${entryPath}.loader`),
        variables: count(load.variables, `${entryPath}.variables`),
        overrides: strings(load.overrides, `${entryPath}.overrides`),
      }
    }),
    reads: array(input.reads, `${path}.reads`, (entry, entryPath) => {
      const read = object(entry, entryPath)
      return {
        variable: string(read.variable, `${entryPath}.variable`),
        by: string(read.by, `${entryPath}.by`),
        count: count(read.count, `${entryPath}.count`),
      }
    }),
  }
}

function parseTeam(value: unknown, path: string): Team {
  const input = object(value, path)
  return {
    environments: array(
      input.environments,
      `${path}.environments`,
      (entry, entryPath) => {
        const environment = object(entry, entryPath)
        return {
          name: string(environment.name, `${entryPath}.name`),
          members: strings(environment.members, `${entryPath}.members`),
          variables: count(environment.variables, `${entryPath}.variables`),
        }
      }
    ),
  }
}

function parseMachineFinding(value: unknown, path: string): MachineFinding {
  const input = object(value, path)
  return withOptional<MachineFinding>(
    {
      location: string(input.location, `${path}.location`),
      kind: string(input.kind, `${path}.kind`),
      fingerprint: string(input.fingerprint, `${path}.fingerprint`),
      severity: string(input.severity, `${path}.severity`),
    },
    { provider: optionalString(input.provider, `${path}.provider`) }
  )
}

function parseMachine(value: unknown, path: string): Machine {
  const input = object(value, path)
  return {
    findings: array(input.findings, `${path}.findings`, parseMachineFinding),
  }
}

function validate(value: unknown): Report {
  const input = object(value, "")
  if (input.schemaVersion !== 1) {
    throw new ReportError(
      "This report uses an unsupported schema version. Update envsift or this viewer."
    )
  }
  const tool = object(input.tool, "tool")
  if (tool.name !== "envsift") fail("tool.name", '"envsift"')
  const project = object(input.project, "project")
  if (project.root !== ".") fail("project.root", '"."')
  const score = object(input.score, "score")
  const scoreValue = score.value
  if (
    typeof scoreValue !== "number" ||
    !Number.isFinite(scoreValue) ||
    scoreValue < 0 ||
    scoreValue > 100
  ) {
    fail("score.value", "a number from 0 to 100")
  }

  return withOptional<Report>(
    {
      schemaVersion: 1,
      generatedAt: string(input.generatedAt, "generatedAt"),
      tool: { name: "envsift", version: string(tool.version, "tool.version") },
      project: {
        name: string(project.name, "project.name"),
        root: ".",
        frameworks: strings(project.frameworks, "project.frameworks"),
        packageManagers: strings(
          project.packageManagers,
          "project.packageManagers"
        ),
      },
      envFiles: array(input.envFiles, "envFiles", parseEnvFile),
      variables: array(input.variables, "variables", parseVariable),
      findings: array(input.findings, "findings", parseFinding),
      score: {
        value: scoreValue,
        grade: oneOf(score.grade, "score.grade", GRADES),
      },
    },
    {
      trace:
        input.trace === undefined
          ? undefined
          : parseTrace(input.trace, "trace"),
      team:
        input.team === undefined ? undefined : parseTeam(input.team, "team"),
      machine:
        input.machine === undefined
          ? undefined
          : parseMachine(input.machine, "machine"),
    }
  )
}

/** Validates an already-parsed value against the report model. */
export function parseReport(value: unknown): ParseResult {
  try {
    return { ok: true, report: validate(value) }
  } catch (error) {
    if (error instanceof ReportError) return { ok: false, error: error.message }
    throw error
  }
}

/** Parses report JSON text. */
export function parseReportText(text: string): ParseResult {
  let value: unknown
  try {
    value = JSON.parse(text)
  } catch {
    return { ok: false, error: "This file is not valid JSON." }
  }
  return parseReport(value)
}

/**
 * Reads the report the CLI injects as
 * `<script type="application/json" id="envsift-report">`.
 * Returns `undefined` when the page has no report.
 */
export function readEmbeddedReport(
  root: Pick<Document, "getElementById"> = document
): ParseResult | undefined {
  const element = root.getElementById(REPORT_ELEMENT_ID)
  const text = element?.textContent?.trim()
  if (!text) return undefined
  return parseReportText(text)
}

function base64UrlToBytes(value: string) {
  const base64 = value.replaceAll("-", "+").replaceAll("_", "/")
  const padded = base64 + "=".repeat((4 - (base64.length % 4)) % 4)
  const binary = atob(padded)
  const bytes = new Uint8Array(binary.length)
  for (let index = 0; index < binary.length; index += 1) {
    bytes[index] = binary.charCodeAt(index)
  }
  return bytes
}

function bytesToBase64Url(bytes: Uint8Array) {
  let binary = ""
  for (const byte of bytes) binary += String.fromCharCode(byte)
  return btoa(binary)
    .replaceAll("+", "-")
    .replaceAll("/", "_")
    .replace(/=+$/, "")
}

async function pipe(bytes: Uint8Array, stream: GenericTransformStream) {
  const output = new Blob([bytes as BlobPart]).stream().pipeThrough(stream)
  return new Uint8Array(await new Response(output).arrayBuffer())
}

/** Reads `data=` from a URL fragment (deflate-raw, then base64url). */
export function reportDataFromHash(hash: string): string | undefined {
  const params = new URLSearchParams(hash.replace(/^#/, ""))
  return params.get("data") ?? undefined
}

/** Decodes a `#data=` payload: base64url of deflate-raw compressed JSON. */
export async function decodeReportData(data: string): Promise<ParseResult> {
  let text: string
  try {
    const bytes = await pipe(
      base64UrlToBytes(data),
      new DecompressionStream("deflate-raw")
    )
    text = new TextDecoder().decode(bytes)
  } catch {
    return { ok: false, error: "The report link is damaged or incomplete." }
  }
  return parseReportText(text)
}

/** Encodes a report for a `#data=` fragment. */
export async function encodeReportData(report: Report): Promise<string> {
  const bytes = await pipe(
    new TextEncoder().encode(JSON.stringify(report)),
    new CompressionStream("deflate-raw")
  )
  return bytesToBase64Url(bytes)
}
