import { parseEnv } from "./env"
import type { EnvEntry } from "./env"
import {
  isSecretLikeName,
  loadSecretRules,
  matchSecretRule,
  publicPrefixOf,
} from "./rules"
import type { SecretRules } from "./rules"

export type ScoreCategoryId =
  | "secrets"
  | "public-exposure"
  | "weak-values"
  | "example"
  | "duplicates"
  | "format"
  | "naming"

export type ScoreSeverity = "critical" | "high" | "medium" | "low"
export type ScoreGrade = "A" | "B" | "C" | "D" | "F"
export type ScoreBand =
  | "spotless"
  | "tidy"
  | "decent"
  | "messy"
  | "risky"
  | "on-fire"

/** One problem found in the file. Never carries a value, only names. */
export type ScoreFinding = {
  id: string
  category: ScoreCategoryId
  severity: ScoreSeverity
  title: string
  fix: string
  variable?: string
  line?: number
  file: "env" | "example"
  provider?: string
  revokeUrl?: string
}

export type ScoreCategoryResult = {
  id: ScoreCategoryId
  label: string
  description: string
  weight: number
  penalty: number
  /** 0-100 for this category alone. */
  score: number
  findings: number
  checked: boolean
}

export type EnvScore = {
  score: number
  grade: ScoreGrade
  band: ScoreBand
  variableCount: number
  exampleProvided: boolean
  categories: ScoreCategoryResult[]
  findings: ScoreFinding[]
}

export type ScoreOptions = {
  /** Optional `.env.example` content to compare names against. */
  example?: string
  /** Secret rules; defaults to built-in fallbacks with no provider rules. */
  rules?: SecretRules
}

/** Categories in display order. Weights add up to 100. */
export const SCORE_CATEGORIES: ReadonlyArray<{
  id: ScoreCategoryId
  label: string
  description: string
  weight: number
}> = [
  {
    id: "secrets",
    label: "Secrets in plain files",
    description: "Live provider keys and private keys stored as plain text.",
    weight: 25,
  },
  {
    id: "public-exposure",
    label: "Public prefix exposure",
    description:
      "Secrets behind prefixes like NEXT_PUBLIC_ or VITE_ that ship to browsers.",
    weight: 20,
  },
  {
    id: "weak-values",
    label: "Weak or placeholder values",
    description: "Secrets that are empty, very short, or left as placeholders.",
    weight: 15,
  },
  {
    id: "example",
    label: "Missing from example",
    description: "Names that differ between .env and .env.example.",
    weight: 15,
  },
  {
    id: "duplicates",
    label: "Duplicates",
    description: "Variables assigned more than once.",
    weight: 10,
  },
  {
    id: "format",
    label: "Quoting and format",
    description:
      "Invalid lines, unclosed quotes, stray whitespace, and references.",
    weight: 10,
  },
  {
    id: "naming",
    label: "Naming",
    description: "Names that are not UPPER_SNAKE_CASE or clash by case.",
    weight: 5,
  },
]

export const SEVERITY_PENALTY: Record<ScoreSeverity, number> = {
  critical: 25,
  high: 12,
  medium: 6,
  low: 2,
}

const SEVERITY_ORDER: Record<ScoreSeverity, number> = {
  critical: 0,
  high: 1,
  medium: 2,
  low: 3,
}

const PLACEHOLDER_PATTERN =
  /^(?:<.*>|\[.*\]|\{\{.*\}\}|x{3,}|\*{3,}|\.{3,}|todo|tbd|fixme|replace[-_ ]?me|change[-_ ]?me|your[-_ ].*|dummy|placeholder|null|undefined|none)$/i
const PUBLIC_SECRET_WORDS = ["SECRET", "PASSWORD", "PRIVATE_KEY", "CREDENTIAL"]
const PUBLIC_REVIEW_WORDS = ["TOKEN", "API_KEY", "ACCESS_KEY"]
const PRIVATE_KEY_PATTERN = /-----BEGIN [A-Z ]*PRIVATE KEY-----/
const UPPER_SNAKE_CASE = /^[A-Z][A-Z0-9_]*$/
const MIN_SECRET_LENGTH = 8

