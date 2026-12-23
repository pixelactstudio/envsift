/**
 * Every page on a desktop and a phone: one title, the canonical URL, no
 * script errors and no sideways scrolling. CI uploads the screenshots, so
 * layout can be reviewed without a local build.
 */
import { readFileSync } from "node:fs"
import { fileURLToPath } from "node:url"

import { expect, test } from "@playwright/test"
import type { Page } from "@playwright/test"

const SITE_URL = "https://envsift.damnlabs.com"
const SCREENSHOTS = fileURLToPath(new URL("../screenshots/", import.meta.url))
const SAMPLE_REPORT = new URL(
  "../../../fixtures/reports/sample.json",
  import.meta.url
)
// The single file the CLI embeds, built before the website.
const STANDALONE_REPORT = new URL(
  "../../../packages/report-ui/dist/report.html",
  import.meta.url
)
const OLD_LINK = readFileSync(
  new URL("../fixtures/handover-link.txt", import.meta.url),
  "utf8"
).trim()
// Cloudflare Pages serves this file for every unknown path with status 404.
const NOT_FOUND_PAGE = new URL(
  "../../web/dist/client/404.html",
  import.meta.url
)

const PAGES = [
  "/",
  "/compare",
  "/example",
  "/merge",
  "/format",
  "/convert",
  "/score",
  "/why",
  "/send",
  "/request",
  "/o",
  "/report",
  "/agents",
  "/cli",
  "/guides",
  "/guides/compare-env-and-env-example",
  "/guides/validate-env-before-deployment",
  "/guides/format-dotenv-node-docker-shell",
  "/guides/prevent-environment-configuration-drift",
  "/guides/why-is-my-env-var-undefined",
  "/privacy",
]

const DEVICES = [
  { device: "desktop", viewport: { width: 1280, height: 800 }, touch: false },
  { device: "phone", viewport: { width: 390, height: 844 }, touch: true },
]
const TABLET = { width: 820, height: 1180 }

/** Saves a screenshot for review, then fails on sideways scrolling. */
async function shoot(page: Page, name: string, fullPage = true) {
  await page.screenshot({
    path: `${SCREENSHOTS}${name}.png`,
    animations: "disabled",
    fullPage,
  })
  const overflow = await page.evaluate(
    () =>
      document.documentElement.scrollWidth -
      document.documentElement.clientWidth
  )
  expect(overflow, `${name} scrolls sideways`).toBeLessThanOrEqual(0)
}

async function shootTabs(page: Page, name: string) {
  const tabs = await page.getByRole("tab").all()
  expect(tabs.length).toBeGreaterThan(3)
  for (const [index, tab] of tabs.entries()) {
    await tab.click()
    await shoot(page, `${name}-tab${index + 1}`)
  }
}

async function openSample(page: Page) {
  await page.goto("/report")
  await page.waitForLoadState("networkidle")
  await page.getByRole("button", { name: "Try a sample report" }).click()
  await expect(
    page.getByRole("heading", { level: 1, name: "acme-shop" })
  ).toBeVisible()
}

/** Serves the standalone report with data added like `envsift report` does. */
async function openStandalone(page: Page, report: unknown) {
  const html = readFileSync(STANDALONE_REPORT, "utf8")
  const at = html.lastIndexOf("</body>")
  const data = JSON.stringify(report).replaceAll("<", "\\u003c")
  const element = `<script type="application/json" id="envsift-report">${data}</script>`
  await page.route("http://report.test/", (route) =>
    route.fulfill({
      contentType: "text/html; charset=utf-8",
      body: html.slice(0, at) + element + html.slice(at),
    })
  )
  await page.goto("http://report.test/")
}

