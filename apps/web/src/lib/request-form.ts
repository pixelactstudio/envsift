import { formatEnv } from "@envsift/core"
import type { RequestField } from "@envsift/crypto"
import knownVars from "@envsift/rules/known-vars.json"

const ASSIGNMENT = /^\s*(?:export\s+)?([A-Za-z_][A-Za-z0-9_.-]*)\s*=(.*)$/
const SECRET_NAME =
  /(SECRET|TOKEN|PASSWORD|PASSWD|PRIVATE|CREDENTIAL|API_?KEY|ACCESS_KEY|DSN|DATABASE_URL|_KEY$)/i
const PUBLIC_PREFIX =
  /^(NEXT_PUBLIC_|VITE_|EXPO_PUBLIC_|PUBLIC_|REACT_APP_|NUXT_PUBLIC_|GATSBY_)/
const MAX_HELP = 280

type KnownVariable = { name: string; description?: string; secret?: boolean }

const KNOWN = new Map(
  (knownVars.variables as KnownVariable[]).map((item) => [item.name, item])
)

function exampleValue(raw: string) {
  const value = raw.trim().replace(/\s+#.*$/, "")
  return value.replace(/^(['"])(.*)\1$/, "$2")
}

/**
 * Builds request form fields from an `.env.example`: comment lines directly
 * above a variable become its help text; example values are only shown for
 * variables that do not look secret.
 */
export function requestFieldsFromExample(source: string): RequestField[] {
  const fields = new Map<string, RequestField>()
  let comments: string[] = []

  for (const line of source.split(/\r?\n/)) {
    const trimmed = line.trim()
    if (!trimmed) {
      comments = []
      continue
    }
    if (trimmed.startsWith("#")) {
      comments.push(trimmed.replace(/^#+\s?/, ""))
      continue
    }
    const match = ASSIGNMENT.exec(line)
    if (!match) {
      comments = []
      continue
    }
    const [, name, raw] = match
    const known = KNOWN.get(name)
    const secret =
      known?.secret ?? (!PUBLIC_PREFIX.test(name) && SECRET_NAME.test(name))
    const optional = comments.some((comment) => /optional/i.test(comment))
    const value = exampleValue(raw)
    const helpParts = [
      ...comments.filter((comment) => !/^@?optional$/i.test(comment)),
      ...(comments.length || !known?.description ? [] : [known.description]),
      ...(value && !secret ? [`Example: ${value}`] : []),
    ]
    const help = helpParts.join(" ").slice(0, MAX_HELP)
    fields.set(name, {
      name,
      ...(help ? { help } : {}),
      secret,
      required: !optional,
    })
    comments = []
  }

  return [...fields.values()]
}

/** Serializes filled-in answers as an `.env`, skipping empty optional ones. */
export function answersToEnv(
  fields: readonly RequestField[],
  answers: Partial<Record<string, string>>
) {
  const missing = fields
    .filter((field) => field.required && !answers[field.name])
    .map((field) => field.name)
  const entries = fields.flatMap((field) => {
    const value = answers[field.name] ?? ""
    return value ? [{ key: field.name, value }] : []
  })
  return { env: formatEnv(entries), count: entries.length, missing }
}
