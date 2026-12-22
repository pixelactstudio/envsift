import { readFileSync } from "node:fs"
import { describe, expect, it } from "vite-plus/test"

import { decryptBytes, encryptBytes, encryptText } from "./age"
import type { DecryptionIdentity } from "./age"
import { utf8 } from "./bytes"
import { createHeader, envelopeLink, parsePayload } from "./envelope"
import { parseRecipient } from "./keys"
import { openPayload, sealText } from "./packed"
import type { Terms } from "./packed"
import { decodeHeaderSignature, verifySshSignature } from "./sshsig"
import { generateEd25519Key } from "./testing"

const vectors = JSON.parse(
  readFileSync(
    new URL("../../../fixtures/crypto/links.json", import.meta.url),
    "utf8"
  )
) as {
  seed: number
  signer: number
  text: string
  links: ({ made: string; link: string; signed: boolean } & Terms)[]
}

function keyOf(seed?: number) {
  const { key, publicLine } =
    seed === undefined
      ? generateEd25519Key()
      : generateEd25519Key("test@envsift", new Uint8Array(32).fill(seed))
  const identity: DecryptionIdentity = {
    kind: "ssh",
    key,
    fingerprint: key.fingerprint,
  }
  return { identity, key, recipient: parseRecipient(publicLine) }
}

async function deflate(text: string) {
  const stream = new Blob([text])
    .stream()
    .pipeThrough(new CompressionStream("deflate-raw"))
  return new Uint8Array(await new Response(stream).arrayBuffer())
}

describe("links that the command line opens, too", () => {
  const { identity } = keyOf(vectors.seed)
  const signer = keyOf(vectors.signer)

  it.each(vectors.links)("opens $made", async (vector) => {
    const payload = parsePayload(vector.link)
    const { text, terms } = await openPayload(payload, identity, 0)

    expect(text).toBe(vectors.text)
    expect(terms.expires).toBe(vector.expires)
    expect(terms.note).toBe(vector.note)
    const sig = payload.header?.sig
    expect(sig !== undefined).toBe(vector.signed)
    if (sig === undefined) return
    await expect(
      verifySshSignature({
        armored: decodeHeaderSignature(sig),
        message: payload.age,
        allowedKeys: [signer.key.publicKey],
      })
    ).resolves.toMatchObject({ status: "valid" })
  })

  it("refuses the one that has expired", async () => {
    const expired = vectors.links.filter(
      ({ expires }) => expires !== undefined && expires * 1000 < Date.now()
    )
    expect(expired).toHaveLength(1)
    const payload = parsePayload(expired[0].link)

    await expect(openPayload(payload, identity)).rejects.toMatchObject({
      code: "expired",
      message: expect.stringContaining("2001-09-09"),
    })
  })
})

describe("packed payloads", () => {
  it("is shorter than the text and keeps the terms", async () => {
    const { identity, recipient } = keyOf()
    const source = "# The same comment again and again\nSOME=1\n".repeat(100)
    const terms = { expires: 4_102_444_800, note: "Only for\nstaging" }
    const age = await sealText(source, [recipient], terms)
    const header = createHeader({ to: ["octocat"], kind: "env", vars: 1 })
    const link = envelopeLink({ header, age, packed: true })

    expect(age.length).toBeLessThan(source.length / 4)
    expect(link).toContain("/o#v2.")
    await expect(openPayload(parsePayload(link), identity)).resolves.toEqual({
      text: source,
      terms,
    })
  })

  it("opens raw age files without terms", async () => {
    const { identity, recipient } = keyOf()
    const age = await encryptText("A=1", [recipient])

    await expect(openPayload({ age }, identity)).resolves.toEqual({
      text: "A=1",
      terms: {},
    })
  })

  it("refuses content that it does not understand", async () => {
    const { identity, recipient } = keyOf()
    const contents = [
      utf8("A=1\n"),
      await deflate("A=1\n"),
      await deflate("{}"),
      await deflate('{"expires":"soon"}\nA=1'),
      await deflate(`{}\n${"a".repeat(4 * 1024 * 1024)}`),
    ]
    for (const content of contents) {
      const age = await encryptBytes(content, [recipient])
      await expect(
        openPayload({ age, packed: true }, identity)
      ).rejects.toMatchObject({ code: "decrypt_failed" })
    }
    await expect(
      sealText("a".repeat(4 * 1024 * 1024), [recipient])
    ).rejects.toMatchObject({ code: "invalid_payload" })
  })

  it("hides the terms", async () => {
    const { identity, recipient } = keyOf()
    const age = await sealText("A=1", [recipient], { note: "for staging" })

    expect(new TextDecoder("latin1").decode(age)).not.toContain("staging")
    expect(await decryptBytes(age, identity)).not.toHaveLength(0)
  })
})
