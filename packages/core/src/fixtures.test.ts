import { readdirSync, readFileSync } from "node:fs"
import { describe, expect, it } from "vite-plus/test"

import { parseEnv } from "./env"
import type { EnvEntry, EnvIssue } from "./env"

type ParserCase = {
  name: string
  input: string
  expected: {
    entries: EnvEntry[]
    issues: Array<Pick<EnvIssue, "severity" | "line" | "key">>
    duplicateKeys: string[]
  }
}

const fixturesDirectory = new URL("../../../fixtures/env/", import.meta.url)
const cases = readdirSync(fixturesDirectory)
  .filter((file) => file.endsWith(".json"))
  .sort()
  .map((file) => {
    const parserCase = JSON.parse(
      readFileSync(new URL(file, fixturesDirectory), "utf8")
    ) as ParserCase
    return [file, parserCase] as const
  })

describe("shared parser fixtures", () => {
  it("finds the fixture files", () => {
    expect(cases.length).toBeGreaterThan(0)
  })

  it.each(cases)("%s", (_file, parserCase) => {
    const document = parseEnv(parserCase.input)

    expect(document.entries).toEqual(parserCase.expected.entries)
    expect(
      document.issues.map(({ severity, line, key }) => ({
        severity,
        line,
        key,
      }))
    ).toEqual(parserCase.expected.issues)
    expect(document.duplicateKeys).toEqual(parserCase.expected.duplicateKeys)
  })
})
