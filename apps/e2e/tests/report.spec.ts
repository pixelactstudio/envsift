import { fileURLToPath } from "node:url"

import { expect, test } from "@playwright/test"

const SAMPLE_REPORT = fileURLToPath(
  new URL("../../../fixtures/reports/sample.json", import.meta.url)
)

test("report viewer opens a dropped report file", async ({ page }) => {
  await page.goto("/report")
  await page.waitForLoadState("networkidle")

  await page.locator('input[type="file"]').setInputFiles(SAMPLE_REPORT)

  await expect(
    page.getByRole("heading", { level: 1, name: "acme-shop" })
  ).toBeVisible()
  await expect(page.getByText("Health score")).toBeVisible()

  await page.getByRole("tab", { name: /^Variables/ }).click()
  await expect(page.getByText("Showing 12 of 12 variables")).toBeVisible()

  await page.getByRole("button", { name: /^Missing/ }).click()
  await expect(page.getByText("Showing 3 of 12 variables")).toBeVisible()

  await page.getByRole("tab", { name: /^Findings/ }).click()
  await expect(page.getByRole("tabpanel")).toContainText("Critical")
})

test("report viewer loads the sample report", async ({ page }) => {
  await page.goto("/report")
  await page.waitForLoadState("networkidle")

  await page.getByRole("button", { name: "Try a sample report" }).click()

  await expect(
    page.getByRole("heading", { level: 1, name: "acme-shop" })
  ).toBeVisible()
})

test("report viewer rejects a file that is not a report", async ({ page }) => {
  await page.goto("/report")
  await page.waitForLoadState("networkidle")

  await page.locator('input[type="file"]').setInputFiles({
    name: "notes.json",
    mimeType: "application/json",
    buffer: Buffer.from('{"hello":"world"}'),
  })

  await expect(page.getByRole("alert")).toBeVisible()
  await expect(page.getByRole("heading", { name: "acme-shop" })).toHaveCount(0)
})
