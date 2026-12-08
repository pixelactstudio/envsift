import type { EnvScore } from "@envsift/core"
import { SCORE_BAND_LABELS, SCORE_ROASTS } from "@/data/score-roasts"

/** Everything the share card shows: names and counts only, never values. */
export type ScoreCardData = {
  score: number
  grade: EnvScore["grade"]
  band: string
  roast: string
  variableCount: number
  categories: Array<{ label: string; score: number; findings: number }>
  topFindings: Array<{ title: string; variable?: string }>
}

/** Stable roast for a result, so the same file always gets the same line. */
export function roastFor(result: Pick<EnvScore, "band" | "score">) {
  const lines = SCORE_ROASTS[result.band]
  return lines[result.score % lines.length]
}

export function scoreCardData(result: EnvScore): ScoreCardData {
  return {
    score: result.score,
    grade: result.grade,
    band: SCORE_BAND_LABELS[result.band],
    roast: roastFor(result),
    variableCount: result.variableCount,
    categories: result.categories
      .filter(({ checked }) => checked)
      .map(({ label, score, findings }) => ({ label, score, findings })),
    topFindings: result.findings
      .slice(0, 3)
      .map(({ title, variable }) => ({ title, variable })),
  }
}
