import { describe, expect, it } from "vite-plus/test"

import {
  countBySeverity,
  findingsByVariable,
  groupBySeverity,
  groupFindings,
  isExampleFile,
  readsByPackage,
  reportStats,
  sortFindings,
  summarizeVariables,
} from "./derive"
import type { VariableSummary } from "./derive"
import {
  countByFilter,
  DEFAULT_FINDING_QUERY,
  DEFAULT_QUERY,
  filterFindings,
  filterVariables,
} from "./filters"
import type { VariableQuery } from "./filters"
import type { Finding } from "./report"
import { loadSampleReport } from "./sample"
import { loadSampleReportV1 } from "./testing"

const report = loadSampleReportV1()
const summaries = summarizeVariables(report)

function summary(name: string): VariableSummary {
  const found = summaries.find((entry) => entry.variable.name === name)
  if (!found) throw new Error(`No variable ${name}`)
  return found
}

function names(query: Partial<VariableQuery>) {
  const rows = filterVariables(summaries, { ...DEFAULT_QUERY, ...query })
  return rows.map((entry) => entry.variable.name)
}

describe("summarizeVariables", () => {
  it("flags a secret that reaches client code as exposed", () => {
    const { flags } = summary("NEXT_PUBLIC_STRIPE_SECRET_KEY")
    expect(flags.exposed).toBe(true)
    expect(flags.client).toBe(true)
    expect(flags.secret).toBe(true)
  })

  it("flags variables read in code but defined nowhere as missing", () => {
    expect(summary("ANALYTICS_WRITE_KEY").flags.missing).toBe(true)
    expect(summary("ANALYTICS_WRITE_KEY").definedIn).toEqual([])
  })

  it("flags variables missing from the example file", () => {
    expect(summary("STRIPE_WEBHOOK_SECRET").flags.missing).toBe(true)
    expect(summary("DATABASE_URL").flags.missing).toBe(false)
  })

  it("flags defined but never read variables as unused", () => {
    expect(summary("LEGACY_MAILGUN_KEY").flags.unused).toBe(true)
    expect(summary("DATABASE_URL").flags.unused).toBe(false)
  })

  it("lists defining files in load order", () => {
    expect(summary("DATABASE_URL").definedIn).toEqual([
      ".env.local",
      ".env.production",
      ".env",
      ".env.example",
    ])
  })

  it("derives providers, modes and shapes", () => {
    const stripe = summary("STRIPE_SECRET_KEY")
    expect(stripe.providers).toEqual(["Stripe"])
    expect(stripe.mode).toBe("live")
    expect(stripe.shape).toBe("secret")
    expect(summary("DATABASE_URL").shape).toBe("postgres-url")
  })

  it("counts distinct values outside the example file", () => {
    expect(summary("JWT_SECRET").distinctValues).toBe(1)
    expect(summary("DATABASE_URL").distinctValues).toBe(3)
  })

  it("attaches findings and the worst severity", () => {
    const jwt = summary("JWT_SECRET")
    expect(jwt.findings.map((finding) => finding.kind)).toEqual([
      "weak-value",
      "same-secret-across-envs",
    ])
    expect(jwt.worstSeverity).toBe("high")
    expect(summary("REDIS_URL").worstSeverity).toBe("info")
    expect(summary("NODE_ENV").worstSeverity).toBeUndefined()
  })
})

describe("reportStats", () => {
  it("counts the sample report", () => {
    expect(reportStats(report, summaries)).toEqual({
      variables: 12,
      envFiles: 4,
      usages: 17,
      usageFiles: 16,
      secrets: 8,
      publicVariables: 3,
      missing: 3,
      unused: 1,
      exposed: 1,
      findings: { critical: 2, high: 3, medium: 3, low: 1, info: 1 },
      providers: ["Mailgun", "Stripe", "Supabase"],
    })
  })
})

describe("findings helpers", () => {
  it("groups by severity, most severe first, skipping empty groups", () => {
    const groups = groupBySeverity(report.findings)
    expect(groups.map((group) => group.severity)).toEqual([
      "critical",
      "high",
      "medium",
      "low",
      "info",
    ])
    expect(groupBySeverity([])).toEqual([])
  })

  it("sorts findings without mutating the input", () => {
    const reversed = [...report.findings].reverse()
    const sorted = sortFindings(reversed)
    expect(sorted[0]?.severity).toBe("critical")
    expect(sorted.at(-1)?.severity).toBe("info")
    expect(reversed[0]?.severity).toBe("info")
  })

  it("counts by severity", () => {
    expect(countBySeverity([])).toEqual({
      critical: 0,
      high: 0,
      medium: 0,
      low: 0,
      info: 0,
    })
  })
})

