import { ENV_KEY_PATTERN, UNQUOTED_ENV_VALUE_PATTERN } from "./constants"
import { DEFAULT_SECRET_RULES } from "./default-rules"
import { BEGIN, isKeyLine, keyBlock } from "./key-block"

export type EnvEntry = {
  key: string
  value: string
  line: number
}

export type EnvIssue = {
  severity: "error" | "warning"
  line: number
  key?: string
  message: string
}

export type EnvDocument = {
  entries: EnvEntry[]
  issues: EnvIssue[]
  duplicateKeys: string[]
}

export type EnvFormat = "env" | "json" | "shell" | "docker"
export type EnvQuoteMode = "smart" | "always" | "never"
export type MergeWinner = "left" | "right" | "manual"
export type MergeResolution = "left" | "right"
/** `left` keeps File A's lines and adds what only File B has. */
export type MergeLayout = "sorted" | "left"
export type DockerValueMode = "values" | "references"

type ParsedEntry = EnvEntry & {
  lastLine: number
  exported: boolean
  /** What follows the value on its last line: spacing and a comment, or "". */
  comment: string
  /** The assignment as it is written, up to where its value ends. */
  written: string
}

const INVALID_LINE = "Expected a KEY=value assignment."
const WHITESPACE =
  "Leading or trailing whitespace may behave differently across runtimes."
const COLON = "Not every tool reads KEY: value; write KEY=value."
const NOT_PORTABLE =
  "Shells cannot set this name; use letters, digits and underscores, and no digit first."
const UNCLOSED_QUOTE = "The quoted value is not closed."
const TEXT_AFTER_QUOTE = "There is text after the closing quote."
const HASH_CUTS = "The value stops at #; put it in quotes to keep the rest."
const UNQUOTED_KEY =
  "Most tools read only the first line of a key without quotes."
const DUPLICATE_KEY = "Duplicate key; the last value usually wins."
const EMPTY_VALUE = "This variable has an empty value."

/** `KEY=value` or `KEY: value` up to the value, with an optional `export` in front. */
const ASSIGNMENT = /^\s*(export\s+)?([\w.-]+)(?:\s*=|(:)\s)\s*/

const QUOTES = ['"', "'", "`"]

function lineEnd(text: string, from: number) {
  const end = text.indexOf("\n", from)
  return end === -1 ? text.length : end
}

/**
 * The quote that closes the value opened at `open`: only a comment may follow it on its line.
 * A quote after a backslash can close the value too, but a later one is preferred.
 */
