import { describe, expect, it } from "vite-plus/test"

import {
  compareManyEnvs,
  compareEnvs,
  convertEnvironment,
  formatEnv,
  formatEnvFile,
  generateExample,
  mergeEnvs,
  parseEnv,
} from "./env"

/**
 * What dotenv 16 reads. Its `LINE` pattern and steps, with one change: spaces do not run over
 * the end of a line, so `A` or `A=` never takes its value from the next line.
 */
const DOTENV_LINE =
  /^[^\S\n]*(?:export\s+)?([\w.-]+)(?:[^\S\n]*=|:[^\S\n]+?)([^\S\n]*'(?:\\'|[^'])*'|[^\S\n]*"(?:\\"|[^"])*"|[^\S\n]*`(?:\\`|[^`])*`|[^#\n]+)?[^\S\n]*(?:#.*)?$/gm

function dotenvReference(source: string) {
  const values: Record<string, string> = {}
  const text = source.replace(/\r\n?/g, "\n")
  for (const match of text.matchAll(DOTENV_LINE)) {
    let value = (match[2] ?? "").trim()
    const isDouble = value.startsWith('"')
    value = value.replace(/^(['"`])([\s\S]*)\1$/gm, "$2")
    if (isDouble) {
      value = value.replace(/\\n/g, "\n").replace(/\\r/g, "\r")
    }
    values[match[1]] = value
  }
  return values
}

describe("ENV helpers", () => {
  it("parses, compares, redacts, merges, and converts without exposing input", () => {
    const left = "# app\nPORT=3000\nTOKEN='secret value'\nPORT=4000"
    const right = "PORT=4000\nHOST=localhost"

    expect(parseEnv(left).duplicateKeys).toEqual(["PORT"])
    expect(compareEnvs(left, right)).toMatchObject({
      onlyLeft: [{ key: "TOKEN" }],
      onlyRight: [{ key: "HOST" }],
      same: [{ left: { key: "PORT" } }],
      changed: [],
    })
    expect(generateExample(left)).not.toContain("secret value")
    expect(mergeEnvs(left, right).output).toBe(
      'HOST=localhost\nPORT=4000\nTOKEN="secret value"'
    )
    expect(mergeEnvs("VALID=yes\nnot valid", right).error).toContain(
      "File A line 2"
    )
    expect(convertEnvironment('{"PORT":3000}', "json", "shell")).toBe(
      "export PORT='3000'"
    )
    expect(
      convertEnvironment("NEXT_PUBLIC_GOOGLE_FONT_API_KEY=value", "env", "json")
    ).toContain("NEXT_PUBLIC_GOOGLE_FONT_API_KEY")
    expect(
      compareManyEnvs(["PORT=3000\nHOST=local", "PORT=4000", "PORT=3000"])
    ).toMatchObject({
      missing: [{ key: "HOST" }],
      different: [{ key: "PORT" }],
      same: [],
    })
    expect(formatEnvFile("B='two words'\nA=one", "always").output).toBe(
      'A="one"\nB="two words"'
    )
    expect(
      formatEnvFile("# Service\nB=two\nA=one", "smart", true, true).output
    ).toBe("# Service\n\nA=one\nB=two")
    expect(formatEnvFile("# Service\nB=two", "smart", true, false).output).toBe(
      "B=two"
    )
    expect(
      mergeEnvs("A=one\nLEFT=yes", "A=two\nRIGHT=yes", "manual")
    ).toMatchObject({ output: "", unresolved: 1 })
    expect(
      mergeEnvs("A=one\nLEFT=yes", "A=two\nRIGHT=yes", "manual", {
        A: "left",
      }).output
    ).toBe("A=one\nLEFT=yes\nRIGHT=yes")
    expect(
      convertEnvironment("DISCORD_API_ID=123", "env", "docker", "references")
    ).toBe("environment:\n  DISCORD_API_ID: ${DISCORD_API_ID}")
    expect(
      convertEnvironment("SECRET=${HOST_SECRET}", "env", "docker", "values")
    ).toBe('environment:\n  SECRET: "$${HOST_SECRET}"')
  })

  it("rejects JSON integers that cannot be represented exactly", () => {
    expect(() =>
      convertEnvironment('{"ID":9007199254740993}', "json", "env")
    ).toThrow("JSON number 9007199254740993 is outside the safe integer range")
  })

  it("handles quoted multiline values across every output path", () => {
    const value =
      "-----BEGIN PRIVATE KEY-----\nprivate-key-data\n-----END PRIVATE KEY-----"
    const source = `PRIVATE_KEY="${value}"\nPORT=3000`
    const encoded = `PRIVATE_KEY=${JSON.stringify(value)}`

    const document = parseEnv(source)
    expect(document.issues).toEqual([])
    expect(document.entries[0]).toEqual({ key: "PRIVATE_KEY", value, line: 1 })
    expect(formatEnvFile(source, "smart", false, false).output).toBe(
      `${encoded}\nPORT=3000`
    )
    expect(
      JSON.parse(convertEnvironment(source, "env", "json")).PRIVATE_KEY
    ).toBe(value)
    expect(mergeEnvs(source, "HOST=localhost")).toMatchObject({
      error: "",
      output: `HOST=localhost\nPORT=3000\n${encoded}`,
    })
  })

  it("keeps reading after an escaped quote at the end of a line", () => {
    const document = parseEnv('MESSAGE="first line\\"\nsecond line"\nPORT=3000')

    expect(document.issues).toEqual([])
    // Like dotenv, the backslash stays in the value.
    expect(document.entries).toEqual([
      { key: "MESSAGE", value: 'first line\\"\nsecond line', line: 1 },
      { key: "PORT", value: "3000", line: 3 },
    ])
  })

  it("ends a quoted value at its comment", () => {
    const source =
      'FLAG="false" # set to "true" to enable\nKEY=\'a\' # it\'s here\nLAST=1'
    expect(parseEnv(source).entries).toEqual([
      { key: "FLAG", value: "false", line: 1 },
      { key: "KEY", value: "a", line: 2 },
      { key: "LAST", value: "1", line: 3 },
    ])
    expect(formatEnvFile(source, "smart", false).output).toBe(
      "FLAG=false\nKEY=a\nLAST=1"
    )
  })

  it("never puts part of a value into an example", () => {
    const source =
      "# Keys\nPEM='first\n#second\n\nTHIRD=x'\nAPI=1\nAPI=2\nnot valid"
    expect(generateExample(source)).toBe(
      "# Keys\nPEM=\nAPI=\n# Duplicate API omitted\n# Invalid line 8 omitted"
    )
    const formatted = formatEnvFile("A='x\n#y'\n# note\nB=1", "smart", false)
    expect(formatted).toMatchObject({
      comments: 1,
      output: 'A="x\\n#y"\n# note\nB=1',
    })
  })

  it("writes values that dotenv reads back unchanged", () => {
    const values = [
      "it's",
      'say "hi"',
      'it\'s "both"',
      'it\'s "both" # x',
      "C:\\new\\dir",
      "C:\\my dir\\",
      "x #\\",
      "a#b",
      " padded ",
      "tab\tbed\r\nline",
      "`tick`",
    ]
    for (const value of values) {
      const source = `${formatEnv([{ key: "A", value }])}\nB="it's" # "x"`
      expect(parseEnv(source).entries).toMatchObject([
        { key: "A", value },
        { key: "B", value: "it's" },
      ])
      const always = formatEnvFile(source, "always").output
      expect(parseEnv(always).entries[0]).toMatchObject({ value })
      expect(dotenvReference(source)).toEqual({ A: value, B: "it's" })
    }
    expect(() => formatEnv([{ key: "KEY", value: "'\"`\n#" }])).toThrow("KEY")
  })

  it("refuses names a shell cannot export", () => {
    expect(() => convertEnvironment("my-key=1", "env", "shell")).toThrow(
      "my-key"
    )
    expect(convertEnvironment("my-key=1", "env", "json")).toContain("my-key")
  })

  it("reads random files like dotenv 16", () => {
    const pieces =
      "A B C = = = \\n \\r \" ' ` \\ # x y1 export : - . 1 $ é".split(" ")
    pieces.push(
      " ",
      " ",
      "\n",
      "\n",
      "\n",
      "\r\n",
      "\t",
      " # ",
      '\\"',
      '="',
      "\ufeff"
    )
    let seed = 7
    const random = (limit: number) => {
      seed = (seed * 1103515245 + 12345) % 2147483648
      return Math.floor((seed / 2147483648) * limit)
    }
    for (let round = 0; round < 20_000; round += 1) {
      const text = Array.from(
        { length: 1 + random(18) },
        () => pieces[random(pieces.length)]
      ).join("")
      const source = round % 3 ? `A=${text}` : text
      const ours = Object.fromEntries(
        parseEnv(source).entries.map(({ key, value }) => [key, value])
      )
      expect({ source, ours }).toEqual({
        source,
        ours: dotenvReference(source),
      })
    }
  })
})
