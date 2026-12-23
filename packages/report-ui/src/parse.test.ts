import { readFileSync } from "node:fs"
import Ajv2020 from "ajv/dist/2020"
import schema from "@envsift/rules/report.schema.json"
import { describe, expect, it } from "vite-plus/test"

import sampleV2 from "../../../fixtures/reports/sample-v2.json"
import {
  decodeReportData,
  encodeReportData,
  parseReport,
  parseReportText,
  readEmbeddedReport,
  REPORT_ELEMENT_ID,
  reportDataFromHash,
} from "./parse"
import { loadSampleReport } from "./sample"

const sampleText = readFileSync(
  new URL("../../../fixtures/reports/sample.json", import.meta.url),
  "utf8"
)

type MutableVariable = { perFile: Record<string, Record<string, unknown>> }

function sampleJson(): Record<string, unknown> {
  return JSON.parse(sampleText) as Record<string, unknown>
}

describe("report schema", () => {
  it("accepts the sample fixture", () => {
    const ajv = new Ajv2020({ allErrors: true, validateFormats: false })
    const validate = ajv.compile(schema)
    const valid = validate(sampleJson())
    expect(validate.errors ?? []).toEqual([])
    expect(valid).toBe(true)
  })
})

describe("parseReport", () => {
  it("parses the sample fixture without losing data", () => {
    const result = parseReport(sampleJson())
    expect(result.ok).toBe(true)
    if (!result.ok) return
    expect(result.report).toEqual(sampleJson())
    expect(result.report.variables).toHaveLength(12)
    expect(result.report.score).toEqual({ value: 58, grade: "D" })
  })

  it("loads the bundled sample", () => {
    expect(loadSampleReport().project.name).toBe("acme-shop")
  })

  it("opens a version 2 file without losing data", () => {
    expect(parseReport(sampleV2)).toEqual({ ok: true, report: sampleV2 })
  })

  it("requires nothing that version 2 added", () => {
    const result = parseReport({
      ...sampleJson(),
      schemaVersion: 2,
      apps: [{ app: "." }],
      score: { value: 58, grade: "D", losses: [{ title: "x", points: 1 }] },
    })
    expect(result.ok).toBe(true)
  })

  it("names the path of an invalid version 2 field", () => {
    expect(parseReport({ ...sampleV2, apps: [{ name: "web" }] })).toEqual({
      ok: false,
      error: "apps[0].app must be a string.",
    })
  })

  it("rejects other schema versions", () => {
    const result = parseReport({ ...sampleJson(), schemaVersion: 3 })
    expect(result).toEqual({
      ok: false,
      error: expect.stringContaining("unsupported schema version"),
    })
  })

  it("names the path of an invalid field", () => {
    const report = sampleJson()
    const findings = report.findings as Array<Record<string, unknown>>
    findings[0] = { ...findings[0], severity: "urgent" }
    const result = parseReport(report)
    expect(result.ok).toBe(false)
    if (result.ok) return
    expect(result.error).toContain("findings[0].severity")
  })

  it("rejects fingerprints that are not 16 hex characters", () => {
    const report = sampleJson()
    const variables = report.variables as MutableVariable[]
    const first = variables[0]
    if (!first) throw new Error("missing variable")
    first.perFile[".env"] = { present: true, fingerprint: "NOT-HEX" }
    const result = parseReport(report)
    expect(result.ok).toBe(false)
  })

  it("rejects scores out of range", () => {
    const result = parseReport({
      ...sampleJson(),
      score: { value: 140, grade: "A" },
    })
    expect(result.ok).toBe(false)
  })

  it("rejects values that are not objects", () => {
    expect(parseReport(null).ok).toBe(false)
    expect(parseReport([]).ok).toBe(false)
    expect(parseReport("report").ok).toBe(false)
  })

  it("keeps optional sections optional", () => {
    const report = sampleJson()
    delete report.trace
    delete report.machine
    const result = parseReport(report)
    expect(result.ok).toBe(true)
    if (!result.ok) return
    expect(result.report.trace).toBeUndefined()
    expect(result.report.machine).toBeUndefined()
  })

  it("ignores the team field in old reports", () => {
    // Old reports that still carry the team section must still parse.
    const report = { ...sampleJson(), team: { environments: [] } }
    const result = parseReport(report)
    expect(result.ok).toBe(true)
  })
})

describe("parseReportText", () => {
  it("reports invalid JSON", () => {
    expect(parseReportText("{not json")).toEqual({
      ok: false,
      error: "This file is not valid JSON.",
    })
  })
})

describe("readEmbeddedReport", () => {
  it("reads the script element the CLI injects", () => {
    const root = {
      getElementById: (id: string) =>
        id === REPORT_ELEMENT_ID
          ? ({ textContent: sampleText } as HTMLElement)
          : null,
    }
    const result = readEmbeddedReport(root)
    expect(result?.ok).toBe(true)
  })

  it("returns undefined when the page has no report", () => {
    expect(readEmbeddedReport({ getElementById: () => null })).toBeUndefined()
  })
})

describe("#data= fragments", () => {
  it("round-trips a report", async () => {
    const report = loadSampleReport()
    const data = await encodeReportData(report)
    expect(data).toMatch(/^[\w-]+$/)
    expect(reportDataFromHash(`#data=${data}`)).toBe(data)
    const decoded = await decodeReportData(data)
    expect(decoded).toEqual({ ok: true, report })
  })

  it("reports damaged links", async () => {
    const result = await decodeReportData("bm90LWRlZmxhdGU")
    expect(result.ok).toBe(false)
  })

  it("ignores fragments without data", () => {
    expect(reportDataFromHash("#tab=variables")).toBeUndefined()
  })
})
