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
  pickAssignments,
} from "./env"
import { isCutKey } from "./key-block"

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
    // The comment right above B moves with it.
    expect(
      formatEnvFile("# Service\nB=two\nA=one", "smart", true, true).output
    ).toBe("A=one\n\n# Service\nB=two")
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
      'FLAG=false # set to "true" to enable\nKEY=a # it\'s here\nLAST=1'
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

  it("keeps inline comments and export when formatting", () => {
    const source = "export B='two words' # second\nA=abc#def\nC= # none"
    expect(formatEnvFile(source, "smart", false).output).toBe(
      'export B="two words" # second\nA=abc#def\nC= # none'
    )
    expect(formatEnvFile(source, "smart", false, false).output).toBe(
      'export B="two words"\nA=abc\nC='
    )
  })

  it("keeps comment blocks with their variables when sorting", () => {
    const source = "# header\n\n# about B\nB=1\n\n# about A\nA=2\n# end"
    expect(formatEnvFile(source).output).toBe(
      "# header\n\n# about A\nA=2\n\n# about B\nB=1\n\n# end"
    )
  })

  it("removes secrets that comments carry from examples", () => {
    const live = ["sk", "live", "a".repeat(24)].join("_")
    const begin = ["-----BEGIN", "PRIVATE KEY-----"].join(" ")
    const end = ["-----END", "PRIVATE KEY-----"].join(" ")
    const source = [
      "# OLD_DATABASE_URL=postgres://app:hunter22@db/app",
      `#export OLD_KEY="${live}"`,
      `# rotated ${live} in June`,
      "# docs: https://user:pa55word@example.com/setup",
      `# ${begin}`,
      "# MIIEvQIBADANBgkqhkiG9w0BAQEFAASC",
      `# ${end}`,
      "# postgres://app:p@ssw0rd@db/app",
      "# SERVICE_TOKEN: abc123def",
      "# API_KEY: where to get it",
      `# ${begin}`,
      "",
      "MIIEvQIBADANBgkqhkiG9w0BAQEFAASC",
      `# ${end}`,
      "# Set PORT below",
      "export PORT=3000 # default",
    ].join("\n")
    const example = generateExample(source)

    const passwords = ["hunter22", "pa55word", "ssw0rd", "abc123def"]
    for (const secret of [live, ...passwords, "MIIEvQ"]) {
      expect(example).not.toContain(secret)
    }
    expect(example.split("\n")).toEqual([
      "# OLD_DATABASE_URL=",
      "#export OLD_KEY=",
      "# rotated (removed) in June",
      "# docs: https://user:@example.com/setup",
      "# (private key removed)",
      "# postgres://app:@db/app",
      "# SERVICE_TOKEN:",
      "# API_KEY: where to get it",
      "# (private key removed)",
      "# Set PORT below",
      "export PORT=",
    ])
  })

  it("keeps every line of a private key out of examples", () => {
    const begin = ["-----BEGIN", "PRIVATE KEY-----"].join(" ")
    const end = ["-----END", "PRIVATE KEY-----"].join(" ")
    const body = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASC"
    // The end of base64 text, which also reads as `dGFpbA` set to `=`.
    const tail = "dGFpbA=="
    const removed = "# (private key removed)"
    const cases = [
      // Blank and uncommented lines inside a commented block.
      [[`# ${begin}`, "", body, "", tail, `# ${end}`], [removed]],
      [[`  # ${begin}`, `    ${body}`, `\t${tail}`, `  # ${end}`], [removed]],
      [[`TLS_KEY=${begin}`, body, tail, end], ["TLS_KEY="]],
      [[`TLS_KEY="${begin}`, body, tail, `${end}"`], ["TLS_KEY="]],
      [[begin, body, tail, end], ["# Invalid line 1 omitted"]],
      // Without an END line.
      [[`# ${begin}`, `# ${body}`, "", tail], [removed]],
      [[`TLS_KEY=${begin}`, body, tail], ["TLS_KEY="]],
    ]
    for (const [block, expected] of cases) {
      for (const newline of ["\n", "\r\n"]) {
        const source = [...block, "PORT=3000"].join(newline)
        expect(generateExample(source).split("\n")).toEqual([
          ...expected,
          "PORT=",
        ])
        expect(generateExample(source, true)).not.toMatch(/MIIEvQ|dGFpbA/)
      }
    }
  })

  it("picks assignments as they are written, without comments", () => {
    const source = [
      "# why",
      "export A='two words' # note",
      "B=1",
      "A=last#x",
      'C="x',
      'y" # c',
    ].join("\n")
    expect(pickAssignments(source, new Set(["A", "C"]))).toBe(
      'A=last\nC="x\ny"\n'
    )
    expect(pickAssignments(source, new Set(["B"]))).toBe("B=1\n")
  })

  it("leaves the lines of a commented key where they are", () => {
    const begin = ["-----BEGIN", "PRIVATE KEY-----"].join(" ")
    const end = ["-----END", "PRIVATE KEY-----"].join(" ")
    const key = [`# OLD=${begin}`, "dGFpbA==", `# ${end}`].join("\n")
    const source = `${key}\nB=1\nA=2`
    expect(formatEnvFile(source, "smart", false).output).toBe(source)
    expect(formatEnvFile(source).output).toBe(`A=2\n\n${key}\nB=1`)
  })

  it("finds a key that programs would only get the first line of", () => {
    const begin = ["-----BEGIN", "PRIVATE KEY-----"].join(" ")
    const end = ["-----END", "PRIVATE KEY-----"].join(" ")
    const cut = (source: string) =>
      parseEnv(source).entries.map(({ value }) => isCutKey(value))
    expect(cut(`A=${begin}\ndGFpbA==\n${end}\nB=1`)).toEqual([true, false])
    expect(cut(`A=${begin}`)).toEqual([true])
    expect(cut(`A="${begin}\ndGFpbA==\n${end}"`)).toEqual([false])
    expect(cut(`A=${begin}\\ndGFpbA==\\n${end}`)).toEqual([false])
  })

  it("merges into File A's layout", () => {
    const left = [
      "# Server",
      "export PORT=3000 # local",
      "",
      "# Unused",
      'NAME="app"',
      "DUP=1",
      "DUP=2",
      "",
    ].join("\n")
    const right = "PORT=8080\nDUP=2\n\n# Where the API is\nAPI_URL=http://x\n"

    expect(mergeEnvs(left, right, "right", {}, "left").output).toBe(
      [
        "# Server",
        "export PORT=8080 # local",
        "",
        "# Unused",
        'NAME="app"',
        "DUP=2",
        "",
        "# Where the API is",
        "API_URL=http://x",
      ].join("\n")
    )
    expect(mergeEnvs(left, right, "left", {}, "left").output).toContain(
      "export PORT=3000 # local"
    )
  })

  it("never glues an old comment onto a new value", () => {
    const merge = (left: string) =>
      mergeEnvs(left, "A=new", "right", {}, "left").output
    // To a shell `abc#old` is all value, so it goes with it.
    expect(merge("A=abc#old")).toBe("A=new")
    expect(merge("A= # hint")).toBe("A=new # hint")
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
      // `name==` can be the last line of a key, which dotenv reads and we do not.
      if (/\w[^\S\n]*[=:][^\S\n]*=[^\S\n]*$/m.test(source)) continue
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
