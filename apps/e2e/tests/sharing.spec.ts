import { readFileSync } from "node:fs"

import { expect, test } from "@playwright/test"
import type { Page } from "@playwright/test"
import {
  generateTestKey,
  mockGitHub,
  testKeyFrom,
  testKeyFromSeed,
} from "./support/keys"
import type { TestKey } from "./support/keys"

const USER = "octocat"
// Made like the removed handover page made links: age to an ssh-ed25519 key.
const OLD_LINK = readFileSync(
  new URL("../fixtures/handover-link.txt", import.meta.url),
  "utf8"
).trim()

/** Links that the command line opens, too. */
const SHARED = JSON.parse(
  readFileSync(
    new URL("../../../fixtures/crypto/links.json", import.meta.url),
    "utf8"
  )
) as {
  seed: number
  text: string
  links: { link: string; expires?: number; note?: string }[]
}

async function addRecipient(page: Page, tool: string) {
  await page.locator(`#${tool}-recipient`).fill(USER)
  await page.getByRole("button", { name: "Add", exact: true }).click()
  const list = page.getByRole("list", { name: "Recipients" })
  await expect(list).toContainText(USER)
}

async function fragmentOf(page: Page, selector: string): Promise<string> {
  const field = page.locator(selector)
  await expect(field).toHaveValue(/#v2\./)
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
  for (const path of ["/send", "/o", "/request"]) {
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

test("send passes on the chosen variables with a note and an end date", async ({
  context,
  page,
}) => {
  const key = generateTestKey()
  await mockGitHub(page, { [USER]: key })

  await page.goto("/send")
  await page
    .locator("#send-source")
    .fill(
      "# staging\nAPI_URL=https://api.example.test\nSESSION_SECRET=e2e-only"
    )
  await addRecipient(page, "send")
  await page.getByRole("checkbox", { name: "SESSION_SECRET" }).uncheck()
  await page.locator("#send-lifetime").selectOption({ label: "1 day" })
  await page.locator("#send-note").fill("For the staging box")
  await page.getByRole("button", { name: "Encrypt", exact: true }).click()
  const fragment = await fragmentOf(page, "#send-link")
  // A raw age file has no room for a note or an end date.
  await expect(
    page.getByRole("button", { name: "Download .age" })
  ).toHaveCount(0)

  const reader = await context.newPage()
  const plaintext = await openAndDecrypt(reader, fragment, key)
  await expect(plaintext).toHaveValue("API_URL=https://api.example.test\n")
  await expect(reader.getByText("For the staging box")).toBeVisible()
  await expect(reader.getByText("EnvSift stops showing this on")).toBeVisible()
})

test("send refuses a key without quotes", async ({ context, page }) => {
  const key = generateTestKey()
  await mockGitHub(page, { [USER]: key })
  // Joined here, so that no key stands in the file, not even a made-up one.
  const block = [
    ["-----BEGIN", "PRIVATE KEY-----"].join(" "),
    "dGFpbA==",
    ["-----END", "PRIVATE KEY-----"].join(" "),
  ].join("\n")

  await page.goto("/send")
  await page
    .locator("#send-source")
    .fill(`API_URL=https://api.example.test\nTLS_KEY=${block}`)
  await addRecipient(page, "send")
  const encrypt = page.getByRole("button", { name: "Encrypt", exact: true })
  await expect(
    page.getByRole("alert").filter({ hasText: "TLS_KEY on line 2" })
  ).toBeVisible()
  await expect(encrypt).toBeDisabled()

  await page.getByRole("checkbox", { name: "TLS_KEY" }).uncheck()
  await encrypt.click()
  const fragment = await fragmentOf(page, "#send-link")
  const reader = await context.newPage()
  const plaintext = await openAndDecrypt(reader, fragment, key)
  await expect(plaintext).toHaveValue("API_URL=https://api.example.test\n")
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

test("a link made with the removed handover page still opens", async ({
  page,
}) => {
  const fragment = OLD_LINK.slice(OLD_LINK.indexOf("#"))
  const key = testKeyFrom("envsift e2e old share link")

  const plaintext = await openAndDecrypt(page, fragment, key)
  await expect(plaintext).toHaveValue(
    'API_URL=https://api.example.test\nGREETING="hello from an old link"'
  )
})

test("shows the note of a link and refuses one that expired", async ({
  page,
}) => {
  const key = testKeyFromSeed(Buffer.alloc(32, SHARED.seed))
  const fragment = (link: string) => link.slice(link.indexOf("#"))
  const noted = SHARED.links.find(({ note }) => note !== undefined)
  const expired = SHARED.links.find(
    ({ expires }) => expires !== undefined && expires * 1000 < Date.now()
  )

  const plaintext = await openAndDecrypt(page, fragment(noted?.link ?? ""), key)
  await expect(plaintext).toHaveValue(SHARED.text)
  await expect(page.getByText(noted?.note ?? "missing")).toBeVisible()

  const reader = await page.context().newPage()
  await reader.goto(`/o${fragment(expired?.link ?? "")}`)
  await reader.locator("#open-key").fill(key.privateKey)
  await reader.getByRole("button", { name: "Decrypt here" }).click()
  await expect(reader.getByRole("alert")).toContainText("2001-09-09")
  await expect(reader.locator("#open-plaintext")).toHaveCount(0)
})

test("an old link can also be pasted", async ({ page }) => {
  await page.goto("/o")
  await page.waitForLoadState("networkidle")

  await page.locator("#open-source").fill(OLD_LINK)
  await page.getByRole("button", { name: "Open", exact: true }).click()

  await expect(page.getByText("an .env file (2 variables)")).toBeVisible()
})

test("the removed handover page leads to send", async ({ page }) => {
  await page.goto("/handover")

  await expect(page).toHaveURL(/\/send$/)
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(
    "Send an encrypted .env"
  )
})
