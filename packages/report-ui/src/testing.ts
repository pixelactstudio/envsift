import sample from "../../../fixtures/reports/sample-v2.json"
import { parseReport } from "./parse"
import type { Report } from "./report"

/** The version 2 sample from `fixtures/reports`, for tests. */
export function loadSampleReportV2(): Report {
  const result = parseReport(sample)
  if (!result.ok) throw new Error(`Invalid sample report: ${result.error}`)
  return result.report
}
