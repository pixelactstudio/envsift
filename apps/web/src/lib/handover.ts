import { parseEnv } from "@envsift/core"
import secretRules from "@envsift/rules/secret-rules.json"

type SecretRule = {
  id: string
  provider: string
  pattern: string
  revokeUrl?: string
}

export type ProviderGroup = {
  provider: string
  variables: string[]
  revokeUrl?: string
}

const PUBLIC_PREFIX =
  /^(NEXT_PUBLIC_|VITE_|EXPO_PUBLIC_|PUBLIC_|REACT_APP_|NUXT_PUBLIC_|GATSBY_)/

/** Providers recognized from variable names (after public prefixes). */
const NAME_PROVIDERS: ReadonlyArray<[RegExp, string, string?]> = [
  [/^STRIPE_/, "Stripe", "https://dashboard.stripe.com/apikeys"],
  [/^(AWS_|S3_)/, "AWS", "https://console.aws.amazon.com/iam/"],
  [/^(GITHUB_|GH_)/, "GitHub", "https://github.com/settings/tokens"],
  [/^OPENAI_/, "OpenAI", "https://platform.openai.com/api-keys"],
  [/^ANTHROPIC_/, "Anthropic", "https://console.anthropic.com/settings/keys"],
  [/^SUPABASE_/, "Supabase"],
  [/^FIREBASE_/, "Firebase"],
  [/^(GOOGLE_|GCP_|GCLOUD_)/, "Google Cloud"],
  [/^SENDGRID_/, "SendGrid"],
  [/^RESEND_/, "Resend", "https://resend.com/api-keys"],
  [/^POSTMARK_/, "Postmark"],
  [/^MAILGUN_/, "Mailgun"],
  [/^TWILIO_/, "Twilio"],
  [/^SLACK_/, "Slack"],
  [/^DISCORD_/, "Discord"],
  [/^SENTRY_/, "Sentry"],
  [/^POSTHOG_/, "PostHog"],
  [/^VERCEL_/, "Vercel", "https://vercel.com/account/tokens"],
  [/^(CLOUDFLARE_|CF_)/, "Cloudflare", "https://dash.cloudflare.com/profile"],
  [/^CLERK_/, "Clerk"],
  [/^AUTH0_/, "Auth0"],
  [/^ALGOLIA_/, "Algolia"],
  [/^(UPSTASH_|REDIS_)/, "Redis"],
  [/^SHOPIFY_/, "Shopify"],
  [/^(DATABASE_|POSTGRES|PG|MYSQL|MONGO)/, "Database"],
]

const RULES = (secretRules.rules as SecretRule[]).flatMap((rule) => {
  try {
    return [{ ...rule, regex: new RegExp(rule.pattern) }]
  } catch {
    return []
  }
})

/** Groups variables by the provider they most likely belong to. */
export function detectProviders(source: string) {
  const groups = new Map<string, ProviderGroup>()
  const other: string[] = []
  const entries = new Map(
    parseEnv(source).entries.map((entry) => [entry.key, entry])
  )

  for (const { key, value } of entries.values()) {
    const name = key.replace(PUBLIC_PREFIX, "")
    const rule = RULES.find(({ regex }) => regex.test(value))
    const byName = NAME_PROVIDERS.find(([pattern]) => pattern.test(name))
    const provider = rule?.provider ?? byName?.[1]
    if (!provider) {
      other.push(key)
      continue
    }
    const group = groups.get(provider) ?? { provider, variables: [] }
    group.variables.push(key)
    group.revokeUrl ??= rule?.revokeUrl ?? byName?.[2]
    groups.set(provider, group)
  }

  return {
    providers: [...groups.values()].sort((a, b) =>
      a.provider.localeCompare(b.provider)
    ),
    other: other.sort(),
  }
}

function code(names: readonly string[]) {
  return names.map((name) => `\`${name}\``).join(", ")
}

/** A markdown checklist with variable names and providers, never values. */
export function buildHandoverChecklist({
  source,
  project,
  clients,
  date = new Date(),
}: {
  source: string
  project?: string
  clients: readonly string[]
  date?: Date
}) {
  const { providers, other } = detectProviders(source)
  const who = clients.length
    ? clients.map((client) => `@${client}`).join(", ")
    : "the new owner"
  const lines = [
    `# Handover checklist${project?.trim() ? `: ${project.trim()}` : ""}`,
    "",
    `Prepared ${date.toISOString().slice(0, 10)} for ${who}. Values are not listed here; they travel only in the encrypted EnvSift link.`,
    "",
    "## Before handover",
    "",
    `- [ ] Send the encrypted environment link to ${who}`,
    "- [ ] Confirm it opens with `envsift open` or on envsift.damnlabs.com/o",
    "- [ ] Agree on a handover date and who rotates which keys",
  ]

  for (const group of providers) {
    lines.push(
      "",
      `## ${group.provider}`,
      "",
      `- [ ] Transfer the ${group.provider} account or invite ${who}`,
      `- [ ] Rotate after handover: ${code(group.variables)}`
    )
    if (group.revokeUrl) lines.push(`- Revoke old keys: ${group.revokeUrl}`)
  }

  if (other.length) {
    lines.push(
      "",
      "## Other variables",
      "",
      `- [ ] Confirm who owns: ${code(other)}`
    )
  }

  lines.push(
    "",
    "## After handover",
    "",
    "- [ ] Remove your access from the accounts above",
    "- [ ] Delete local copies of the .env and the link",
    ""
  )
  return lines.join("\n")
}