/** The sample grown to 400 variables and 200 findings with long names. */
function largeReport() {
  const sample = JSON.parse(readFileSync(SAMPLE_REPORT, "utf8"))
  const file = "apps/marketing-website/.env.production.local"
  const severities = ["critical", "high", "medium", "low", "info"]
  const kinds = ["unused", "weak-value", "duplicate-key", "invalid-line"]
  const name = (index: number) =>
    `NEXT_PUBLIC_CHECKOUT_EXPERIMENT_ROLLOUT_PERCENTAGE_${index}`
  return {
    ...sample,
    trace: undefined,
    machine: undefined,
    envFiles: [
      ...sample.envFiles,
      {
        path: file,
        environment: "production",
        variables: 400,
        gitignored: true,
        tracked: false,
      },
    ],
    variables: Array.from({ length: 400 }, (_, index) => ({
      name: name(index),
      perFile: { [file]: { present: true, line: index + 1 } },
      usages: [],
      public: true,
      secretLike: index % 3 === 0,
    })),
    findings: Array.from({ length: 200 }, (_, index) => ({
      id: `finding:${index}`,
      severity: severities[index % severities.length],
      kind: kinds[Math.floor(index / severities.length) % kinds.length],
      title: `${name(index)} needs attention`,
      detail: "A longer explanation that has to wrap inside its card.",
      variable: name(index),
      file,
      line: index + 1,
    })),
  }
}

test("privacy page discloses Cloudflare Web Analytics", async ({ request }) => {
  const html = await (await request.get("/privacy")).text()
  expect(html).toContain("Cloudflare Web Analytics")
})

test("sitemap does not list /404", async ({ request }) => {
  const xml = await (await request.get("/sitemap.xml")).text()
  expect(xml).not.toContain("/404")
})

