import sample from "../../../fixtures/reports/sample-v2.json"
import { parseReport } from "./parse"
import type { Report } from "./report"

/** The report behind "Try a sample report", written by `envsift report`. */
export function loadSampleReport(): Report {
  const result = parseReport(sample)
  if (!result.ok) throw new Error(`Invalid sample report: ${result.error}`)
  return result.report
}
