import sample from "../../../fixtures/reports/sample.json"
import { parseReport } from "./parse"
import type { Report } from "./report"

/** A version 1 report, for tests of what older releases wrote. */
export function loadSampleReportV1(): Report {
  const result = parseReport(sample)
  if (!result.ok) throw new Error(`Invalid sample report: ${result.error}`)
  return result.report
}
