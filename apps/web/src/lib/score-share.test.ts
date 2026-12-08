import { expect, it } from "vite-plus/test"

import { scoreEnv } from "@envsift/core"
import { SCORE_ROASTS } from "@/data/score-roasts"
import { roastFor, scoreCardData } from "./score-share"

it("builds share card data with names and counts but no values", () => {
  const result = scoreEnv(
    "JWT_SECRET=changeme\nGREETING=hello world\nPORT=1\nPORT=2",
    { example: "PORT=\nMISSING_HERE=" }
  )
  const card = scoreCardData(result)

  expect(card.score).toBe(result.score)
  expect(card.categories).toHaveLength(7)
  expect(card.topFindings.length).toBeLessThanOrEqual(3)
  expect(card.topFindings.map(({ variable }) => variable)).toContain(
    "JWT_SECRET"
  )
  const serialized = JSON.stringify(card)
  expect(serialized).not.toContain("changeme")
  expect(serialized).not.toContain("hello world")
})

it("skips the example category when no example was given", () => {
  const card = scoreCardData(scoreEnv("PORT=3000"))
  expect(card.categories.map(({ label }) => label)).not.toContain(
    "Missing from example"
  )
  expect(card.band).toBe("Spotless")
})

it("picks a stable roast from the score band", () => {
  const first = roastFor({ band: "messy", score: 64 })
  expect(first).toBe(roastFor({ band: "messy", score: 64 }))
  expect(SCORE_ROASTS.messy).toContain(first)
  for (const lines of Object.values(SCORE_ROASTS)) {
    expect(lines.length).toBeGreaterThan(0)
  }
})
