import type { Score } from "../report"

const GRADE_COPY: Record<Score["grade"], string> = {
  A: "In great shape",
  B: "Mostly healthy",
  C: "Needs attention",
  D: "Risky",
  F: "Needs urgent work",
}

export function ScoreGauge({ score }: { score: Score }) {
  const value = Math.max(0, Math.min(100, Math.round(score.value)))
  return (
    <figure
      className="esr-gauge"
      data-grade={score.grade}
      aria-label={`Score ${value} out of 100, grade ${score.grade}`}
    >
      <svg viewBox="0 0 120 70" role="presentation">
        <path
          className="esr-gauge-track"
          d="M10 62 A50 50 0 0 1 110 62"
          pathLength={100}
        />
        <path
          className="esr-gauge-value"
          d="M10 62 A50 50 0 0 1 110 62"
          pathLength={100}
          // A score of 0 still shows a red start instead of an empty arc.
          strokeDasharray={`${Math.max(value, 1.5)} 100`}
        />
      </svg>
      <div className="esr-gauge-label">
        <strong>{value}</strong>
        <span>Grade {score.grade}</span>
      </div>
      <figcaption>{GRADE_COPY[score.grade]}</figcaption>
    </figure>
  )
}
