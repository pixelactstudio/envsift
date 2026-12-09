import { generateIdentity, identityToRecipient } from "age-encryption"
import { describe, expect, it, vi } from "vite-plus/test"

import {
  lookupGitHubUser,
  normalizeGitHubUsername,
  recipientsFromGitHubKeys,
} from "./github"
import { generateEd25519Key } from "./testing"

function json(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  })
}

describe("GitHub usernames", () => {
  it("normalizes handles and profile URLs", () => {
    expect(normalizeGitHubUsername("@octocat")).toBe("octocat")
    expect(normalizeGitHubUsername(" https://github.com/Octo-Cat/ ")).toBe(
      "Octo-Cat"
    )
  })

  it("rejects invalid usernames", () => {
    const inputs = ["", "-octocat", "octo--cat", "octo cat", "a".repeat(40)]
    for (const input of inputs) {
      expect(() => normalizeGitHubUsername(input)).toThrow(/GitHub username/)
    }
  })
})

describe("GitHub key lookup", () => {
  it("returns supported keys and skips the rest", () => {
    const { publicLine } = generateEd25519Key()
    const { recipients, skipped } = recipientsFromGitHubKeys([
      { id: 1, key: publicLine },
      { id: 2, key: "ecdsa-sha2-nistp256 AAAAE2VjZHNh" },
      { id: 3 },
    ])

    expect(recipients).toHaveLength(1)
    expect(skipped.map(({ type }) => type)).toEqual([
      "ecdsa-sha2-nistp256",
      "unknown",
    ])
  })

  it("fetches keys and envsift.pub gist identities", async () => {
    const { publicLine } = generateEd25519Key()
    const age = await identityToRecipient(await generateIdentity())
    const rawUrl = "https://gist.githubusercontent.com/o/1/envsift.pub"
    const fetch = vi.fn(async (input: string | URL | Request) => {
      const url = String(input)
      if (url.endsWith("/users/octocat/keys")) {
        return json([{ id: 1, key: publicLine }])
      }
      if (url.includes("/users/octocat/gists")) {
        return json([{ files: { "envsift.pub": { raw_url: rawUrl } } }])
      }
      if (url === rawUrl) return new Response(`# envsift identity\n${age}\n`)
      return json({ message: "Not Found" }, 404)
    })

    const user = await lookupGitHubUser("@octocat", { fetch })

    expect(user.user).toBe("octocat")
    expect(user.avatarUrl).toBe("https://github.com/octocat.png?size=80")
    expect(user.recipients.map(({ kind }) => kind)).toEqual(["ssh", "age"])
    expect(fetch).toHaveBeenCalledWith(
      "https://api.github.com/users/octocat/keys",
      expect.objectContaining({
        headers: { Accept: "application/vnd.github+json" },
      })
    )
  })

  it("sends a token when one is given", async () => {
    const fetch = vi.fn(async () => json([]))

    await lookupGitHubUser("octocat", {
      fetch,
      token: "test-token",
      includeGist: false,
    })

    expect(fetch).toHaveBeenCalledWith(
      "https://api.github.com/users/octocat/keys",
      expect.objectContaining({
        headers: {
          Accept: "application/vnd.github+json",
          Authorization: "Bearer test-token",
        },
      })
    )
  })

  it.each([
    [404, "github_not_found"],
    [403, "github_rate_limited"],
    [500, "github_failed"],
  ])("maps status %i to %s", async (status, code) => {
    const fetch = vi.fn(async () => json({}, status))

    await expect(
      lookupGitHubUser("octocat", { fetch, includeGist: false })
    ).rejects.toMatchObject({ code })
  })

  it("keeps SSH keys when the gist lookup fails", async () => {
    const { publicLine } = generateEd25519Key()
    const fetch = vi.fn(async (input: string | URL | Request) =>
      String(input).endsWith("/keys")
        ? json([{ id: 1, key: publicLine }])
        : json({}, 500)
    )

    const user = await lookupGitHubUser("octocat", { fetch })

    expect(user.recipients).toHaveLength(1)
    expect(user.skipped).toEqual([
      { type: "age", reason: "The gist lookup failed." },
    ])
  })
})
