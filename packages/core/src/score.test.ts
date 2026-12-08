import { describe, expect, it } from "vite-plus/test"

import { DEFAULT_SECRET_RULES } from "./default-rules"
import { loadSecretRules, matchSecretRule, publicPrefixOf } from "./rules"
import { scoreBadgeMarkdown, scoreBand, scoreEnv, scoreGrade } from "./score"

// Inline fixture rules keep these tests independent of the shipped rules file.
const RULES = loadSecretRules({
  version: 1,
  rules: [
    {
      id: "fake-live",
      provider: "Fakepay",
      label: "Fakepay live key",
      pattern: "\\bfakelive_[a-z]{16,}\\b",
      mode: "live",
      severity: "critical",
      revokeUrl: "https://fakepay.invalid/keys",
      keywords: ["fakelive_"],
    },
    {
      id: "fake-test",
      provider: "Fakepay",
      label: "Fakepay test key",
      pattern: "\\bfaketest_[a-z]{16,}\\b",
      mode: "test",
      severity: "low",
      keywords: ["faketest_"],
    },
  ],
})

const LIVE = "fakelive_aaaaaaaaaaaaaaaa"
const PUBLIC_LIVE = "fakelive_bbbbbbbbbbbbbbbb"

describe("loadSecretRules", () => {
  it("tolerates empty, placeholder, and broken rules data", () => {
    for (const data of [undefined, null, {}, [], { rules: "nope" }]) {
      const rules = loadSecretRules(data)
      expect(rules.rules).toEqual([])
      expect(rules.genericNames).toContain("SECRET")
      expect(rules.weakValues).toContain("changeme")
      expect(rules.publicPrefixes.map(({ prefix }) => prefix)).toContain(
        "NEXT_PUBLIC_"
      )
    }

    const rules = loadSecretRules({
      rules: [
        { id: "broken", pattern: "(" },
        { pattern: "abc" },
        { id: "insensitive", pattern: "(?i)abc_[0-9]+", severity: "weird" },
      ],
    })
    expect(rules.rules.map(({ id }) => id)).toEqual(["insensitive"])
    expect(rules.rules[0].severity).toBe("high")
    expect(matchSecretRule(rules, "ABC_123")?.id).toBe("insensitive")
  })

  it("matches rules by keyword and pattern and finds public prefixes", () => {
    expect(matchSecretRule(RULES, LIVE)?.id).toBe("fake-live")
    expect(matchSecretRule(RULES, "fakelive_short")).toBeUndefined()
    expect(matchSecretRule(RULES, "")).toBeUndefined()
    expect(publicPrefixOf(RULES, "NEXT_PUBLIC_URL")?.framework).toBe("next")
    expect(publicPrefixOf(RULES, "PUBLIC_URL")?.prefix).toBe("PUBLIC_")
    expect(publicPrefixOf(RULES, "SERVER_URL")).toBeUndefined()
  })

  it("loads the shipped rules file", () => {
    expect(DEFAULT_SECRET_RULES.version).toBeGreaterThanOrEqual(1)
    expect(DEFAULT_SECRET_RULES.publicPrefixes.length).toBeGreaterThan(0)
  })
})

describe("scoreEnv", () => {
  it("gives a clean file a perfect score", () => {
    const result = scoreEnv(
      'PORT=3000\nDATABASE_URL="postgres://localhost/app"',
      { rules: RULES }
    )
    expect(result).toMatchObject({
      score: 100,
      grade: "A",
      band: "spotless",
      variableCount: 2,
      exampleProvided: false,
      findings: [],
    })
    expect(result.categories.find(({ id }) => id === "example")?.checked).toBe(
      false
    )
  })

  it("scores each category and never returns values", () => {
    const source = [
      `STRIPE_SECRET_KEY=${LIVE}`,
      `NEXT_PUBLIC_STRIPE_SECRET=${PUBLIC_LIVE}`,
      "JWT_SECRET=changeme",
      "PORT=3000",
      "PORT=4000",
      "apiUrl=http://localhost",
      "GREETING=hello world",
    ].join("\n")
    const result = scoreEnv(source, { rules: RULES })
    const penalties = Object.fromEntries(
      result.categories.map(({ id, penalty }) => [id, penalty])
    )

    expect(penalties).toEqual({
      secrets: 12,
      "public-exposure": 20,
      "weak-values": 6,
      example: 0,
      duplicates: 6,
      format: 2,
      naming: 2,
    })
    expect(result.score).toBe(52)
    expect(result.grade).toBe("F")
    expect(result.band).toBe("risky")
    expect(result.findings[0]).toMatchObject({
      category: "public-exposure",
      severity: "critical",
      variable: "NEXT_PUBLIC_STRIPE_SECRET",
      provider: "Fakepay",
    })
    expect(
      result.findings.find(({ category }) => category === "naming")?.fix
    ).toContain("API_URL")

    const serialized = JSON.stringify(result)
    for (const value of [LIVE, PUBLIC_LIVE, "changeme", "hello world"]) {
      expect(serialized).not.toContain(value)
    }
  })

  it("compares names with .env.example and flags secrets committed there", () => {
    const result = scoreEnv("A=1\nB=2", {
      rules: RULES,
      example: `A=\nC=\nD=fakelive_cccccccccccccccc`,
    })

    expect(result.exampleProvided).toBe(true)
    expect(
      result.findings
        .map(({ id }) => id)
        .sort((left, right) => left.localeCompare(right))
    ).toEqual([
      "example:B:missing-in-example",
      "example:C:missing-locally",
      "example:D:missing-locally",
      "secrets:D:example",
    ])
    expect(result.score).toBe(61)
    expect(JSON.stringify(result)).not.toContain("cccccccc")
  })

  it("treats test keys lightly and penalizes invalid lines", () => {
    const result = scoreEnv(
      "PAYMENT_KEY=faketest_aaaaaaaaaaaaaaaa\nnot valid\n  PADDED=1",
      { rules: RULES }
    )
    expect(result.findings.map(({ id, severity }) => [id, severity])).toEqual([
      ["format:error:2", "high"],
      ["secrets:PAYMENT_KEY:fake-test", "low"],
      ["format:whitespace:3", "low"],
    ])
    expect(result.score).toBe(88)
  })

  it("flags weak secrets, case clashes, and works without rules", () => {
    const result = scoreEnv("API_KEY=abc\nDB_PASSWORD=\nToken=x\nTOKEN=y")
    const ids = result.findings.map(({ id }) => id)
    expect(ids).toContain("weak-values:API_KEY:short")
    expect(ids).toContain("weak-values:DB_PASSWORD:empty")
    expect(ids).toContain("naming:TOKEN:case-clash")
    expect(ids).toContain("naming:Token:case")
  })
})

describe("score helpers", () => {
  it("maps scores to grades and bands", () => {
    expect([95, 85, 75, 65, 10].map(scoreGrade)).toEqual([
      "A",
      "B",
      "C",
      "D",
      "F",
    ])
    expect([100, 92, 80, 61, 45, 5].map(scoreBand)).toEqual([
      "spotless",
      "tidy",
      "decent",
      "messy",
      "risky",
      "on-fire",
    ])
  })

  it("builds shields.io badge markdown without file data", () => {
    expect(scoreBadgeMarkdown({ score: 87, grade: "B" })).toBe(
      "[![env hygiene: 87/100](https://img.shields.io/badge/env%20hygiene-87%2F100%20B-green)](https://envsift.damnlabs.com/score)"
    )
  })
})