test("every internal link leads to a page", async ({ request }) => {
  const targets = new Set<string>()
  for (const path of PAGES) {
    const html = await (await request.get(path)).text()
    for (const match of html.matchAll(/<a\s[^>]*?href="(\/[^"#?]*)/g)) {
      targets.add(match[1]!)
    }
  }
  expect(targets.size).toBeGreaterThan(10)

  for (const target of targets) {
    // A redirect means the link points at an old address.
    const response = await request.get(target, { maxRedirects: 0 })
    expect(response.status(), target).toBe(200)
  }
})

for (const { device, viewport, touch } of DEVICES) {
  test.describe(device, () => {
    test.use({ viewport, hasTouch: touch })

    for (const path of PAGES) {
      test(`${path} has one title and fits`, async ({ page }) => {
        const errors: Error[] = []
        page.on("pageerror", (error) => errors.push(error))

        const response = await page.goto(path)
        expect(response?.status()).toBe(200)
        await page.waitForLoadState("networkidle")

        await expect(page.getByRole("heading", { level: 1 })).toHaveCount(1)
        await expect(page.locator('link[rel="canonical"]')).toHaveAttribute(
          "href",
          new URL(path, SITE_URL).href
        )
        const slug = path.slice(1).replaceAll("/", "-") || "home"
        await shoot(page, `${slug}-${device}`)
        expect(errors).toEqual([])
      })
    }

    test("the not found page fits", async ({ page }) => {
      await page.goto("/404")

      await expect(page.getByRole("heading", { level: 1 })).toHaveText(
        "Page not found"
      )
      await shoot(page, `404-${device}`)
    })

    for (const unknownPath of ["/no-such-page", "/no/such/page"]) {
      test(`${unknownPath} shows the not found page`, async ({ page }) => {
        const pageErrors: Error[] = []
        const consoleErrors: string[] = []
        page.on("pageerror", (error) => pageErrors.push(error))
        page.on("console", (msg) => {
          // Chrome logs the 404 of the page itself as an error.
          const isOwn404 =
            msg.text().startsWith("Failed to load resource") &&
            msg.location().url.endsWith(unknownPath)
          if (msg.type() === "error" && !isOwn404)
            consoleErrors.push(msg.text())
        })

        // Simulate Cloudflare Pages serving 404.html for unknown paths.
        const notFoundHtml = readFileSync(NOT_FOUND_PAGE, "utf8")
        await page.route(`**${unknownPath}`, (route) =>
          route.fulfill({
            status: 404,
            contentType: "text/html; charset=utf-8",
            body: notFoundHtml,
          })
        )

        const response = await page.goto(unknownPath)
        expect(response?.status()).toBe(404)
        await page.waitForLoadState("networkidle")

        await expect(page.getByRole("heading", { level: 1 })).toHaveText(
          "Page not found"
        )
        await expect(page).toHaveTitle("Page not found | EnvSift")
        await expect(
          page.getByRole("link", { name: "Back to tools" })
        ).toHaveAttribute("href", "/")
        expect(pageErrors).toEqual([])
        expect(consoleErrors).toEqual([])
      })
    }

    test("an opened link fits", async ({ page }) => {
      await page.goto(`/o${OLD_LINK.slice(OLD_LINK.indexOf("#"))}`)

      await expect(page.getByTestId("signature-status")).toContainText(
        "Unsigned"
      )
      await shoot(page, `o-link-${device}`)
    })

    test("every section of the sample report fits", async ({ page }) => {
      await openSample(page)

      await shootTabs(page, `report-sample-${device}`)
    })

    test("every section of a version 1 report fits", async ({ page }) => {
      await page.goto("/report")
      await page.waitForLoadState("networkidle")
      await page
        .locator('input[type="file"]')
        .setInputFiles(fileURLToPath(SAMPLE_REPORT))
      await expect(
        page.getByRole("heading", { level: 1, name: "acme-shop" })
      ).toBeVisible()

      await shootTabs(page, `report-v1-${device}`)
    })

    test("the standalone report holds a large project", async ({ page }) => {
      const errors: Error[] = []
      page.on("pageerror", (error) => errors.push(error))
      await openStandalone(page, largeReport())
      await shoot(page, `standalone-large-overview-${device}`, false)

      await page.getByRole("tab", { name: /^Variables/ }).click()
      await expect(page.getByText("Showing 400 of 400 variables")).toBeVisible()
      await shoot(page, `standalone-large-variables-${device}`, false)

      await page.getByRole("tab", { name: /^Findings/ }).click()
      await expect(page.getByText("Showing 200 of 200 findings")).toBeVisible()
      await shoot(page, `standalone-large-findings-${device}`, false)

      await page.getByRole("tab", { name: /^Files/ }).click()
      await expect(page.getByText("Showing 400 of 400 variables")).toBeVisible()
      await shoot(page, `standalone-large-files-${device}`, false)
      expect(errors).toEqual([])
    })
  })
}

// Pages with pictures of the terminal app, at every size and in both themes.
const PICTURED = [
  { path: "/", pictures: 1 },
  { path: "/cli", pictures: 5 },
]
const SIZES = [...DEVICES, { device: "tablet", viewport: TABLET }]

for (const { path, pictures } of PICTURED) {
  for (const theme of ["dark", "light"]) {
    for (const { device, viewport } of SIZES) {
      test(`${path} shows its pictures in ${theme} on a ${device}`, async ({
        page,
      }) => {
        await page.setViewportSize(viewport)
        await page.addInitScript(
          (value) => window.localStorage.setItem("envsift-theme", value),
          theme
        )
        await page.goto(path)
        await page.waitForLoadState("networkidle")

        const shown = page.locator(`img[src$="-${theme}.webp"]`)
        await expect(shown).toHaveCount(pictures)
        // They load when they come into view.
        for (const picture of await shown.all()) {
          await picture.scrollIntoViewIfNeeded()
          await expect(picture).toBeVisible()
          await expect(picture).toHaveJSProperty("complete", true)
          await expect(picture).not.toHaveJSProperty("naturalWidth", 0)
        }
        const slug = path.slice(1) || "home"
        await shoot(page, `${slug}-pictures-${device}-${theme}`)
      })
    }
  }
}

test.describe("light theme", () => {
  test.use({ viewport: { width: 1280, height: 800 } })

  for (const path of ["/", "/agents", "/compare", "/send", "/cli"]) {
    test(`${path} in light`, async ({ page }) => {
      await page.addInitScript(() =>
        window.localStorage.setItem("envsift-theme", "light")
      )
      await page.goto(path)
      await page.waitForLoadState("networkidle")

      await expect(page.locator("html")).toHaveClass(/light/)
      const slug = path.slice(1) || "home"
      await shoot(page, `${slug}-light`)
    })
  }

  test("the sample report in light", async ({ page }) => {
    await page.addInitScript(() =>
      window.localStorage.setItem("envsift-theme", "light")
    )
    await openSample(page)

    await shootTabs(page, "report-sample-light")
  })

  test("the standalone report prints every section", async ({ page }) => {
    await openStandalone(page, JSON.parse(readFileSync(SAMPLE_REPORT, "utf8")))
    await page.evaluate(() => window.dispatchEvent(new Event("beforeprint")))
    await page.emulateMedia({ media: "print" })

    for (const title of ["Overview", "Variables", "Findings", "Files"]) {
      await expect(
        page.getByRole("heading", { level: 2, name: title, exact: true })
      ).not.toHaveCount(0)
    }
    await shoot(page, "standalone-print")
  })
})
