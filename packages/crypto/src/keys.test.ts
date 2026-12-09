import { sha256 } from "@noble/hashes/sha2.js"
import { generateIdentity, identityToRecipient } from "age-encryption"
import { describe, expect, it } from "vite-plus/test"

import { toBase64NoPad } from "./bytes"
import { EnvsiftCryptoError } from "./errors"
import {
  formatRecipient,
  isAgeRecipient,
  parseRecipient,
  parseSshPublicKey,
  sshFingerprint,
  sshKeyTag,
} from "./keys"
import { generateEd25519Key, generateRsaKey } from "./testing"

describe("SSH public keys", () => {
  it("parses an ed25519 authorized_keys line and keeps the comment", () => {
    const { key, publicLine } = generateEd25519Key("dev@laptop")
    const parsed = parseSshPublicKey(publicLine)

    expect(parsed.type).toBe("ssh-ed25519")
    expect(parsed.comment).toBe("dev@laptop")
    expect(parsed.wire).toEqual(key.publicKey.wire)
  })

  it("computes OpenSSH SHA256 fingerprints and age key tags", () => {
    const { key } = generateEd25519Key()
    const digest = sha256(key.publicKey.wire)

    expect(sshFingerprint(key.publicKey.wire)).toBe(
      `SHA256:${toBase64NoPad(digest)}`
    )
    expect(sshFingerprint(key.publicKey.wire)).toMatch(
      /^SHA256:[A-Za-z0-9+/]{43}$/
    )
    expect(sshKeyTag(key.publicKey.wire)).toBe(
      toBase64NoPad(digest.subarray(0, 4))
    )
    expect(sshKeyTag(key.publicKey.wire)).toHaveLength(6)
  })

  it("parses RSA keys and reports their size", async () => {
    const { publicLine } = await generateRsaKey(2048)
    const parsed = parseSshPublicKey(publicLine)

    expect(parsed.type).toBe("ssh-rsa")
    if (parsed.type === "ssh-rsa") expect(parsed.bits).toBe(2048)
  })

  it("rejects unsupported and malformed keys", () => {
    const ecdsa = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTY="
    expect(() => parseSshPublicKey(ecdsa)).toThrow(EnvsiftCryptoError)
    expect(() => parseSshPublicKey("ssh-ed25519 not-base64!")).toThrow(
      /not an SSH key/
    )
    expect(() => parseSshPublicKey("")).toThrow(EnvsiftCryptoError)
  })

  it("rejects a line whose type does not match its data", () => {
    const { publicLine } = generateEd25519Key()
    const mismatched = publicLine.replace("ssh-ed25519", "ssh-rsa")
    expect(() => parseSshPublicKey(mismatched)).toThrow(/does not match/)
  })
})

describe("recipients", () => {
  it("parses age X25519 recipients", async () => {
    const recipient = await identityToRecipient(await generateIdentity())

    expect(isAgeRecipient(recipient)).toBe(true)
    expect(parseRecipient(recipient)).toEqual({
      kind: "age",
      recipient,
      fingerprint: recipient,
    })
    expect(isAgeRecipient("age1notvalid")).toBe(false)
    expect(() => parseRecipient("age1notvalid")).toThrow(EnvsiftCryptoError)
  })

  it("formats SSH recipients without their comment", () => {
    const { publicLine } = generateEd25519Key("someone@example")
    const recipient = parseRecipient(publicLine)

    expect(formatRecipient(recipient)).toBe(
      publicLine.replace(" someone@example", "")
    )
    expect(recipient.fingerprint).toMatch(/^SHA256:/)
  })
})