const EMPTY_RULES = /* @__PURE__ */ loadSecretRules({})

export function scoreGrade(score: number): ScoreGrade {
  if (score >= 90) return "A"
  if (score >= 80) return "B"
  if (score >= 70) return "C"
  if (score >= 60) return "D"
  return "F"
}

export function scoreBand(score: number): ScoreBand {
  if (score >= 100) return "spotless"
  if (score >= 90) return "tidy"
  if (score >= 75) return "decent"
  if (score >= 60) return "messy"
  if (score >= 40) return "risky"
  return "on-fire"
}

function lastEntries(entries: EnvEntry[]) {
  const byKey = new Map<string, EnvEntry>()
  entries.forEach((entry) => byKey.set(entry.key, entry))
  return [...byKey.values()]
}

function suggestedName(name: string) {
  return name
    .replace(/([a-z0-9])([A-Z])/g, "$1_$2")
    .toUpperCase()
    .replace(/[^A-Z0-9_]/g, "_")
}

function rawValueAt(lines: string[], line: number) {
  const match = (lines[line - 1] ?? "").match(
    /^\s*(?:export\s+)?[^=]+?\s*=(.*)$/
  )
  return match ? match[1].trim() : ""
}

class FindingList {
  readonly items: ScoreFinding[] = []
  private readonly seen = new Set<string>()

  add(finding: ScoreFinding) {
    if (this.seen.has(finding.id)) return
    this.seen.add(finding.id)
    this.items.push(finding)
  }
}

function checkSecrets(
  entries: EnvEntry[],
  rules: SecretRules,
  findings: FindingList
) {
  for (const entry of entries) {
    const prefix = publicPrefixOf(rules, entry.key)
    const rule = matchSecretRule(rules, entry.value)

    if (prefix) {
      const bareName = entry.key.slice(prefix.prefix.length).toUpperCase()
      if (rule) {
        findings.add({
          id: `public-exposure:${entry.key}:rule`,
          category: "public-exposure",
          severity: rule.mode === "test" ? "high" : "critical",
          title: `${rule.label} behind the public ${prefix.prefix} prefix`,
          fix: `Anything prefixed with ${prefix.prefix} is bundled into browser code. Rotate this key, drop the prefix, and read it on the server only.`,
          variable: entry.key,
          line: entry.line,
          file: "env",
          provider: rule.provider,
          revokeUrl: rule.revokeUrl,
        })
      } else if (PUBLIC_SECRET_WORDS.some((word) => bareName.includes(word))) {
        findings.add({
          id: `public-exposure:${entry.key}:name`,
          category: "public-exposure",
          severity: "high",
          title: `Secret-sounding name with the public ${prefix.prefix} prefix`,
          fix: `${prefix.prefix} values end up in the client bundle. Drop the prefix and use it from server code, or rotate it if it already shipped.`,
          variable: entry.key,
          line: entry.line,
          file: "env",
        })
      } else if (PUBLIC_REVIEW_WORDS.some((word) => bareName.includes(word))) {
        findings.add({
          id: `public-exposure:${entry.key}:review`,
          category: "public-exposure",
          severity: "low",
          title: `Key exposed to the browser through ${prefix.prefix}`,
          fix: "Fine for publishable keys (maps, analytics, Stripe pk_). Make sure this one is meant to be public and restricted by domain.",
          variable: entry.key,
          line: entry.line,
          file: "env",
        })
      }
      continue
    }

    if (rule) {
      const live = rule.mode === "live"
      findings.add({
        id: `secrets:${entry.key}:${rule.id}`,
        category: "secrets",
        severity: live
          ? "high"
          : rule.mode === "test"
            ? "low"
            : rule.severity === "critical" || rule.severity === "high"
              ? "medium"
              : "low",
        title: live
          ? `${rule.label} (live) in a plain-text file`
          : `${rule.label} in a plain-text file`,
        fix: live
          ? "Use a test or restricted key for local work. Keep live keys in your platform's secret store or share them encrypted (envsift send / envsift team)."
          : "Keep this file out of git and share it encrypted, never over chat.",
        variable: entry.key,
        line: entry.line,
        file: "env",
        provider: rule.provider,
        revokeUrl: rule.revokeUrl,
      })
    } else if (PRIVATE_KEY_PATTERN.test(entry.value)) {
      findings.add({
        id: `secrets:${entry.key}:private-key`,
        category: "secrets",
        severity: "medium",
        title: "Private key pasted inline",
        fix: "Store the key as a file outside the repo and point to it with a path variable, or keep it in a secret manager.",
        variable: entry.key,
        line: entry.line,
        file: "env",
      })
    }
  }
}

