/** Severity used by secret rules and score findings. */
export type RuleSeverity = "critical" | "high" | "medium" | "low" | "info"

/** One provider rule from `@envsift/rules/secret-rules.json`. */
export type SecretRule = {
  id: string
  provider: string
  label: string
  pattern: string
  mode?: "live" | "test"
  severity: RuleSeverity
  revokeUrl?: string
  docsUrl?: string
  keywords: string[]
}

export type PublicPrefix = { prefix: string; framework: string }

/** A rule with its pattern compiled for JavaScript. */
export type CompiledSecretRule = SecretRule & { regex: RegExp }

export type SecretRules = {
  version: number
  rules: CompiledSecretRule[]
  genericNames: string[]
  weakValues: string[]
  publicPrefixes: PublicPrefix[]
}

const SEVERITIES: readonly RuleSeverity[] = [
  "critical",
  "high",
  "medium",
  "low",
  "info",
]

const FALLBACK_GENERIC_NAMES = [
  "SECRET",
  "TOKEN",
  "PASSWORD",
  "PRIVATE_KEY",
  "API_KEY",
  "ACCESS_KEY",
  "CREDENTIALS",
]

const FALLBACK_WEAK_VALUES = [
  "secret",
  "changeme",
  "password",
  "test",
  "1234",
  "example",
  "your-secret-here",
]

const FALLBACK_PUBLIC_PREFIXES: PublicPrefix[] = [
  { prefix: "NEXT_PUBLIC_", framework: "next" },
  { prefix: "VITE_", framework: "vite" },
  { prefix: "EXPO_PUBLIC_", framework: "expo" },
  { prefix: "PUBLIC_", framework: "sveltekit/astro" },
  { prefix: "REACT_APP_", framework: "cra" },
  { prefix: "NUXT_PUBLIC_", framework: "nuxt" },
  { prefix: "GATSBY_", framework: "gatsby" },
]

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

function stringList(value: unknown, fallback: string[]) {
  if (!Array.isArray(value)) return fallback
  const list = value.filter(
    (item): item is string => typeof item === "string" && item.length > 0
  )
  return list.length ? list : fallback
}

function optionalString(value: unknown) {
  return typeof value === "string" && value ? value : undefined
}

/**
 * Compiles a Rust-compatible pattern for JavaScript. A leading `(?i)` flag
 * group (valid in Rust `regex`, not in JS) becomes the `i` flag.
 */
export function compileRulePattern(pattern: string): RegExp | undefined {
  let source = pattern
  let flags = ""
  if (source.startsWith("(?i)")) {
    source = source.slice(4)
    flags = "i"
  }
  try {
    return new RegExp(source, flags)
  } catch {
    return undefined
  }
}

function compileRule(value: unknown): CompiledSecretRule | undefined {
  if (!isRecord(value)) return undefined
  const id = optionalString(value.id)
  const pattern = optionalString(value.pattern)
  if (!id || !pattern) return undefined
  const regex = compileRulePattern(pattern)
  if (!regex) return undefined

  const severity = SEVERITIES.includes(value.severity as RuleSeverity)
    ? (value.severity as RuleSeverity)
    : "high"
  const mode =
    value.mode === "live" || value.mode === "test" ? value.mode : undefined

  return {
    id,
    provider: optionalString(value.provider) ?? "Unknown provider",
    label: optionalString(value.label) ?? id,
    pattern,
    mode,
    severity,
    revokeUrl: optionalString(value.revokeUrl),
    docsUrl: optionalString(value.docsUrl),
    keywords: stringList(value.keywords, []),
    regex,
  }
}

function publicPrefixes(value: unknown) {
  if (!Array.isArray(value)) return FALLBACK_PUBLIC_PREFIXES
  const list = value.flatMap((item) => {
    if (!isRecord(item)) return []
    const prefix = optionalString(item.prefix)
    if (!prefix) return []
    return [{ prefix, framework: optionalString(item.framework) ?? "" }]
  })
  return list.length ? list : FALLBACK_PUBLIC_PREFIXES
}

/**
 * Reads secret rules data (shape of `secret-rules.json`). Tolerates an empty
 * or placeholder file: missing lists fall back to built-in defaults and rules
 * with missing fields or patterns that do not compile in JS are skipped.
 */
export function loadSecretRules(data: unknown): SecretRules {
  const source = isRecord(data) ? data : {}
  const rules = Array.isArray(source.rules)
    ? source.rules.flatMap((rule) => {
        const compiled = compileRule(rule)
        return compiled ? [compiled] : []
      })
    : []

  return {
    version: typeof source.version === "number" ? source.version : 1,
    rules,
    genericNames: stringList(source.genericNames, FALLBACK_GENERIC_NAMES).map(
      (name) => name.toUpperCase()
    ),
    weakValues: stringList(source.weakValues, FALLBACK_WEAK_VALUES).map(
      (value) => value.toLowerCase()
    ),
    publicPrefixes: publicPrefixes(source.publicPrefixes),
  }
}

/** Returns the first rule whose pattern matches the value. */
export function matchSecretRule(
  rules: SecretRules,
  value: string
): CompiledSecretRule | undefined {
  if (!value) return undefined
  return rules.rules.find((rule) => {
    if (
      rule.keywords.length &&
      !rule.keywords.some((keyword) =>
        value.toLowerCase().includes(keyword.toLowerCase())
      )
    ) {
      return false
    }
    rule.regex.lastIndex = 0
    return rule.regex.test(value)
  })
}

/** True when the variable name contains a generic secret word. */
export function isSecretLikeName(rules: SecretRules, name: string) {
  const upper = name.toUpperCase()
  return rules.genericNames.some((word) => upper.includes(word))
}

/** The public (client-exposed) prefix of a variable name, if any. */
export function publicPrefixOf(
  rules: SecretRules,
  name: string
): PublicPrefix | undefined {
  const upper = name.toUpperCase()
  return [...rules.publicPrefixes]
    .sort((left, right) => right.prefix.length - left.prefix.length)
    .find(({ prefix }) => upper.startsWith(prefix.toUpperCase()))
}
