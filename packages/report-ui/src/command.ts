/**
 * Which commands from a report get a copy button. A report can come from anyone
 * and a copied line is run as it is, so only known commands do, written so that
 * no shell reads anything more into them.
 */

// What can hide or reorder a line, and the quotes PowerShell also ends strings at.
const HIDDEN = /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\u2018-\u201b]/u

/**
 * `'a word'`, with a quote inside written `'\''`. No backslash (fish reads it
 * inside quotes) and none of `& | < >` (cmd.exe knows no single quotes).
 */
const QUOTED = /'[^'\\&|<>]*(?:'\\''[^'\\&|<>]*)*'/.source

/** What may stand outside quotes. */
const PLAIN = /[^;|&$`()<>'"\\!]/.source

const WORDS = `(?:${QUOTED}|${PLAIN})*`

const SHAPES = [
  // Not every subcommand: `exec` runs any program, `send` hands out values.
  `envsift (?:fix|setup|check|scan|why)(?: ${WORDS})?`,
  `git rm --cached(?: ${WORDS})?`,
  `openssl rand -(?:base64|hex) \\d+`,
  `echo ${QUOTED} >> \\.gitignore`,
].map((shape) => new RegExp(`^${shape}$`))

/** After a `'\''`, PowerShell reads the rest of the quotes the other way round. */
const POWERSHELL_CODE = /[;$(){}`#]/

export function canCopy(command: string) {
  if (HIDDEN.test(command)) return false
  if (command.includes("\\") && POWERSHELL_CODE.test(command)) return false
  return SHAPES.some((shape) => shape.test(command))
}
