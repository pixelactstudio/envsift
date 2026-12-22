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

test("the old validator address opens the validator", async ({ page }) => {
  await openTool(page, "/validator")
  await expect(page).toHaveURL(/\/score$/)

  await page.locator("#score-env").fill("VALID=yes\nnot valid")

  await expect(
    page.getByText("Line 2 is not a valid KEY=value assignment")
  ).toBeVisible()
})

test("compare narrows a long list by name", async ({ page }) => {
  await openTool(page, "/compare")
  await page.locator("#compare-1").fill("DATABASE_URL=a\nRESEND_API_KEY=b")
  await page.locator("#compare-2").fill("PORT=3000")

  await page.getByRole("searchbox").fill("resend")

  const rows = page.getByRole("cell", { name: "DATABASE_URL", exact: true })
  await expect(rows).toHaveCount(0)
  await expect(
    page.getByRole("cell", { name: "RESEND_API_KEY", exact: true })
  ).toBeVisible()
})

test("merge combines two files", async ({ page }) => {
  await openTool(page, "/merge")

  await page.locator("#merge-left").fill("# mine\nA=1")
  await page.locator("#merge-right").fill("B=2")

  await expect(page.locator("#merge-output")).toHaveValue("# mine\nA=1\n\nB=2")
  await page.getByLabel("Result").selectOption("sorted")
  await expect(page.locator("#merge-output")).toHaveValue("A=1\nB=2")
})

test("formatter keeps the order until asked to sort", async ({ page }) => {
  await openTool(page, "/format")

  await page.locator("#format-source").fill("B=two # second\nA=one")

  const result = page.locator("#format-result")
  await expect(result).toHaveValue("B=two # second\nA=one")
  await page.getByLabel("Variable order").selectOption("sorted")
  await expect(result).toHaveValue("A=one\nB=two # second")
})

test("converter writes JSON", async ({ page }) => {
  await openTool(page, "/convert")

  await page.locator("#convert-source").fill("PORT=3000")

  await expect(page.locator("#convert-result")).toHaveValue(/"PORT"/)
})
