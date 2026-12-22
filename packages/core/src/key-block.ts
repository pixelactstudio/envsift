/**
 * Keys and certificates over several lines that nothing quotes. Tools read only the first
 * line, and take a last line such as `dGFpbA==` for a variable; no line of a key is a name.
 * The same rules as `crates/envsift-core/src/parser/key_block.rs`: both must pass the cases
 * in `fixtures/env/key-blocks`.
 */

/** Only what stands above keys and certificates, not `-----BEGIN DATABASE KEYS-----`. */
const marker = (word: string) =>
  `(?:-----${word} |---- ${word} SSH2 )(?:KEY|(?:[A-Z0-9]+ )*(?:PRIVATE KEY|PUBLIC KEY|CERTIFICATE|(?:DH|DSA|EC) PARAMETERS|CRL|PKCS7|CMS|PGP MESSAGE|SIGNATURE|ENCRYPTED FILE)(?: BLOCK| REQUEST)?) ?-`

export const BEGIN = new RegExp(marker("BEGIN"))
const END = new RegExp(marker("END"))
/** A BEGIN that nothing closes. */
const OPEN = new RegExp(`${marker("BEGIN")}(?![\\s\\S]*${marker("END")})`)

/**
 * Whether a value begins a key or certificate that does not end in it. Without
 * quotes, programs read only that first line. `envsift send` decides it so too.
 */
export function isCutKey(value: string) {
  return (
    value.trimStart().startsWith("----") &&
    value.includes("BEGIN ") &&
    !value.includes("END ")
  )
}

/** Lines above the text of a key that say something about it. */
const HEADER =
  /^(?:Charset|Comment|DEK-Info|Hash|MessageID|Proc-Type|Subject|Version):/

/** No name without `_`, `-` or `.` is this long, and lines of a key are longer. */
const LONGEST_WORD = 40
/** Generated text of this length is no name, whatever stands behind it. */
const MIN_GENERATED = 32
/** And neither is any text that is longer than this. */
const LONGEST_NAME = 100

const UUID = /^[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}$/i

/** Whether a machine made it up: letters and digits keep changing places, or case does. */
function isGenerated(token: string) {
  if (token.length < 16 || UUID.test(token)) return false
  const switches = token.match(/\d(?=[a-z])|[a-z](?=\d)/gi)?.length ?? 0
  const humps = token.match(/[a-z](?=[A-Z])/g)?.length ?? 0
  return switches >= 3 || (token.length >= 24 && humps * 5 >= token.length)
}

/** Whether `name=value` is a line of a key and not a variable: nobody types such a name. */
export function isKeyLine(name: string, value: string) {
  const mixed = /[a-z]/.test(name) && /[A-Z]/.test(name) && /\d/.test(name)
  if (name.length > LONGEST_NAME) return true
  if (name.length >= MIN_GENERATED && mixed && isGenerated(name)) return true
  // Shorter ones only count when the value is nothing but padding.
  const rest = value.trimEnd()
  if ((rest !== "" && rest !== "=") || /[_.-]/.test(name)) return false
  if (name.length >= LONGEST_WORD) return true
  const padded = rest === "=" && (name.length + 2) % 4 === 0
  return /[a-z]/.test(name) && (padded || isGenerated(name))
}

/** A line of a key without what people put around it: spaces, `#`, quotes, a written `\n`. */
function bare(line: string) {
  return line.replace(/^[\s#"'`\\,]+|[\s#"'`\\,]+$/g, "").replace(/\\n$/, "")
}

function isBase64(text: string) {
  return /^[A-Za-z\d+/]*={0,2}$/.test(text)
}

/** Whether base64 text reads like `NAME=`. Nobody writes `NAME==`. */
function isEmptyAssignment(text: string) {
  return (
    text.endsWith("=") && !text.endsWith("==") && text.length < LONGEST_WORD
  )
}

/** Whether this is the END line, also with key text in front. `FOOTER="-----END …"` is not. */
function closes(line: string) {
  const end = END.exec(line)
  if (!end) return false
  const before = bare(line.slice(0, end.index))
  return before === "" || (isBase64(before) && !isEmptyAssignment(before))
}

/** Lines up to the END line. Undefined without one, or when something else begins first. */
function lengthToEnd(lines: string[], from: number) {
  for (let index = from; index < lines.length; index += 1) {
    const ends = closes(lines[index])
    // With a lost line break, one block ends and the next one begins on the same line.
    if (ends !== BEGIN.test(lines[index])) {
      return ends ? index - from + 1 : undefined
    }
  }
  return undefined
}

/** Lines that can still be the key without an END line: all have one length but the last. */
function lengthWithoutEnd(lines: string[], from: number) {
  let count = 0
  let width = 0
  for (let index = from; index < lines.length; index += 1) {
    const text = bare(lines[index])
    if (!text) continue
    if (!HEADER.test(text)) {
      // `PORT=` right below the marker is a variable. Below key text it can be its end.
      if (!isBase64(text) || (!width && isEmptyAssignment(text))) break
      if (text.endsWith("=") || text.length < width) return index - from + 1
      width = text.length
    }
    count = index - from + 1
  }
  return count
}

function linesBelow(lines: string[]) {
  let count = 0
  for (;;) {
    const length = lengthToEnd(lines, count)
    if (length === undefined) return count + lengthWithoutEnd(lines, count)
    count += length
    // The next certificate of a chain, or the key below its parameters.
    const next = lines[count]
    if (!next?.trimStart().startsWith("-") || !BEGIN.test(next)) return count
    count += 1
  }
}

/**
 * The block that begins in `text[start, end)`, which are whole lines, and does not end
 * there: `end` is where its last line ends, `stop` where only a comment can follow.
 */
export function keyBlock(text: string, start: number, end: number) {
  if (end >= text.length || !OPEN.test(text.slice(start, end))) return undefined
  const below = text.slice(end + 1).split("\n")
  const count = linesBelow(below)
  if (!count) return undefined
  const stopped = below
    .slice(0, count)
    .reduce((at, line) => at + line.length + 1, end)
  const lastStart = text.lastIndexOf("\n", stopped - 1) + 1
  const last = text.slice(lastStart, stopped)
  const marker = END.exec(last)
  const hash = last.indexOf(
    "#",
    marker ? marker.index + marker[0].length : last.length
  )
  const value = hash === -1 ? last : last.slice(0, hash)
  return { end: stopped, stop: lastStart + value.trimEnd().length }
}