function closingQuote(text: string, open: number) {
  const quote = text[open]
  const endsLine = /[^\S\n]*(?:[#\n]|$)/y
  let found = -1
  let at = text.indexOf(quote, open + 1)
  while (at !== -1) {
    endsLine.lastIndex = at + 1
    if (endsLine.test(text)) found = at
    if (text[at - 1] !== "\\") break
    at = text.indexOf(quote, at + 1)
  }
  return found
}

/** Reads the value that starts at `start`, on a line that ends at `end`. */
function readValue(
  text: string,
  start: number,
  end: number
): {
  value: string
  end: number
  /** Where the value ends, quotes included. */
  stop: number
  comment?: string
  hashCuts?: boolean
  error?: string
} {
  const raw = text.slice(start, end)
  const quote = QUOTES.find((candidate) => raw.startsWith(candidate))
  const decode = (value: string) =>
    quote === '"'
      ? value.replaceAll("\\n", "\n").replaceAll("\\r", "\r")
      : value

  const closing = quote ? closingQuote(text, start) : -1
  if (closing !== -1) {
    const value = decode(text.slice(start + 1, closing))
    const lastEnd = lineEnd(text, closing)
    const rest = text.slice(closing + 1, lastEnd).trimEnd()
    // `encodeEntry` ends a value with a backslash like this; it is not a comment.
    const marked = value.endsWith("\\") && rest.startsWith(` #${quote}.`)
    const comment = marked ? rest.slice(4) : rest
    return { value, end: lastEnd, stop: closing + (marked ? 5 : 1), comment }
  }

  const hash = raw.indexOf("#")
  const cut = (hash === -1 ? raw : raw.slice(0, hash)).trimEnd()
  if (!quote) {
    const hashCuts = hash !== -1 && !/\s/.test(text[start + hash - 1])
    // Without a value, `# note` needs its space back: `A=# note` reads as text elsewhere.
    const comment =
      hash === -1 ? "" : (cut ? "" : " ") + raw.slice(cut.length).trimEnd()
    return { value: cut, end, stop: start + cut.length, comment, hashCuts }
  }

  // The quotes do not add up. Like dotenv: take the line, without the quotes when the same
  // one happens to end it.
  const wrapped = cut.length > 1 && cut.endsWith(quote)
  return {
    value: decode(wrapped ? cut.slice(1, -1) : cut),
    end,
    stop: start + cut.length,
    error: raw.indexOf(quote, 1) === -1 ? UNCLOSED_QUOTE : TEXT_AFTER_QUOTE,
  }
}

function uniqueEntries<Entry extends EnvEntry>(entries: Entry[]) {
  const byKey = new Map<string, Entry>()
  entries.forEach((entry) => byKey.set(entry.key, entry))
  return [...byKey.values()]
}

/**
 * Parses ENV text the way dotenv 16 does. The Rust parser in `crates/envsift-core` follows the
 * same rules, and both must pass the cases in `fixtures/env`. One thing differs from dotenv on
 * purpose: no line of a key without quotes is a name (see `key-block.ts`).
 */
export function parseEnv(source: string): EnvDocument {
  const { entries, issues, duplicateKeys } = parseSource(source)
  return {
    entries: entries.map(({ key, value, line }) => ({ key, value, line })),
    issues,
    duplicateKeys,
  }
}

function parseSource(source: string) {
  const text = source.replace(/\r\n?/g, "\n")
  const entries: ParsedEntry[] = []
  const issues: EnvIssue[] = []
  const counts = new Map<string, number>()
  // Lines below a BEGIN that belong to no variable: they are neither names nor comments.
  const keyText = new Set<number>()

  let start = 0
  let line = 1
  while (start <= text.length) {
    const firstEnd = lineEnd(text, start)
    const rawLine = text.slice(start, firstEnd)
    const trimmed = rawLine.trim()
    const isText = trimmed !== "" && !trimmed.startsWith("#")
    const written = isText ? ASSIGNMENT.exec(rawLine) : null
    // The last line of a key, `dGFpbA==`, reads as an assignment and is none.
    const match =
      written && !isKeyLine(written[2], rawLine.slice(written[0].length))
        ? written
        : null
    if (!match) {
      if (isText) {
        issues.push({ severity: "error", line, message: INVALID_LINE })
      }
      const end = keyBlock(text, start, firstEnd)?.end ?? firstEnd
      const lastLine = line + text.slice(start, end).split("\n").length - 1
      for (let below = line + 1; below <= lastLine; below += 1) {
        keyText.add(below)
      }
      start = end + 1
      line = lastLine + 1
      continue
    }

    const key = match[2]
    const read = readValue(text, start + match[0].length, firstEnd)
    const block = keyBlock(text, start, read.end)
    const end = block?.end ?? read.end
    const lastLine = line + text.slice(start, end).split("\n").length - 1
    const count = (counts.get(key) ?? 0) + 1
    counts.set(key, count)

    const error = read.error ?? (block ? UNQUOTED_KEY : undefined)
    if (error) {
      issues.push({ severity: "error", line, key, message: error })
    }
    const warnings: Array<[boolean, string]> = [
      [rawLine !== trimmed, WHITESPACE],
      [match[3] === ":", COLON],
      [!ENV_KEY_PATTERN.test(key), NOT_PORTABLE],
      [read.hashCuts === true, HASH_CUTS],
      [count > 1, DUPLICATE_KEY],
      [read.value === "", EMPTY_VALUE],
    ]
    for (const [applies, message] of warnings) {
      if (applies) issues.push({ severity: "warning", line, key, message })
    }

    entries.push({
      key,
      value: read.value,
      line,
      lastLine,
      exported: Boolean(match[1]),
      comment: read.comment ?? "",
      written: text.slice(start, (block ?? read).stop),
    })
    start = end + 1
    line = lastLine + 1
  }

  const keys = new Set(entries.map(({ key }) => key))
  entries.forEach((entry) => {
    const references = entry.value.matchAll(/\$\{([A-Za-z_][A-Za-z0-9_]*)\}/g)
    for (const match of references) {
      if (!keys.has(match[1])) {
        issues.push({
          severity: "warning",
          line: entry.line,
          key: entry.key,
          message: `References missing variable ${match[1]}.`,
        })
      }
    }
  })

  return {
    entries,
    issues,
    duplicateKeys: [...counts]
      .filter(([, count]) => count > 1)
      .map(([key]) => key),
    lines: text.split("\n"),
    keyText,
  }
}

export function compareEnvs(left: string, right: string) {
  const leftEntries = new Map(
    uniqueEntries(parseEnv(left).entries).map((entry) => [entry.key, entry])
  )
  const rightEntries = new Map(
    uniqueEntries(parseEnv(right).entries).map((entry) => [entry.key, entry])
  )
  const keys = [
    ...new Set([...leftEntries.keys(), ...rightEntries.keys()]),
  ].sort()
  const onlyLeft: EnvEntry[] = []
  const onlyRight: EnvEntry[] = []
  const same: Array<{ left: EnvEntry; right: EnvEntry }> = []
  const changed: Array<{ left: EnvEntry; right: EnvEntry }> = []

  keys.forEach((key) => {
    const leftEntry = leftEntries.get(key)
    const rightEntry = rightEntries.get(key)

    if (!rightEntry && leftEntry) onlyLeft.push(leftEntry)
    else if (!leftEntry && rightEntry) onlyRight.push(rightEntry)
    else if (leftEntry && rightEntry) {
      ;(leftEntry.value === rightEntry.value ? same : changed).push({
        left: leftEntry,
        right: rightEntry,
      })
    }
  })

  return { onlyLeft, onlyRight, same, changed }
}

export function compareManyEnvs(sources: string[]) {
  const files = sources.map(
    (source) =>
      new Map(
        uniqueEntries(parseEnv(source).entries).map((entry) => [
          entry.key,
          entry,
        ])
      )
  )
  const keys = [...new Set(files.flatMap((file) => [...file.keys()]))].sort()
  const rows = keys.map((key) => ({
    key,
    entries: files.map((file) => file.get(key)),
  }))
  const missing = rows.filter(({ entries }) => entries.some((entry) => !entry))
  const complete = rows.filter(({ entries }) => entries.every(Boolean))
  const different = complete.filter(
    ({ entries }) => new Set(entries.map((entry) => entry?.value)).size > 1
  )
  const same = complete.filter(
    ({ entries }) => new Set(entries.map((entry) => entry?.value)).size === 1
  )
  const missingByFile = files.map((_, fileIndex) =>
    missing.flatMap(({ entries }) => {
      if (entries[fileIndex]) return []

      const source = entries.find((entry) => entry !== undefined)
      if (!source) return []

      const values = new Set(
        entries.flatMap((entry) => (entry ? [entry.value] : []))
      )
      return [{ ...source, value: values.size === 1 ? source.value : "" }]
    })
  )

  return { rows, missing, different, same, missingByFile }
}

/**
 * `KEY=value` that `parseEnv`, and so dotenv, reads back unchanged. Quotes are only added when
 * the value needs them, or when `always` is set.
 */
function encodeEntry(
  { key, value }: Pick<EnvEntry, "key" | "value">,
  always = false
) {
  if (!value) return `${key}=${always ? '""' : ""}`
  if (!always && UNQUOTED_ENV_VALUE_PATTERN.test(value)) {
    return `${key}=${value}`
  }

  // After `\` + quote dotenv may look for a later quote that closes the value. The comment has
  // one that does not, so the value cannot run into the lines below.
  const quoted = (quote: string, inner: string) =>
    `${quote}${inner}${quote}${inner.endsWith("\\") ? ` #${quote}.` : ""}`
  const escaped = value.replaceAll("\n", "\\n").replaceAll("\r", "\\r")
  const bare = !always && !QUOTES.some((quote) => value.startsWith(quote))
  const candidates = [
    ...(bare && value.endsWith("\\") ? [value] : []),
    ...(value.includes('"') ? [] : [quoted('"', escaped)]),
    ...(value.includes("'") ? [] : [quoted("'", value)]),
    ...(bare ? [value] : []),
    ...(value.includes("`") ? [] : [quoted("`", value)]),
    // Quotes inside their own kind only work in some places, so these come last.
    quoted('"', escaped),
    quoted("'", value),
    quoted("`", value),
  ]
  const text = candidates.find((candidate) => {
    const { entries } = parseSource(`A=${candidate}`)
    return entries.length === 1 && entries[0].value === value
  })
  if (text === undefined) {
    throw new Error(
      `${key} cannot be written to an ENV file: it mixes quotes or backslashes with line breaks or # in a way the format cannot hold.`
    )
  }
  return `${key}=${text}`
}

/** The line of an entry as the formatter writes it, with `export` and `comment`. */
function writeEntry(
  entry: ParsedEntry,
  quotes: EnvQuoteMode,
  comment: string
): string {
  const assignment =
    quotes === "never"
      ? `${entry.key}=${entry.value}`
      : encodeEntry(entry, quotes === "always")
  const line = `${entry.exported ? "export " : ""}${assignment}`
  if (!comment) return line
  const [read] = parseSource(line + comment).entries
  // A comment that would change how the value reads goes on its own line.
  return read?.value === entry.value
    ? line + comment
    : `${comment.trim()}\n${line}`
}

/**
 * The comment lines right above each assignment, the comments a blank line
 * separates from one, and those at the end of the file.
 */
function commentBlocks({
  entries,
  lines,
  keyText,
}: ReturnType<typeof parseSource>) {
  const starts = new Map(entries.map((entry) => [entry.line, entry]))
  const attached = new Map<string, string[]>()
  const loose: string[] = []
  let pending: string[] = []
  let index = 0
  while (index < lines.length) {
    const entry = starts.get(index + 1)
    if (entry) {
      attached.set(entry.key, [...(attached.get(entry.key) ?? []), ...pending])
      pending = []
      index = entry.lastLine
      continue
    }
    const line = lines[index].trimEnd()
    if (line.trimStart().startsWith("#") || keyText.has(index + 1)) {
      pending.push(line)
    } else {
      loose.push(...pending)
      pending = []
    }
    index += 1
  }
  return { attached, loose, trailing: pending }
}

export function formatEnvFile(
  source: string,
  quotes: EnvQuoteMode = "smart",
  sort = true,
  keepComments = true
) {
  const document = parseSource(source)
  const error = document.issues.find(({ severity }) => severity === "error")
  if (error) {
    return {
      output: "",
      error: `Line ${error.line}: ${error.message}`,
      duplicates: document.duplicateKeys.length,
      comments: 0,
    }
  }

  const entries = uniqueEntries(document.entries)
  if (sort) entries.sort((a, b) => a.key.localeCompare(b.key))
  // Lines of a value over several lines can look like comments or blank lines.
  const inValue = new Set(
    document.entries.flatMap(({ line, lastLine }) =>
      Array.from({ length: lastLine - line }, (_, index) => line + index + 1)
    )
  )
  const lines = document.lines.flatMap((text, index) =>
    inValue.has(index + 1) ? [] : [{ text, number: index + 1 }]
  )
  const comments =
    lines.filter(({ text }) => text.trim().startsWith("#")).length +
    entries.filter(({ comment }) => comment.trim().startsWith("#")).length

  const unsafe =
    quotes === "never"
      ? entries.find(
          ({ value }) => value && !UNQUOTED_ENV_VALUE_PATTERN.test(value)
        )
      : undefined
  if (unsafe) {
    return {
      output: "",
      error: `${unsafe.key} needs quotes because its value contains spaces or special characters.`,
      duplicates: document.duplicateKeys.length,
      comments: 0,
    }
  }

  const write = (entry: ParsedEntry) =>
    writeEntry(entry, quotes, keepComments ? entry.comment : "")
  let output: string
  if (!keepComments) {
    output = entries.map(write).join("\n")
  } else if (sort) {
    const { attached, loose, trailing } = commentBlocks(document)
    const blocks = entries.flatMap((entry, index) => {
      const above = attached.get(entry.key) ?? []
      const gap = above.length && index ? [""] : []
      return [...gap, ...above, write(entry)]
    })
    output = [loose, blocks, trailing]
      .filter((part) => part.length)
      .map((part) => part.join("\n"))
      .join("\n\n")
  } else {
    const entriesByLine = new Map(entries.map((entry) => [entry.line, entry]))
    output = lines
      .flatMap(({ text, number }) => {
        const comment = text.trimStart().startsWith("#")
        if (!text.trim() || comment || document.keyText.has(number)) {
          return [text.trimEnd()]
        }
        const entry = entriesByLine.get(number)
        return entry ? [write(entry)] : []
      })
      // Dropped duplicates must not leave two blank lines. Values are left alone.
      .filter((line, index, all) => line || all[index - 1] !== "")
      .join("\n")
      .trim()
  }

  return {
    output,
    error: "",
    duplicates: document.duplicateKeys.length,
    comments,
  }
}

/**
 * The assignments of `names` as they are written, without the comments around them, as
 * `envsift send --only` sends them. When a name is set twice, the last one counts.
 */
export function pickAssignments(source: string, names: ReadonlySet<string>) {
  const { entries } = parseSource(source)
  const last = new Set(uniqueEntries(entries))
  return entries
    .filter((entry) => names.has(entry.key) && last.has(entry))
    .map((entry) => `${entry.written}\n`)
    .join("")
}

export function formatEnv(entries: Array<Pick<EnvEntry, "key" | "value">>) {
  return [...entries]
    .sort((a, b) => a.key.localeCompare(b.key))
    .map((entry) => encodeEntry(entry))
    .join("\n")
}

/** `# KEY=value`: a commented-out value is as secret as any other. */
const COMMENTED_ASSIGNMENT =
  /^(\s*#[#\s-]*(?:export\s+)?[A-Za-z_][\w.-]*\s*=)\s*\S.*$/
/** `# API_KEY: value`. One word only, so that `# API_KEY: where to get it` stays. */
const COMMENTED_COLON =
  /^(\s*#[#\s-]*(?:[A-Z][A-Z0-9]*_[A-Z0-9_]*|PASSWORD|SECRET|TOKEN):)\s+\S+\s*$/
/** The password in a URL such as `postgres://user:password@host`. */
const URL_PASSWORD = /(\b[a-z][a-z0-9+.-]*:\/\/[^\s:/@]*:)[^\s/]+@/gi
/** A comment line without the secrets people leave in comments. */
function scrubComment(line: string) {
  let text = line
    .replace(COMMENTED_ASSIGNMENT, "$1")
    .replace(COMMENTED_COLON, "$1")
    .replace(URL_PASSWORD, "$1@")
  for (const { regex } of DEFAULT_SECRET_RULES.rules) {
    text = text.replace(
      new RegExp(regex.source, `${regex.flags}g`),
      "(removed)"
    )
  }
  return text
}

export function generateExample(source: string, sort = false) {
  const { entries, lines, keyText } = parseSource(source)
  const assignment = (entry: ParsedEntry) =>
    `${entry.exported ? "export " : ""}${entry.key}=`
  if (sort) {
    return uniqueEntries(entries)
      .sort((a, b) => a.key.localeCompare(b.key))
      .map(assignment)
      .join("\n")
  }

  const entriesByLine = new Map(entries.map((entry) => [entry.line, entry]))
  const seen = new Set<string>()
  const output: string[] = []
  let index = 0
  while (index < lines.length) {
    const line = lines[index]
    const entry = entriesByLine.get(index + 1)
    if (entry) {
      output.push(
        seen.has(entry.key)
          ? `# Duplicate ${entry.key} omitted`
          : assignment(entry)
      )
      seen.add(entry.key)
      index = entry.lastLine
      continue
    }
    index += 1
    if (keyText.has(index)) continue
    const comment = line.trim().startsWith("#")
    const isPrivate = line.includes("PRIVATE KEY")
    if (comment && BEGIN.test(line) && (isPrivate || keyText.has(index + 1))) {
      output.push(`# (${isPrivate ? "private key" : "certificate"} removed)`)
    } else if (comment) {
      output.push(scrubComment(line))
    } else {
      output.push(line.trim() ? `# Invalid line ${index} omitted` : line)
    }
  }
  return output.join("\n")
}

/**
 * File A's lines, with the chosen values and without repeated assignments, then what
 * only File B has, with its comments. Lines whose value stays are not touched.
 */
function mergeIntoLeft(
  left: ReturnType<typeof parseSource>,
  right: ReturnType<typeof parseSource>,
  merged: Map<string, EnvEntry>
) {
  const starts = new Map(left.entries.map((entry) => [entry.line, entry]))
  const last = new Map(
    uniqueEntries(left.entries).map((entry) => [entry.key, entry])
  )
  const output: string[] = []
  let index = 0
  while (index < left.lines.length) {
    const entry = starts.get(index + 1)
    if (!entry) {
      output.push(left.lines[index])
      index += 1
      continue
    }
    if (last.get(entry.key) === entry) {
      const value = merged.get(entry.key)!.value
      output.push(
        ...(value === entry.value
          ? left.lines.slice(index, entry.lastLine)
          : // `abc#old` is all value to a shell: a glued comment goes with the old one.
            [
              writeEntry(
                { ...entry, value },
                "smart",
                /^\s/.test(entry.comment) ? entry.comment : ""
              ),
            ])
      )
    }
    index = entry.lastLine
  }

  const { attached } = commentBlocks(right)
  const added = uniqueEntries(right.entries)
    .filter((entry) => !last.has(entry.key))
    .flatMap((entry) => [
      ...(attached.get(entry.key) ?? []),
      ...right.lines.slice(entry.line - 1, entry.lastLine),
    ])
  const kept = output.join("\n").trimEnd()
  return [kept, ...(added.length ? [added.join("\n")] : [])]
    .filter(Boolean)
    .join("\n\n")
}

export function mergeEnvs(
  left: string,
  right: string,
  winner: MergeWinner = "right",
  resolutions: Partial<Record<string, MergeResolution>> = {},
  layout: MergeLayout = "sorted"
) {
  const leftDocument = parseSource(left)
  const rightDocument = parseSource(right)
  const leftError = leftDocument.issues.find(
    ({ severity }) => severity === "error"
  )
  const rightError = rightDocument.issues.find(
    ({ severity }) => severity === "error"
  )
  const error = leftError
    ? `File A line ${leftError.line}: ${leftError.message}`
    : rightError
      ? `File B line ${rightError.line}: ${rightError.message}`
      : ""

  if (error)
    return {
      output: "",
      conflicts: 0,
      conflictEntries: [],
      unresolved: 0,
      total: 0,
      error,
    }

  const leftEntries = uniqueEntries(leftDocument.entries)
  const rightEntries = uniqueEntries(rightDocument.entries)
  const leftMap = new Map(leftEntries.map((entry) => [entry.key, entry]))
  const rightMap = new Map(rightEntries.map((entry) => [entry.key, entry]))
  const conflictEntries = [...leftMap].flatMap(([key, entry]) => {
    const rightEntry = rightMap.get(key)
    return rightEntry && rightEntry.value !== entry.value
      ? [{ key, left: entry, right: rightEntry }]
      : []
  })
  const keys = [...new Set([...leftMap.keys(), ...rightMap.keys()])].sort()
  const merged = new Map<string, EnvEntry>()
  let unresolved = 0

  keys.forEach((key) => {
    const leftEntry = leftMap.get(key)
    const rightEntry = rightMap.get(key)
    if (!leftEntry || !rightEntry || leftEntry.value === rightEntry.value) {
      merged.set(key, rightEntry ?? leftEntry!)
      return
    }

    const choice = winner === "manual" ? resolutions[key] : winner
    if (!choice) {
      unresolved += 1
      return
    }
    merged.set(key, choice === "left" ? leftEntry : rightEntry)
  })

  let output = ""
  if (!unresolved) {
    output =
      layout === "left"
        ? mergeIntoLeft(leftDocument, rightDocument, merged)
        : formatEnv([...merged.values()])
  }

  return {
    output,
    conflicts: conflictEntries.length,
    conflictEntries,
    unresolved,
    total: keys.length,
    error: "",
  }
}

function assertSafeJsonIntegers(source: string) {
  let inString = false
  let escaped = false

  for (let index = 0; index < source.length; index += 1) {
    const character = source[index]

    if (inString) {
      if (escaped) escaped = false
      else if (character === "\\") escaped = true
      else if (character === '"') inString = false
      continue
    }

    if (character === '"') {
      inString = true
      continue
    }
    if (character !== "-" && !/\d/.test(character)) continue

    const token = source
      .slice(index)
      .match(/^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?/)?.[0]
    if (!token) continue

    const value = Number(token)
    if (
      !Number.isFinite(value) ||
      (Number.isInteger(value) && !Number.isSafeInteger(value))
    ) {
      throw new Error(
        `JSON number ${token} is outside the safe integer range; wrap it in quotes to preserve it.`
      )
    }
    index += token.length - 1
  }
}

function entriesFromJson(source: string): EnvEntry[] {
  const parsed: unknown = JSON.parse(source)
  assertSafeJsonIntegers(source)
  if (!parsed || Array.isArray(parsed) || typeof parsed !== "object") {
    throw new Error("JSON input must be a flat object.")
  }

  return Object.entries(parsed).map(([key, value]) => {
    if (!ENV_KEY_PATTERN.test(key))
      throw new Error(`${key} is not a portable ENV key.`)
    if (value !== null && typeof value === "object") {
      throw new Error(`${key} has a nested value; only flat JSON is supported.`)
    }

    return { key, value: value === null ? "" : String(value), line: 1 }
  })
}

export function convertEnvironment(
  source: string,
  input: "env" | "json",
  output: EnvFormat,
  dockerMode: DockerValueMode = "values"
) {
  if (!source.trim()) return ""

  const entries =
    input === "json"
      ? entriesFromJson(source)
      : (() => {
          const document = parseEnv(source)
          const error = document.issues.find(
            ({ severity }) => severity === "error"
          )
          if (error) throw new Error(`Line ${error.line}: ${error.message}`)
          return uniqueEntries(document.entries)
        })()
  const sorted = [...entries].sort((a, b) => a.key.localeCompare(b.key))

  if (output === "env") return formatEnv(sorted)
  if (output === "json") {
    return JSON.stringify(
      Object.fromEntries(sorted.map(({ key, value }) => [key, value])),
      null,
      2
    )
  }
  if (output === "shell") {
    const invalid = sorted.find(({ key }) => !ENV_KEY_PATTERN.test(key))
    if (invalid) throw new Error(`Shells cannot export ${invalid.key}.`)
    return sorted
      .map(
        ({ key, value }) => `export ${key}='${value.replaceAll("'", `'"'"'`)}'`
      )
      .join("\n")
  }

  return [
    "environment:",
    ...sorted.map(({ key, value }) =>
      dockerMode === "references"
        ? `  ${key}: \${${key}}`
        : `  ${key}: ${JSON.stringify(value.replaceAll("$", () => "$$"))}`
    ),
  ].join("\n")
}
