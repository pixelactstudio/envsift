import { armor, generateIdentity, identityToRecipient } from "age-encryption"
import { describe, expect, it } from "vite-plus/test"

import {
  AGE_MAGIC,
  decryptText,
  encryptText,
  parseIdentity,
  toAgeBinary,
} from "./age"
import { startsWithBytes } from "./bytes"
import { parseRecipient } from "./keys"
import { isEncryptedPrivateKey, parseSshPrivateKey } from "./private-keys"
import {
  encodeOpenSshPrivateKey,
  generateEd25519Key,
  generateRsaKey,
} from "./testing"

const ENV = 'DATABASE_URL="postgres://u:p@db/app"\nAPI_KEY=abc123\n# done\n'

function headerOf(file: Uint8Array) {
  const text = new TextDecoder("latin1").decode(file)
  return text.slice(0, text.indexOf("\n--- "))
}

describe("age encryption", () => {
  it("round trips through an ssh-ed25519 recipient", async () => {
    const { key, publicLine } = generateEd25519Key()
    const file = await encryptText(ENV, [parseRecipient(publicLine)])

    expect(startsWithBytes(file, AGE_MAGIC)).toBe(true)
    expect(headerOf(file)).toContain("-> ssh-ed25519 ")
    const identity = await parseIdentity(encodeOpenSshPrivateKey(key))
    await expect(decryptText(file, identity)).resolves.toBe(ENV)
  })

  it("round trips through an ssh-rsa recipient", async () => {
    const { key, publicLine } = await generateRsaKey()
    const file = await encryptText(ENV, [parseRecipient(publicLine)])

    expect(headerOf(file)).toContain("-> ssh-rsa ")
    const identity = await parseIdentity(encodeOpenSshPrivateKey(key))
    await expect(decryptText(file, identity)).resolves.toBe(ENV)
  })

  it("round trips through an age X25519 recipient", async () => {
    const secret = await generateIdentity()
    const recipient = await identityToRecipient(secret)
    const file = await encryptText(ENV, [parseRecipient(recipient)])

    const identity = await parseIdentity(`# created: now\n${secret}\n`)
    expect(identity.kind).toBe("age")
    await expect(decryptText(file, identity)).resolves.toBe(ENV)
  })

  it("lets every recipient decrypt the same file", async () => {
    const first = generateEd25519Key()
    const second = await generateRsaKey()
    const file = await encryptText(ENV, [
      parseRecipient(first.publicLine),
      parseRecipient(second.publicLine),
    ])

    for (const key of [first.key, second.key]) {
      const identity = await parseIdentity(encodeOpenSshPrivateKey(key))
      await expect(decryptText(file, identity)).resolves.toBe(ENV)
    }
  })

  it("reports a key that is not a recipient", async () => {
    const recipient = generateEd25519Key()
    const stranger = generateEd25519Key()
    const file = await encryptText(ENV, [parseRecipient(recipient.publicLine)])
    const identity = await parseIdentity(encodeOpenSshPrivateKey(stranger.key))

    await expect(decryptText(file, identity)).rejects.toMatchObject({
      code: "no_matching_key",
    })
  })

  it("detects tampering through the header MAC or payload tag", async () => {
    const { key, publicLine } = generateEd25519Key()
    const file = await encryptText(ENV, [parseRecipient(publicLine)])
    const tampered = file.slice()
    tampered[tampered.length - 1] ^= 1
    const identity = await parseIdentity(encodeOpenSshPrivateKey(key))

    await expect(decryptText(tampered, identity)).rejects.toMatchObject({
      code: "decrypt_failed",
    })
  })

  it("requires at least one recipient", async () => {
    await expect(encryptText(ENV, [])).rejects.toMatchObject({
      code: "no_recipients",
    })
  })

  it("decrypts ASCII-armored files", async () => {
    const { key, publicLine } = generateEd25519Key()
    const file = await encryptText("A=1", [parseRecipient(publicLine)])
    const identity = await parseIdentity(encodeOpenSshPrivateKey(key))

    const binary = toAgeBinary(armor.encode(file))
    await expect(decryptText(binary, identity)).resolves.toBe("A=1")
  })
})

describe("OpenSSH private keys", () => {
  it("decrypts passphrase-protected ed25519 keys", () => {
    const { key } = generateEd25519Key()
    const pem = encodeOpenSshPrivateKey(key, { passphrase: "correct horse" })

    expect(isEncryptedPrivateKey(pem)).toBe(true)
    expect(() => parseSshPrivateKey(pem)).toThrow(/passphrase/)
    expect(() => parseSshPrivateKey(pem, "wrong")).toThrow(/not correct/)
    const parsed = parseSshPrivateKey(pem, "correct horse")
    expect(parsed.fingerprint).toBe(key.fingerprint)
    if (parsed.type === "ssh-ed25519") expect(parsed.seed).toEqual(key.seed)
  })

  it("decrypts passphrase-protected RSA keys", async () => {
    const { key } = await generateRsaKey()
    const pem = encodeOpenSshPrivateKey(key, { passphrase: "s3cret" })

    const parsed = parseSshPrivateKey(pem, "s3cret")
    expect(parsed.type).toBe("ssh-rsa")
    expect(parsed.fingerprint).toBe(key.fingerprint)
  })

  it("explains unsupported key files", () => {
    const pem = "-----BEGIN RSA PRIVATE KEY-----\nAA"
    expect(() => parseSshPrivateKey(pem)).toThrow(/old PEM format/)
    expect(() => parseSshPrivateKey("hello")).toThrow(/not an OpenSSH/)
    expect(isEncryptedPrivateKey("hello")).toBe(false)
  })
})