function checkWeakValues(
  entries: EnvEntry[],
  rules: SecretRules,
  findings: FindingList
) {
  for (const entry of entries) {
    const value = entry.value.trim()
    const secretLike =
      isSecretLikeName(rules, entry.key) && !publicPrefixOf(rules, entry.key)
    const placeholder = PLACEHOLDER_PATTERN.test(value)

    if (!secretLike) {
      if (value && placeholder) {
        findings.add({
          id: `weak-values:${entry.key}:placeholder`,
          category: "weak-values",
          severity: "low",
          title: "Placeholder value left in",
          fix: "Replace the placeholder with a real value, or leave it empty so the app fails loudly.",
          variable: entry.key,
          line: entry.line,
          file: "env",
        })
      }
      continue
    }

    if (!value) {
      findings.add({
        id: `weak-values:${entry.key}:empty`,
        category: "weak-values",
        severity: "low",
        title: "Secret is empty",
        fix: "Fill it in, or remove it if nothing reads it anymore.",
        variable: entry.key,
        line: entry.line,
        file: "env",
      })
    } else if (placeholder || rules.weakValues.includes(value.toLowerCase())) {
      findings.add({
        id: `weak-values:${entry.key}:weak`,
        category: "weak-values",
        severity: "medium",
        title: "Weak or placeholder secret",
        fix: "Generate a real random value, for example: openssl rand -hex 32",
        variable: entry.key,
        line: entry.line,
        file: "env",
      })
    } else if (
      value.length < MIN_SECRET_LENGTH &&
      !matchSecretRule(rules, value)
    ) {
      findings.add({
        id: `weak-values:${entry.key}:short`,
        category: "weak-values",
        severity: "medium",
        title: `Secret is shorter than ${MIN_SECRET_LENGTH} characters`,
        fix: "Short secrets are easy to guess. Generate at least 32 random bytes: openssl rand -hex 32",
        variable: entry.key,
        line: entry.line,
        file: "env",
      })
    }
  }
}

function checkExample(
  entries: EnvEntry[],
  example: string,
  rules: SecretRules,
  findings: FindingList
) {
  const exampleDocument = parseEnv(example)
  const exampleEntries = lastEntries(exampleDocument.entries)
  const envKeys = new Set(entries.map(({ key }) => key))
  const exampleKeys = new Set(exampleEntries.map(({ key }) => key))

  for (const entry of entries) {
    if (exampleKeys.has(entry.key)) continue
    findings.add({
      id: `example:${entry.key}:missing-in-example`,
      category: "example",
      severity: "low",
      title: "Missing from .env.example",
      fix: `Add ${entry.key}= to .env.example so teammates know it exists.`,
      variable: entry.key,
      line: entry.line,
      file: "env",
    })
  }

  for (const entry of exampleEntries) {
    if (!envKeys.has(entry.key)) {
      findings.add({
        id: `example:${entry.key}:missing-locally`,
        category: "example",
        severity: "medium",
        title: "In .env.example but missing here",
        fix: "Add a value, or remove it from the example if the app no longer reads it.",
        variable: entry.key,
        line: entry.line,
        file: "example",
      })
    }

    const rule = matchSecretRule(rules, entry.value)
    if (rule || PRIVATE_KEY_PATTERN.test(entry.value)) {
      findings.add({
        id: `secrets:${entry.key}:example`,
        category: "secrets",
        severity: rule?.mode === "test" ? "medium" : "critical",
        title: rule
          ? `${rule.label} committed in .env.example`
          : "Private key committed in .env.example",
        fix: "Example files are committed. Replace the value with an empty one and rotate the key.",
        variable: entry.key,
        line: entry.line,
        file: "example",
        provider: rule?.provider,
        revokeUrl: rule?.revokeUrl,
      })
    }
  }
}