describe("readsByPackage", () => {
  it("puts the app first and flags packages that read secrets", () => {
    const readers = readsByPackage(report)
    expect(readers.map((reader) => reader.by)).toEqual([
      "app",
      "react-dom",
      "@prisma/client",
      "analytics-sdk",
    ])
    expect(readers[0]?.reads).toBe(12)
    expect(readers.at(-1)?.secrets).toEqual(["STRIPE_SECRET_KEY"])
  })
})

describe("filterVariables", () => {
  it("sorts by severity by default", () => {
    expect(names({}).slice(0, 2)).toEqual([
      "NEXT_PUBLIC_STRIPE_SECRET_KEY",
      "JWT_SECRET",
    ])
  })

  it("combines filters with AND", () => {
    expect(names({ filters: ["missing"], sort: "name" })).toEqual([
      "ANALYTICS_WRITE_KEY",
      "NEXT_PUBLIC_STRIPE_SECRET_KEY",
      "STRIPE_WEBHOOK_SECRET",
    ])
    expect(names({ filters: ["missing", "exposed"] })).toEqual([
      "NEXT_PUBLIC_STRIPE_SECRET_KEY",
    ])
    expect(names({ filters: ["unused"] })).toEqual(["LEGACY_MAILGUN_KEY"])
  })

  it("searches names, files and providers case-insensitively", () => {
    expect(names({ search: "redis" })).toEqual(["REDIS_URL"])
    expect(names({ search: "supabase-admin.ts" })).toEqual([
      "SUPABASE_SERVICE_ROLE_KEY",
    ])
    expect(names({ search: "mailgun" })).toEqual(["LEGACY_MAILGUN_KEY"])
    expect(names({ search: "  " })).toHaveLength(12)
  })

  it("sorts by usages and by file count", () => {
    expect(names({ sort: "usages" })[0]).toBe("DATABASE_URL")
    expect(names({ sort: "files" })[0]).toBe("DATABASE_URL")
  })

  it("counts every filter", () => {
    expect(countByFilter(summaries)).toEqual({
      missing: 3,
      unused: 1,
      secret: 8,
      exposed: 1,
      client: 3,
    })
  })
})

function finding(id: string, overrides: Partial<Finding> = {}): Finding {
  return {
    id,
    severity: "medium",
    kind: "unused",
    title: id,
    detail: "",
    ...overrides,
  }
}

describe("groupFindings", () => {
  it("makes one group per severity and kind, most severe first", () => {
    const groups = groupFindings(report.findings)
    expect(groups.map((group) => group.id)).toEqual([
      "critical-public-secret",
      "critical-committed-env-file",
      "high-weak-value",
      "high-same-secret-across-envs",
      "high-trace-unexpected-read",
      "medium-missing-in-example",
      "medium-expiring",
      "low-unused",
      "info-duplicate-key",
    ])
  })

  it("keeps a shared fix and otherwise gives one action for the group", () => {
    const same = groupFindings([
      finding("a", { fix: "Delete it." }),
      finding("b", { fix: "Delete it." }),
    ])
    expect(same[0]?.action).toBe("Delete it.")
    const mixed = groupFindings([
      finding("a", { fix: "Delete A." }),
      finding("b", { fix: "Delete B." }),
    ])
    expect(mixed[0]?.action).toBe(
      "Remove what nothing outside this project needs."
    )
  })

  it("joins commands and builds lines for the example file", () => {
    const committed = groupFindings(
      ["a", "b"].map((path) =>
        finding(path, {
          kind: "committed-env-file",
          command: `git rm --cached ${path}/.env`,
        })
      )
    )
    expect(committed[0]?.commands).toEqual(["git rm --cached a/.env b/.env"])
    const quoted = groupFindings(
      ["a", "b"].map((path) =>
        finding(path, {
          kind: "committed-env-file",
          command: `git rm --cached -- '${path}/.env'`,
        })
      )
    )
    expect(quoted[0]?.commands).toEqual([
      "git rm --cached -- 'a/.env' 'b/.env'",
    ])
    const missing = groupFindings(
      ["API_URL", "PORT", "API_URL", "A\nrm x"].map((name, index) =>
        finding(String(index), { kind: "missing-in-example", variable: name })
      )
    )
    expect(missing[0]?.lines).toBe("API_URL=\nPORT=")
    expect(missing[0]?.commands).toEqual([])
  })
})

