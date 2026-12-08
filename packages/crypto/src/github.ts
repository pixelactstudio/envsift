import { EnvsiftCryptoError } from "./errors"
import { isAgeRecipient, parseRecipient } from "./keys"
import type { Recipient } from "./keys"

export const GITHUB_API = "https://api.github.com"
export const IDENTITY_GIST_FILE = "envsift.pub"

export type SkippedKey = { type: string; reason: string }

export type GitHubUser = {
  user: string
  avatarUrl: string
  recipients: Recipient[]
  skipped: SkippedKey[]
}

export type GitHubLookupOptions = {
  fetch?: typeof fetch
  token?: string
  signal?: AbortSignal
  /** Also look for age recipients in a public `envsift.pub` gist. */
  includeGist?: boolean
}

type GistSummary =
  | { files?: Partial<Record<string, { raw_url?: string }>> }
  | undefined

const USERNAME = /^[A-Za-z0-9](?:[A-Za-z0-9]|-(?=[A-Za-z0-9])){0,38}$/

/** Normalizes `@octocat` or a profile URL to `octocat`, or throws. */
export function normalizeGitHubUsername(input: string) {
  const value = input
    .trim()
    .replace(/^https?:\/\/github\.com\//i, "")
    .replace(/^@/, "")
    .replace(/\/+$/, "")
  if (!USERNAME.test(value)) {
    throw new EnvsiftCryptoError(
      "invalid_username",
      "Enter a GitHub username like octocat."
    )
  }
  return value
}

export function githubAvatarUrl(user: string, size = 80) {
  return `https://github.com/${encodeURIComponent(user)}.png?size=${size}`
}

async function getJson(url: string, options: GitHubLookupOptions) {
  const fetcher = options.fetch ?? globalThis.fetch
  let response: Response
  try {
    response = await fetcher(url, {
      headers: {
        Accept: "application/vnd.github+json",
        ...(options.token ? { Authorization: `Bearer ${options.token}` } : {}),
      },
      signal: options.signal,
    })
  } catch {
    throw new EnvsiftCryptoError(
      "github_failed",
      "GitHub could not be reached. Check your connection and try again."
    )
  }
  if (response.status === 404) {
    throw new EnvsiftCryptoError(
      "github_not_found",
      "That GitHub user does not exist."
    )
  }
  if (response.status === 403 || response.status === 429) {
    throw new EnvsiftCryptoError(
      "github_rate_limited",
      "GitHub's rate limit was reached. Wait a few minutes and try again."
    )
  }
  if (!response.ok) {
    throw new EnvsiftCryptoError(
      "github_failed",
      `GitHub answered with status ${response.status}.`
    )
  }
  return (await response.json()) as unknown
}

/** Turns GitHub's `/users/<user>/keys` response into recipients. */
export function recipientsFromGitHubKeys(payload: unknown) {
  const recipients: Recipient[] = []
  const skipped: SkippedKey[] = []
  const items = Array.isArray(payload) ? payload : []
  for (const item of items) {
    const line =
      item && typeof item === "object" && "key" in item
        ? String((item as { key: unknown }).key)
        : ""
    const type = line.trim().split(/\s+/)[0] || "unknown"
    try {
      recipients.push(parseRecipient(line))
    } catch (error) {
      skipped.push({
        type,
        reason: error instanceof Error ? error.message : "Unsupported key.",
      })
    }
  }
  return { recipients, skipped }
}

/** Extracts `age1...` recipients from an `envsift.pub` file. */
export function recipientsFromIdentityFile(text: string): Recipient[] {
  return text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => isAgeRecipient(line))
    .map((line) => parseRecipient(line))
}

async function gistRecipients(user: string, options: GitHubLookupOptions) {
  const gists = await getJson(
    `${GITHUB_API}/users/${encodeURIComponent(user)}/gists?per_page=100`,
    options
  )
  if (!Array.isArray(gists)) return []
  for (const gist of gists as GistSummary[]) {
    const rawUrl = gist?.files?.[IDENTITY_GIST_FILE]?.raw_url
    if (!rawUrl || !rawUrl.startsWith("https://gist.githubusercontent.com/")) {
      continue
    }
    const fetcher = options.fetch ?? globalThis.fetch
    const response = await fetcher(rawUrl, { signal: options.signal })
    if (!response.ok) continue
    return recipientsFromIdentityFile(await response.text())
  }
  return []
}

/**
 * Looks up a GitHub user's public SSH keys (and optionally envsift age
 * identities). Unsupported key types are returned in `skipped`.
 */
export async function lookupGitHubUser(
  input: string,
  options: GitHubLookupOptions = {}
): Promise<GitHubUser> {
  const user = normalizeGitHubUsername(input)
  const keys = await getJson(
    `${GITHUB_API}/users/${encodeURIComponent(user)}/keys`,
    options
  )
  const { recipients, skipped } = recipientsFromGitHubKeys(keys)
  if (options.includeGist !== false) {
    try {
      recipients.push(...(await gistRecipients(user, options)))
    } catch {
      skipped.push({ type: "age", reason: "The gist lookup failed." })
    }
  }
  return { user, avatarUrl: githubAvatarUrl(user), recipients, skipped }
}
