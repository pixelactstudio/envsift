import type { ScoreCardData } from "@/lib/score-share"

export const CARD_WIDTH = 1200
export const CARD_HEIGHT = 630

const FONT = '"Inter Variable", Inter, system-ui, sans-serif'
const MONO = 'ui-monospace, "SFMono-Regular", Menlo, Consolas, monospace'
const COLORS = {
  background: "#0a0a0a",
  panel: "#141414",
  border: "#262626",
  text: "#fafafa",
  muted: "#a3a3a3",
  track: "#262626",
}
const GRADE_COLORS: Record<ScoreCardData["grade"], string> = {
  A: "#22c55e",
  B: "#84cc16",
  C: "#eab308",
  D: "#f97316",
  F: "#ef4444",
}

function barColor(score: number) {
  if (score >= 90) return GRADE_COLORS.A
  if (score >= 70) return GRADE_COLORS.C
  if (score >= 40) return GRADE_COLORS.D
  return GRADE_COLORS.F
}

function fitText(
  context: CanvasRenderingContext2D,
  text: string,
  maxWidth: number
) {
  if (context.measureText(text).width <= maxWidth) return text
  let end = text.length
  while (
    end > 0 &&
    context.measureText(`${text.slice(0, end)}…`).width > maxWidth
  ) {
    end -= 1
  }
  return `${text.slice(0, end)}…`
}

function wrapText(
  context: CanvasRenderingContext2D,
  text: string,
  maxWidth: number,
  maxLines: number
) {
  const lines: string[] = []
  let current = ""
  for (const word of text.split(/\s+/)) {
    const candidate = current ? `${current} ${word}` : word
    if (context.measureText(candidate).width <= maxWidth || !current) {
      current = candidate
    } else {
      lines.push(current)
      current = word
    }
  }
  if (current) lines.push(current)
  if (lines.length <= maxLines) return lines
  const kept = lines.slice(0, maxLines)
  kept[maxLines - 1] = fitText(context, `${kept[maxLines - 1]}…`, maxWidth)
  return kept
}

/** Draws the share card. The data holds names and counts only. */
export function drawScoreCard(canvas: HTMLCanvasElement, data: ScoreCardData) {
  canvas.width = CARD_WIDTH
  canvas.height = CARD_HEIGHT
  const context = canvas.getContext("2d")
  if (!context) throw new Error("Canvas is not available.")

  const accent = GRADE_COLORS[data.grade]
  context.fillStyle = COLORS.background
  context.fillRect(0, 0, CARD_WIDTH, CARD_HEIGHT)
  context.fillStyle = accent
  context.fillRect(0, 0, CARD_WIDTH, 8)
  context.textBaseline = "alphabetic"

  // Header
  context.fillStyle = COLORS.muted
  context.font = `600 22px ${FONT}`
  context.fillText("ENV HYGIENE SCORE", 64, 80)
  context.textAlign = "right"
  context.fillStyle = COLORS.text
  context.font = `600 24px ${FONT}`
  context.fillText("EnvSift", CARD_WIDTH - 64, 80)
  context.textAlign = "left"

  // Score
  context.fillStyle = COLORS.text
  context.font = `700 168px ${FONT}`
  const scoreText = String(data.score)
  context.fillText(scoreText, 56, 260)
  const scoreWidth = context.measureText(scoreText).width
  context.fillStyle = COLORS.muted
  context.font = `500 40px ${FONT}`
  context.fillText("/100", 64 + scoreWidth, 260)

  context.fillStyle = accent
  context.fillRect(64, 296, 120, 56)
  context.fillStyle = COLORS.background
  context.font = `700 32px ${FONT}`
  context.textAlign = "center"
  context.fillText(`Grade ${data.grade}`, 124, 335)
  context.textAlign = "left"
  context.fillStyle = COLORS.text
  context.font = `600 28px ${FONT}`
  context.fillText(data.band, 204, 335)

  context.fillStyle = COLORS.muted
  context.font = `italic 400 26px ${FONT}`
  wrapText(context, `“${data.roast}”`, 460, 3).forEach((line, index) => {
    context.fillText(line, 64, 410 + index * 36)
  })

  context.font = `400 20px ${FONT}`
  context.fillText(
    `${data.variableCount} variables checked in the browser · no values shared`,
    64,
    CARD_HEIGHT - 56
  )

  // Category bars
  const left = 600
  const width = CARD_WIDTH - left - 64
  context.fillStyle = COLORS.panel
  context.fillRect(left - 24, 112, width + 48, 300)
  context.strokeStyle = COLORS.border
  context.strokeRect(left - 24, 112, width + 48, 300)
  data.categories.slice(0, 7).forEach((category, index) => {
    const y = 148 + index * 38
    context.fillStyle = COLORS.text
    context.font = `500 19px ${FONT}`
    context.fillText(fitText(context, category.label, width - 120), left, y)
    context.textAlign = "right"
    context.fillStyle = COLORS.muted
    context.fillText(
      category.findings
        ? `${category.findings} issue${category.findings === 1 ? "" : "s"}`
        : "clean",
      left + width,
      y
    )
    context.textAlign = "left"
    context.fillStyle = COLORS.track
    context.fillRect(left, y + 8, width, 6)
    context.fillStyle = barColor(category.score)
    context.fillRect(left, y + 8, (width * category.score) / 100, 6)
  })

  // Top findings, names only
  context.fillStyle = COLORS.muted
  context.font = `600 16px ${FONT}`
  context.fillText(
    data.topFindings.length ? "TOP FINDINGS" : "NO FINDINGS",
    left - 24,
    448
  )
  data.topFindings.forEach((finding, index) => {
    const y = 482 + index * 30
    context.fillStyle = COLORS.text
    context.font = `500 18px ${MONO}`
    const name = finding.variable ? `${finding.variable} ` : ""
    context.fillText(fitText(context, name, 240), left - 24, y)
    const nameWidth = Math.min(context.measureText(name).width, 240)
    context.fillStyle = COLORS.muted
    context.font = `400 18px ${FONT}`
    context.fillText(
      fitText(context, finding.title, width + 48 - nameWidth),
      left - 24 + nameWidth,
      y
    )
  })

  context.fillStyle = COLORS.muted
  context.font = `500 20px ${FONT}`
  context.textAlign = "right"
  context.fillText(
    "envsift.damnlabs.com/score",
    CARD_WIDTH - 64,
    CARD_HEIGHT - 56
  )
  context.textAlign = "left"
}

export function canvasToPng(canvas: HTMLCanvasElement) {
  return new Promise<Blob>((resolve, reject) => {
    canvas.toBlob((blob) => {
      if (blob) resolve(blob)
      else reject(new Error("Could not create the image."))
    }, "image/png")
  })
}
