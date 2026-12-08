import { expect, test } from "@playwright/test"
import type { Page } from "@playwright/test"
import { generateTestKey, mockGitHub } from "./support/keys"
import type { TestKey } from "./support/keys"

const USER = "octocat"
const HANDOVER_ENV = [
  "STRIPE_SECRET_KEY=e2e-value",
  "OPENAI_API_KEY=e2e-value",
  "PORT=3000",
].join("\n")

async function addRecipient(page: Page, tool: string) {
  await page.locator(`#${tool}-recipient`).fill(USER)
  await page.getByRole("button", { name: "Add", exact: true }).click()
  const list = page.getByRole("list", { name: "Recipients" })
  await expect(list).toContainText(USER)
}

async function fragmentOf(page: Page, selector: string): Promise<string> {
  const field = page.locator(selector)
  await expect(field).toHaveValue(/#v1\./)
  const link = await field.inputValue()
  return link.slice(link.indexOf("#"))
}

async function openAndDecrypt(page: Page, fragment: string, key: TestKey) {
  await page.goto(`/o${fragment}`)
  await expect(page.getByTestId("signature-status")).toContainText("Unsigned")
  await page.locator("#open-key").fill(key.privateKey)
  await page.getByRole("button", { name: "Decrypt here" }).click()
  await page.getByRole("button", { name: "Reveal" }).click()
  return page.locator("#open-plaintext")
}

test("share routes load with a privacy note", async ({ page }) => {
  for (const path of ["/send", "/o", "/request", "/handover"]) {
    await page.goto(path)
    await expect(page.getByRole("heading", { level: 1 })).toBeVisible()
    await expect(page.locator("#privacy-note")).toBeVisible()
  }
})

test("send encrypts an env that opens in another page", async ({
  context,
  page,
}) => {
  const key = generateTestKey()
  await mockGitHub(page, { [USER]: key })
  const source = "API_URL=https://api.example.test\nSESSION_SECRET=e2e-only"

  await page.goto("/send")
  await page.locator("#send-source").fill(source)
  await addRecipient(page, "send")
  await page.getByRole("button", { name: "Encrypt", exact: true }).click()
  const fragment = await fragmentOf(page, "#send-link")
  expect(fragment).not.toContain("e2e-only")

  const reader = await context.newPage()
  const plaintext = await openAndDecrypt(reader, fragment, key)
  await expect(plaintext).toHaveValue(source)
})

test("a request is filled in and the answers open", async ({
  context,
  page,
}) => {
  const key = generateTestKey()
  await mockGitHub(page, { [USER]: key })

  await page.goto("/request")
  await page.locator("#request-example").fill("DATABASE_URL=\nAPI_TOKEN=")
  await addRecipient(page, "request")
  await page.getByRole("button", { name: "Create request link" }).click()
  const requestField = page.locator("#request-link")
  await expect(requestField).toHaveValue(/#r1\./)
  const requestLink = await requestField.inputValue()
  const requestHash = requestLink.slice(requestLink.indexOf("#"))

  const teammate = await context.newPage()
  await teammate.goto(`/request${requestHash}`)
  await teammate.locator("#field-DATABASE_URL").fill("e2e-database")
  await teammate.locator("#field-API_TOKEN").fill("e2e-answer")
  await teammate.getByRole("button", { name: "Encrypt answers" }).click()
  const fragment = await fragmentOf(teammate, "#request-response")
  expect(fragment).not.toContain("e2e-answer")

  const reader = await context.newPage()
  const plaintext = await openAndDecrypt(reader, fragment, key)
  await expect(plaintext).toHaveValue(/DATABASE_URL=e2e-database/)
  await expect(plaintext).toHaveValue(/API_TOKEN=e2e-answer/)
})

test("handover builds a checklist and an encrypted link", async ({ page }) => {
  const key = generateTestKey()
  await mockGitHub(page, { [USER]: key })

  await page.goto("/handover")
  await page.locator("#handover-project").fill("Acme")
  await page.locator("#handover-source").fill(HANDOVER_ENV)

  const checklist = page.locator("#handover-checklist")
  await expect(checklist).toHaveValue(/Stripe/)
  await expect(checklist).toHaveValue(/OpenAI/)
  await expect(checklist).not.toHaveValue(/e2e-value/)

  await addRecipient(page, "handover")
  await page.getByRole("button", { name: "Encrypt for the client" }).click()
  await expect(page.locator("#handover-link")).toHaveValue(/#v1\./)
})
