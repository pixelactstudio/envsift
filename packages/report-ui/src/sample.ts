import sample from "../../../fixtures/reports/sample.json"
import { parseReport } from "./parse"
import type { Report } from "./report"

/** The sample report from `fixtures/reports/sample.json`, validated. */
export function loadSampleReport(): Report {
  const result = parseReport(sample)
  if (!result.ok) throw new Error(`Invalid sample report: ${result.error}`)
  return result.report
}
