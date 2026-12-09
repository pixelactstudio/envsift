import { describe, expect, it } from "vite-plus/test"

import { utf8 } from "./bytes"
import {
  decodeHeaderSignature,
  encodeHeaderSignature,
  parseSshSignature,
  signSshEd25519,
  verifySshSignature,
} from "./sshsig"
import { generateEd25519Key } from "./testing"

const MESSAGE = utf8("age-encryption.org/v1\nexample bytes")

describe("SSHSIG", () => {
  it("verifies a signature from one of the sender's keys", async () => {
    const { key } = generateEd25519Key()
    const armored = signSshEd25519(key, MESSAGE)

    expect(armored).toMatch(/^-----BEGIN SSH SIGNATURE-----\n/)
    expect(parseSshSignature(armored).namespace).toBe("envsift")
    await expect(
      verifySshSignature({
        armored,
        message: MESSAGE,
        allowedKeys: [key.publicKey],
      })
    ).resolves.toMatchObject({
      status: "valid",
      fingerprint: key.fingerprint,
    })
  })

  it("rejects a key that does not belong to the sender", async () => {
    const signer = generateEd25519Key()
    const sender = generateEd25519Key()
    const armored = signSshEd25519(signer.key, MESSAGE)

    await expect(
      verifySshSignature({
        armored,
        message: MESSAGE,
        allowedKeys: [sender.key.publicKey],
      })
    ).resolves.toMatchObject({ status: "invalid" })
  })

  it("rejects tampered messages and other namespaces", async () => {
    const { key } = generateEd25519Key()
    const allowedKeys = [key.publicKey]

    await expect(
      verifySshSignature({
        armored: signSshEd25519(key, MESSAGE),
        message: utf8("something else"),
        allowedKeys,
      })
    ).resolves.toMatchObject({ status: "invalid" })
    await expect(
      verifySshSignature({
        armored: signSshEd25519(key, MESSAGE, "git"),
        message: MESSAGE,
        allowedKeys,
      })
    ).resolves.toMatchObject({ status: "invalid" })
    await expect(
      verifySshSignature({ armored: "nope", message: MESSAGE, allowedKeys })
    ).resolves.toMatchObject({ status: "invalid" })
  })

  it("round trips the header sig field as base64url", () => {
    const { key } = generateEd25519Key()
    const armored = signSshEd25519(key, MESSAGE)
    const sig = encodeHeaderSignature(armored)

    expect(sig).toMatch(/^[A-Za-z0-9_-]+$/)
    expect(decodeHeaderSignature(sig)).toBe(armored)
  })
})