describe("filterFindings", () => {
  const ids = (search: string) =>
    filterFindings(report.findings, { ...DEFAULT_FINDING_QUERY, search }).map(
      (entry) => entry.variable ?? entry.file
    )

  it("searches titles, names, files and group names", () => {
    expect(ids("mailgun")).toEqual(["LEGACY_MAILGUN_KEY"])
    expect(ids("checkout-button")).toEqual(["NEXT_PUBLIC_STRIPE_SECRET_KEY"])
    expect(ids("placeholder or weak")).toEqual(["JWT_SECRET"])
    expect(ids("")).toHaveLength(10)
  })

  it("keeps any of the chosen severities", () => {
    const chosen = filterFindings(report.findings, {
      search: "",
      severities: ["critical", "info"],
    })
    expect(chosen.map((entry) => entry.severity)).toEqual([
      "critical",
      "critical",
      "info",
    ])
  })
})

describe("version 2 reports", () => {
  const next = loadSampleReport()

  function flags(name: string) {
    const all = summarizeVariables(next)
    return all.find((entry) => entry.variable.name === name)!.flags
  }

  it("takes missing and unused from the status", () => {
    expect(flags("AUTH_SECRET").missing).toBe(true)
    expect(flags("DATABASE_URL").missing).toBe(false)
    // No file defines it, but the system sets it.
    expect(flags("NODE_ENV").missing).toBe(false)
    expect(flags("STRIPE_WEBHOOK_SECRT").unused).toBe(true)
  })

  it("does not flag an optional name as missing", () => {
    const optional = {
      ...next,
      findings: [],
      variables: next.variables.map((entry) => ({ ...entry, optional: true })),
    }
    expect(reportStats(optional).missing).toBe(0)
  })

  it("flags no name as missing before the project is set up", () => {
    const fresh = { ...next, setup: "not-set-up" as const, findings: [] }
    expect(reportStats(fresh).missing).toBe(0)
  })

  it("links a finding about several names to each", () => {
    const byName = findingsByVariable(next.findings)
    const kinds = (name: string) => byName.get(name)?.map(({ kind }) => kind)
    expect(kinds("STRIPE_WEBHOOK_SECRT")).toEqual(["misspelled"])
    expect(kinds("STRIPE_WEBHOOK_SECRET")).toEqual([
      "misspelled",
      "missing-in-turbo",
    ])
  })

  it("believes the report about which files are templates", () => {
    const file = next.envFiles[0]!
    expect(isExampleFile({ ...file, path: ".env.defaults" })).toBe(false)
  })

  it("narrows the lists to one app or to some findings", () => {
    const worker = filterVariables(summarizeVariables(next), {
      ...DEFAULT_QUERY,
      app: "apps/worker",
    })
    // Those with findings come first: the list sorts by severity, then name.
    expect(worker.map((entry) => entry.variable.name)).toEqual([
      "DB_LOG",
      "SLACK_WEBHOOK_URL",
      "DATABASE_URL",
      "REDIS_URL",
    ])

    // A finding without `apps` is about all of them.
    const shared: Finding = {
      id: "shared",
      severity: "info",
      kind: "invalid-line",
      title: "A line cannot be read",
      detail: "",
    }
    const ids = (query: Partial<typeof DEFAULT_FINDING_QUERY>) =>
      filterFindings([...next.findings, shared], {
        ...DEFAULT_FINDING_QUERY,
        ...query,
      }).map(({ id }) => id)
    expect(ids({ app: "apps/worker" })).toEqual([
      "missing-in-example:apps/api/.env.example:DB_LOG",
      "missing-in-turbo:DB_LOG",
      "missing-in-turbo:SLACK_WEBHOOK_URL",
      "shared",
    ])
    const typo = "misspelled:apps/web/.env.local:STRIPE_WEBHOOK_SECRT:2"
    expect(ids({ ids: [typo] })).toEqual([typo])
  })
})
