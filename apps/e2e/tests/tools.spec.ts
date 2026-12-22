import { expect, test } from "@playwright/test"
import type { Page } from "@playwright/test"

const EMPTY_COMPARISON = "Add ENV content to begin comparing."

async function openTool(page: Page, path: string) {
  await page.goto(path)
  await page.waitForLoadState("networkidle")
}

test("compare finds a missing variable", async ({ page }) => {
  await openTool(page, "/compare")
  await expect(page.getByText(EMPTY_COMPARISON)).toBeVisible()

  await page.locator("#compare-1").fill("SHARED=1\nONLY_A=yes")
  await page.locator("#compare-2").fill("SHARED=1")

  await expect(page.getByText(EMPTY_COMPARISON)).toHaveCount(0)
  await expect(page.getByText("ONLY_A").first()).toBeVisible()
})

test("example generator removes values", async ({ page }) => {
  await openTool(page, "/example")

  await page.locator("#example-input").fill("PORT=3000\nTOKEN=not-a-token")

  const output = page.locator("#example-output")
  await expect(output).toHaveValue(/TOKEN=/)
  await expect(output).not.toHaveValue(/not-a-token/)
})

test("validator reports invalid lines", async ({ page }) => {
  await openTool(page, "/validator")

  await page.locator("#validator-input").fill("VALID=yes\nnot valid")

  await expect(page.getByText("1 error", { exact: true })).toBeVisible()
  await expect(page.getByText("Line 2")).toBeVisible()
})

test("merge combines two files", async ({ page }) => {
  await openTool(page, "/merge")

  await page.locator("#merge-left").fill("A=1")
  await page.locator("#merge-right").fill("B=2")

  await expect(page.locator("#merge-output")).toHaveValue("A=1\nB=2")
})

test("formatter sorts variables", async ({ page }) => {
  await openTool(page, "/format")

  await page.locator("#format-source").fill("B=two\nA=one")

  await expect(page.locator("#format-result")).toHaveValue("A=one\nB=two")
})

test("converter writes JSON", async ({ page }) => {
  await openTool(page, "/convert")

  await page.locator("#convert-source").fill("PORT=3000")

  await expect(page.locator("#convert-result")).toHaveValue(/"PORT"/)
})
