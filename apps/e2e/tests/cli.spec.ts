import { expect, test } from "@playwright/test"

test("CLI page lists install commands and the command reference", async ({
  page,
}) => {
  await page.goto("/cli")

  await expect(page).toHaveTitle(/CLI/)
  await expect(page.getByRole("heading", { level: 1 })).toBeVisible()
  await expect(
    page.getByText("curl -fsSL https://envsift.damnlabs.com/install.sh | sh")
  ).toBeVisible()
  await expect(
    page.getByText("irm https://envsift.damnlabs.com/install.ps1 | iex")
  ).toBeVisible()
  await expect(page.getByText("npm i -g @envsift/cli")).toBeVisible()

  for (const anchor of [
    "cmd-exec",
    "cmd-agent-init",
    "cmd-scan",
    "cmd-report",
    "cmd-team-rotate-key",
  ]) {
    await expect(page.locator(`#${anchor}`)).toBeAttached()
  }

  await expect(page.getByText("ENVSIFT_TELEMETRY=0")).toBeVisible()
})
