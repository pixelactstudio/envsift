import { expect, test } from "@playwright/test"

const SECRET_VALUE = "not-a-real-value-123"

test("score grades a pasted file and shares a value-free card", async ({
  page,
}) => {
  await page.goto("/score")
  await page.waitForLoadState("networkidle")

  const source = [
    `JWT_SECRET=${SECRET_VALUE}`,
    "NEXT_PUBLIC_ADMIN_PASSWORD=letmein",
    "PORT=3000",
    "PORT=4000",
  ].join("\n")
  await page.locator("#score-env").fill(source)

  await expect(page.locator("#score-value")).toContainText("/100")
  await expect(
    page.getByText("NEXT_PUBLIC_ADMIN_PASSWORD").first()
  ).toBeVisible()

  const card = page.getByTestId("score-card")
  await expect(card.locator("img")).toBeVisible()
  const cardData = await card.getAttribute("data-card")
  expect(cardData).toContain("NEXT_PUBLIC_ADMIN_PASSWORD")
  expect(cardData).not.toContain(SECRET_VALUE)
  expect(cardData).not.toContain("letmein")

  const downloadPromise = page.waitForEvent("download")
  await page.getByRole("button", { name: "Download PNG" }).click()
  const download = await downloadPromise
  expect(download.suggestedFilename()).toMatch(/^envsift-score-\d+\.png$/)

  await expect(page.getByText("img.shields.io/badge")).toBeVisible()
})

test("why diagnoses a Next.js client variable without NEXT_PUBLIC_", async ({
  page,
}) => {
  await page.goto("/why")
  await page.waitForLoadState("networkidle")

  const choose = (question: string, value: string) =>
    page
      .locator(`[data-why-question="${question}"] [data-value="${value}"]`)
      .click()

  await page.locator("#why-variable").fill("API_URL")
  await choose("stack", "next")
  await choose("location", "env-local")
  await choose("side", "client")
  await choose("when", "dev")
  await choose("restarted", "yes")

  const diagnosis = page.getByTestId("why-diagnosis")
  await expect(diagnosis).toContainText(
    "Browser code only sees NEXT_PUBLIC_ variables"
  )
  await expect(diagnosis).toContainText("NEXT_PUBLIC_API_URL")
  await expect(diagnosis).toContainText("envsift why API_URL")
})
