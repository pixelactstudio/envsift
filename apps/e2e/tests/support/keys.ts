import {
  createHash,
  createPrivateKey,
  generateKeyPairSync,
  randomBytes,
} from "node:crypto"
import type { KeyObject } from "node:crypto"
import type { Page } from "@playwright/test"

export type TestKey = { publicKey: string; privateKey: string }

function sshString(value: Buffer | string): Buffer {
  const bytes = typeof value === "string" ? Buffer.from(value) : value
  const length = Buffer.alloc(4)
  length.writeUInt32BE(bytes.length)
  return Buffer.concat([length, bytes])
}

function uint32(value: number): Buffer {
  const bytes = Buffer.alloc(4)
  bytes.writeUInt32BE(value)
  return bytes
}

function wrap(text: string, width: number): string {
  const lines: string[] = []
  for (let index = 0; index < text.length; index += width) {
    lines.push(text.slice(index, index + width))
  }
  return lines.join("\n")
}

/** Generates an unencrypted OpenSSH ed25519 key pair for a test run. */
export function generateTestKey(comment = "e2e@envsift"): TestKey {
  return toTestKey(generateKeyPairSync("ed25519").privateKey, comment)
}

/**
 * The same key on every run, derived from `text`, so committed ciphertext
 * can be decrypted without committing a private key.
 */
export function testKeyFrom(text: string): TestKey {
  return testKeyFromSeed(createHash("sha256").update(text).digest())
}

/** The ed25519 key with these 32 secret bytes. */
export function testKeyFromSeed(seed: Buffer): TestKey {
  const prefix = Buffer.from("302e020100300506032b657004220420", "hex")
  const privateKey = createPrivateKey({
    key: Buffer.concat([prefix, seed]),
    format: "der",
    type: "pkcs8",
  })
  return toTestKey(privateKey, "e2e@envsift")
}

function toTestKey(privateKey: KeyObject, comment: string): TestKey {
  const jwk = privateKey.export({ format: "jwk" })
  const pub = Buffer.from(jwk.x ?? "", "base64url")
  const seed = Buffer.from(jwk.d ?? "", "base64url")
  const wire = Buffer.concat([sshString("ssh-ed25519"), sshString(pub)])
  const check = randomBytes(4).readUInt32BE()

  const parts = [
    uint32(check),
    uint32(check),
    sshString("ssh-ed25519"),
    sshString(pub),
    sshString(Buffer.concat([seed, pub])),
    sshString(comment),
  ]
  let length = parts.reduce((total, part) => total + part.length, 0)
  for (let pad = 1; length % 8 !== 0; pad++, length++) {
    parts.push(Buffer.from([pad]))
  }

  const body = Buffer.concat([
    Buffer.from("openssh-key-v1\0"),
    sshString("none"),
    sshString("none"),
    sshString(""),
    uint32(1),
    sshString(wire),
    sshString(Buffer.concat(parts)),
  ])

  return {
    publicKey: `ssh-ed25519 ${wire.toString("base64")}`,
    privateKey: [
      "-----BEGIN OPENSSH PRIVATE KEY-----", // gitleaks:allow
      wrap(body.toString("base64"), 70),
      "-----END OPENSSH PRIVATE KEY-----",
      "",
    ].join("\n"),
  }
}

/** Serves GitHub's public key and gist endpoints for the given users. */
export async function mockGitHub(
  page: Page,
  users: Record<string, TestKey>
): Promise<void> {
  await page.route("https://api.github.com/**", async (route) => {
    const { pathname } = new URL(route.request().url())
    const [, section, user, resource] = pathname.split("/")
    const key = section === "users" && user ? users[user] : undefined
    if (!key) {
      await route.fulfill({ status: 404, json: { message: "Not Found" } })
    } else if (resource === "keys") {
      await route.fulfill({ json: [{ id: 1, key: key.publicKey }] })
    } else {
      await route.fulfill({ json: [] })
    }
  })
  await page.route("https://github.com/**", (route) => route.abort())
}