function checkDuplicates(
  allEntries: EnvEntry[],
  duplicateKeys: string[],
  findings: FindingList
) {
  for (const key of duplicateKeys) {
    const lines = allEntries
      .filter((entry) => entry.key === key)
      .map(({ line }) => line)
    findings.add({
      id: `duplicates:${key}`,
      category: "duplicates",
      severity: "medium",
      title: `Defined ${lines.length} times (lines ${lines.join(", ")})`,
      fix: "Keep one assignment. Most loaders use the last one, but not all of them agree.",
      variable: key,
      line: lines.at(-1),
      file: "env",
    })
  }
}

function checkFormat(
  source: string,
  document: ReturnType<typeof parseEnv>,
  entries: EnvEntry[],
  findings: FindingList
) {
  const lines = source.split(/\r?\n/)

  document.issues.forEach((issue, index) => {
    if (issue.severity === "error") {
      findings.add({
        id: `format:error:${issue.line}`,
        category: "format",
        severity: "high",
        title: issue.key
          ? "The quotes around the value do not add up"
          : `Line ${issue.line} is not a valid KEY=value assignment`,
        fix: issue.key
          ? "Close the quote and put nothing but a comment after it. Loaders disagree on what this line means."
          : "Use KEY=value with letters, digits and underscores in the name.",
        variable: issue.key,
        line: issue.line,
        file: "env",
      })
    } else if (issue.message.startsWith("Not every tool reads KEY: value")) {
      findings.add({
        id: `format:colon:${issue.line}`,
        category: "format",
        severity: "low",
        title: "Written as KEY: value",
        fix: "Write KEY=value. dotenv reads the colon form, but shells and many other tools do not.",
        variable: issue.key,
        line: issue.line,
        file: "env",
      })
    } else if (issue.message.startsWith("Leading or trailing whitespace")) {
      findings.add({
        id: `format:whitespace:${issue.line}`,
        category: "format",
        severity: "low",
        title: "Stray whitespace around the line",
        fix: "Trim the line. Some loaders keep the spaces, others drop them.",
        variable: issue.key,
        line: issue.line,
        file: "env",
      })
    } else if (issue.message.startsWith("The value stops at #")) {
      findings.add({
        id: `format:hash:${issue.line}`,
        category: "format",
        severity: "medium",
        title: "The value is cut off at #",
        fix: "Put the value in quotes. dotenv and Node drop everything from the #, other loaders keep it.",
        variable: issue.key,
        line: issue.line,
        file: "env",
      })
    } else if (issue.message.startsWith("References missing variable")) {
      const reference = issue.message
        .replace("References missing variable ", "")
        .replace(/\.$/, "")
      findings.add({
        id: `format:reference:${issue.line}:${index}`,
        category: "format",
        severity: "low",
        title: `References \${${reference}}, which is not defined`,
        fix: `Define ${reference} in this file, or make sure your loader expands it from the environment.`,
        variable: issue.key,
        line: issue.line,
        file: "env",
      })
    }
  })

  for (const entry of entries) {
    const raw = rawValueAt(lines, entry.line)
    const quoted = /^["'`]/.test(raw)
    if (!quoted && /\s/.test(entry.value)) {
      findings.add({
        id: `format:${entry.key}:unquoted-spaces`,
        category: "format",
        severity: "low",
        title: "Value with spaces is not quoted",
        fix: 'Wrap the value in double quotes so shells and Docker read it the same way, e.g. NAME="two words".',
        variable: entry.key,
        line: entry.line,
        file: "env",
      })
    }
  }
}

function checkNaming(entries: EnvEntry[], findings: FindingList) {
  const byUpper = new Map<string, string[]>()
  for (const entry of entries) {
    const upper = entry.key.toUpperCase()
    byUpper.set(upper, [...(byUpper.get(upper) ?? []), entry.key])

    if (!UPPER_SNAKE_CASE.test(entry.key)) {
      findings.add({
        id: `naming:${entry.key}:case`,
        category: "naming",
        severity: "low",
        title: "Not UPPER_SNAKE_CASE",
        fix: `Rename it to ${suggestedName(entry.key)} and update the code that reads it.`,
        variable: entry.key,
        line: entry.line,
        file: "env",
      })
    }
  }

  for (const [upper, names] of byUpper) {
    if (names.length < 2) continue
    findings.add({
      id: `naming:${upper}:case-clash`,
      category: "naming",
      severity: "medium",
      title: `Same name in different case: ${names.join(", ")}`,
      fix: "Names are case-sensitive on Linux and macOS but not on Windows. Keep one spelling.",
      variable: names[0],
      file: "env",
    })
  }
}

/**
 * Scores the hygiene of an ENV file from 0 to 100. Pure: no I/O, and the
 * result only contains variable names, line numbers and counts, never values.
 */
export function scoreEnv(source: string, options: ScoreOptions = {}): EnvScore {
  const rules = options.rules ?? EMPTY_RULES
  const document = parseEnv(source)
  const entries = lastEntries(document.entries)
  const exampleProvided = Boolean(options.example?.trim())
  const findings = new FindingList()

  checkSecrets(entries, rules, findings)
  checkWeakValues(entries, rules, findings)
  if (exampleProvided) {
    checkExample(entries, options.example ?? "", rules, findings)
  }
  checkDuplicates(document.entries, document.duplicateKeys, findings)
  checkFormat(source, document, entries, findings)
  checkNaming(entries, findings)

  const categories = SCORE_CATEGORIES.map((category) => {
    const categoryFindings = findings.items.filter(
      (finding) => finding.category === category.id
    )
    const penalty = Math.min(
      category.weight,
      categoryFindings.reduce(
        (total, finding) => total + SEVERITY_PENALTY[finding.severity],
        0
      )
    )
    return {
      ...category,
      penalty,
      score: Math.round(100 * (1 - penalty / category.weight)),
      findings: categoryFindings.length,
      checked: category.id !== "example" || exampleProvided,
    }
  })

  const score = Math.max(
    0,
    100 - categories.reduce((total, category) => total + category.penalty, 0)
  )
  const categoryOrder = new Map(
    SCORE_CATEGORIES.map(({ id }, index) => [id, index])
  )
  const sorted = [...findings.items].sort(
    (left, right) =>
      SEVERITY_ORDER[left.severity] - SEVERITY_ORDER[right.severity] ||
      (categoryOrder.get(left.category) ?? 0) -
        (categoryOrder.get(right.category) ?? 0) ||
      (left.line ?? 0) - (right.line ?? 0)
  )

  return {
    score,
    grade: scoreGrade(score),
    band: scoreBand(score),
    variableCount: entries.length,
    exampleProvided,
    categories,
    findings: sorted,
  }
}

const BADGE_COLORS: Record<ScoreGrade, string> = {
  A: "brightgreen",
  B: "green",
  C: "yellow",
  D: "orange",
  F: "red",
}

/** shields.io badge markdown for a score. Contains no file data. */
export function scoreBadgeMarkdown(
  result: Pick<EnvScore, "score" | "grade">,
  link = "https://envsift.damnlabs.com/score"
) {
  const message = encodeURIComponent(`${result.score}/100 ${result.grade}`)
  const image = `https://img.shields.io/badge/env%20hygiene-${message}-${BADGE_COLORS[result.grade]}`
  return `[![env hygiene: ${result.score}/100](${image})](${link})`
}
