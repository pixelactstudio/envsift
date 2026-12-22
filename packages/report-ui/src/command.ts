/**
 * Which commands from a report get a copy button. A report can come from anyone
 * and a copied line is run as it is, so only known commands do, written so that
 * no shell reads anything more into them.
 */

// What can hide or reorder a line, and curly quotes PowerShell reads as quotes.
const HIDDEN =
  /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\u2018-\u201e\u2065\u{e0000}-\u{e007f}]/u

/**
 * `'a word'`, with a quote inside written `'\''`. No backslash (fish reads it
 * inside quotes), and no `& | < >` or `"` (cmd.exe knows no single quotes).
 */
const SINGLE = /'[^'"\\&|<>]*(?:'\\''[^'"\\&|<>]*)*'/.source

/**
 * `"a word"`, as the CLI quotes names on Windows: nothing a shell still reads
 * there, and no backslash at the end. `!` calls up history in bash.
 */
const DOUBLE = /"[^"$`%!]*(?<!\\)"/.source

/**
 * What may stand outside quotes. `^` is how cmd.exe escapes, and PowerShell
 * runs what stands in `@{…}`.
 */
const PLAIN = /[^;|&$`(){}<>'"\\!^]/.source

const WORDS = `(?:${SINGLE}|${DOUBLE}|${PLAIN})*`

const SHAPES = [
  // Not every subcommand: `exec` runs any program, `send` hands out values.
  `envsift (?:fix|setup|check|scan|why|panic)(?: ${WORDS})?`,
  `git rm --cached(?: ${WORDS})?`,
  `openssl rand -(?:base64|hex) \\d+`,
  `echo (?:${SINGLE}|${DOUBLE}) >> \\.gitignore`,
].map((shape) => new RegExp(`^${shape}$`))

/** After a `'\''`, PowerShell reads the rest of the quotes the other way round. */
const POWERSHELL_CODE = /[;$(){}`#]/

export function canCopy(command: string) {
  if (HIDDEN.test(command)) return false
  if (command.includes("'\\''") && POWERSHELL_CODE.test(command)) return false
  return SHAPES.some((shape) => shape.test(command))
}
