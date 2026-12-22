import { expect, test } from "@playwright/test"

test("home page lists every tool", async ({ page }) => {
  await page.goto("/")

  await expect(page).toHaveTitle(/EnvSift/)
  await expect(page.getByRole("heading", { level: 1 })).toBeVisible()
  for (const path of [
    "/compare",
    "/example",
    "/validator",
    "/merge",
    "/format",
    "/convert",
  ]) {
    await expect(page.locator(`a[href="${path}"]`).first()).toBeAttached()
  }
})

test("home page groups tools by job", async ({ page }) => {
  await page.goto("/")

  for (const title of ["Files", "Share", "Check", "CLI"]) {
    await expect(
      page.getByRole("heading", { level: 2, name: title, exact: true })
    ).toBeVisible()
  }
  await expect(page.locator('main a[href="/report"]').first()).toBeAttached()
  await expect(page.locator('main a[href="/cli"]').first()).toBeAttached()
  await expect(page.locator('main a[href="/o"]').first()).toBeAttached()
})
