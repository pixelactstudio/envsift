import { expect, it } from "vite-plus/test"

import { buildHandoverChecklist, detectProviders } from "./handover"

// Built at runtime so secret scanners do not flag the fake keys.
const live = (suffix: string) => ["sk", "live", suffix].join("_")
const SOURCE = [
  `STRIPE_SECRET_KEY=${live("0123456789abcdefghijkl")}`,
  `PAYMENT_KEY=${live("abcdefghijklmnop0123")}`,
  "NEXT_PUBLIC_POSTHOG_KEY=phc_example",
  "OPENAI_API_KEY=sk-test",
  "DATABASE_URL=postgres://user:pass@db/app",
  "FEATURE_FLAG=true",
].join("\n")

it("groups variables by provider from names and key formats", () => {
  const { providers, other } = detectProviders(SOURCE)

  expect(providers.map(({ provider }) => provider)).toEqual([
    "Database",
    "OpenAI",
    "PostHog",
    "Stripe",
  ])
  expect(providers.find(({ provider }) => provider === "Stripe")).toEqual({
    provider: "Stripe",
    variables: ["STRIPE_SECRET_KEY", "PAYMENT_KEY"],
    revokeUrl: "https://dashboard.stripe.com/apikeys",
  })
  expect(other).toEqual(["FEATURE_FLAG"])
})

it("builds a markdown checklist with names only", () => {
  const checklist = buildHandoverChecklist({
    source: SOURCE,
    project: "Acme",
    clients: ["octocat"],
    date: new Date("2026-03-04T00:00:00Z"),
  })

  expect(checklist).toContain("# Handover checklist: Acme")
  expect(checklist).toContain("Prepared 2026-03-04 for @octocat.")
  expect(checklist).toContain("## Stripe")
  expect(checklist).toContain(
    "- [ ] Rotate after handover: `STRIPE_SECRET_KEY`, `PAYMENT_KEY`"
  )
  expect(checklist).toContain("- [ ] Confirm who owns: `FEATURE_FLAG`")
  expect(checklist).not.toContain(live(""))
  expect(checklist).not.toContain("postgres://")
})
