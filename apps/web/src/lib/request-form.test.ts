import { expect, it } from "vite-plus/test"

import { answersToEnv, requestFieldsFromExample } from "./request-form"

it("turns an .env.example into form fields with help text", () => {
  const fields = requestFieldsFromExample(
    [
      "# Stripe dashboard > Developers > API keys",
      "STRIPE_SECRET_KEY=",
      "",
      "# optional",
      "PORT=3000",
      "NEXT_PUBLIC_SITE_URL=https://example.com",
      "export DATABASE_URL=",
    ].join("\n")
  )

  expect(fields).toEqual([
    {
      name: "STRIPE_SECRET_KEY",
      help: "Stripe dashboard > Developers > API keys",
      secret: true,
      required: true,
    },
    { name: "PORT", help: "Example: 3000", secret: false, required: false },
    {
      name: "NEXT_PUBLIC_SITE_URL",
      help: "Public URL of the site for Next.js client code. Example: https://example.com",
      secret: false,
      required: true,
    },
    {
      name: "DATABASE_URL",
      help: "Connection string for the primary database.",
      secret: true,
      required: true,
    },
  ])
})

it("never shows example values of secret-looking variables", () => {
  const [field] = requestFieldsFromExample("API_TOKEN=placeholder-token")

  expect(field.secret).toBe(true)
  expect(field.help).toBeUndefined()
})

it("serializes answers and reports missing required fields", () => {
  const fields = requestFieldsFromExample("A_TOKEN=\n# optional\nB=\nC=")

  expect(answersToEnv(fields, { A_TOKEN: "x y" })).toEqual({
    env: 'A_TOKEN="x y"',
    count: 1,
    missing: ["C"],
  })
})
