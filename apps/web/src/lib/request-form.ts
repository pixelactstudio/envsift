import { formatEnv, parseEnv } from "@envsift/core"
import type { RequestField } from "@envsift/crypto"
import knownVars from "@envsift/rules/known-vars.json"

const SECRET_NAME =
  /(SECRET|TOKEN|PASSWORD|PASSWD|PRIVATE|CREDENTIAL|API_?KEY|ACCESS_KEY|DSN|DATABASE_URL|_KEY$)/i
const PUBLIC_PREFIX =
  /^(NEXT_PUBLIC_|VITE_|EXPO_PUBLIC_|PUBLIC_|REACT_APP_|NUXT_PUBLIC_|GATSBY_)/
const CREDENTIAL_URL = /:\/\/[^/@\s]*:[^/@\s]+@/
const MAX_HELP = 280

type KnownVariable = {
  name: string
  description?: string
  sensitive?: boolean
}

const KNOWN = new Map(
  (knownVars.variables as KnownVariable[]).map((item) => [item.name, item])
)

/**
 * Builds request form fields from an `.env.example`: comment lines directly
 * above a variable become its help text; example values are only shown for
 * variables that do not look secret.
 */
export function requestFieldsFromExample(source: string): RequestField[] {
  const fields = new Map<string, RequestField>()
  const lines = source.split(/\r\n?|\n/)
  // The first line after the previous value. Lines of a multi-line value are
  // not comments, even when they start with "#".
  let floor = 0

  for (const { key: name, value, line } of parseEnv(source).entries) {
    const comments: string[] = []
    for (let index = line - 2; index >= floor; index -= 1) {
      const above = lines[index]!.trim()
      if (!above.startsWith("#")) break
      comments.unshift(above.replace(/^#+\s?/, ""))
    }
    // The value ends on the first line that completes it. Its newlines do not
    // tell: "\n" in double quotes is one too.
    floor = line
    while (
      floor < lines.length &&
      parseEnv(lines.slice(line - 1, floor).join("\n")).entries[0]?.value !==
        value
    ) {
      floor += 1
    }

    const known = KNOWN.get(name)
    // Example values of secrets must not end up in the request link.
    const secret =
      CREDENTIAL_URL.test(value) ||
      (known?.sensitive ??
        (!PUBLIC_PREFIX.test(name) && SECRET_NAME.test(name)))
    const optional = comments.some((comment) => /optional/i.test(comment))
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
