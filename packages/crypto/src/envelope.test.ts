import { armor } from "age-encryption"
import { describe, expect, it } from "vite-plus/test"

import { encryptText } from "./age"
import { fromBase64Url, fromUtf8, toBase64Url, utf8 } from "./bytes"
import {
  createHeader,
  decodeEnvelope,
  encodeEnvelope,
  envelopeFile,
  envelopeLink,
  parseHeader,
  parsePayload,
  serializeHeader,
} from "./envelope"
import { EnvsiftCryptoError } from "./errors"
import { parseRecipient } from "./keys"
import { generateEd25519Key } from "./testing"

const AGE_BYTES = new Uint8Array([0, 1, 2, 250, 251, 252, 253, 254, 255])

describe("envelope header", () => {
  it("serializes fields in the order the spec lists them", () => {
    const header = createHeader({
      sig: "c2ln",
      vars: 3,
      kind: "env",
      from: "devtalan",
      to: ["octocat"],
      createdAt: "2026-01-02T03:04:05.000Z",
    })

    expect(serializeHeader(header)).toBe(
      '{"v":1,"to":["octocat"],"from":"devtalan","kind":"env","vars":3,"createdAt":"2026-01-02T03:04:05.000Z","sig":"c2ln"}'
    )
  })

  it("omits optional fields that are not set", () => {
    const header = createHeader({
      to: [],
      kind: "request-response",
      createdAt: "2026-01-02T03:04:05Z",
    })

    expect(serializeHeader(header)).toBe(
      '{"v":1,"to":[],"kind":"request-response","createdAt":"2026-01-02T03:04:05Z"}'
    )
  })

  it("accepts headers with any field order and ignores unknown fields", () => {
    const header = parseHeader(
      '{"createdAt":"x","kind":"value","to":["a","b"],"v":1,"extra":true}'
    )

    expect(header).toEqual({
      v: 1,
      to: ["a", "b"],
      kind: "value",
      createdAt: "x",
    })
  })

  it.each([
    ["not json", "{"],
    ["a newer version", '{"v":2,"to":[],"kind":"env","createdAt":"x"}'],
    ["an unknown kind", '{"v":1,"to":[],"kind":"file","createdAt":"x"}'],
    ["bad recipients", '{"v":1,"to":[1],"kind":"env","createdAt":"x"}'],
    [
      "a negative count",
      '{"v":1,"to":[],"kind":"env","vars":-1,"createdAt":"x"}',
    ],
  ])("rejects %s", (_name, json) => {
    expect(() => parseHeader(json)).toThrow(EnvsiftCryptoError)
  })
})

describe("link and file codec", () => {
  const envelope = {
    header: createHeader({
      to: ["octocat"],
      kind: "env" as const,
      vars: 2,
      createdAt: "2026-01-02T03:04:05.000Z",
    }),
    age: AGE_BYTES,
  }

  it("encodes v1.<base64url header>.<base64url age>", () => {
    const encoded = encodeEnvelope(envelope)
    const [version, header, age] = encoded.split(".")

    expect(version).toBe("v1")
    expect(fromUtf8(fromBase64Url(header))).toBe(
      serializeHeader(envelope.header)
    )
    expect(age).toBe(toBase64Url(AGE_BYTES))
    expect(age).toBe("AAEC-vv8_f7_")
    expect(encoded).not.toMatch(/[+/=]/)
  })

  it("builds links on the /o route and one-line files", () => {
    const encoded = encodeEnvelope(envelope)

    expect(envelopeLink(envelope)).toBe(
      `https://envsift.damnlabs.com/o#${encoded}`
    )
    expect(envelopeLink(envelope, "http://127.0.0.1:4173/")).toBe(
      `http://127.0.0.1:4173/o#${encoded}`
    )
    expect(envelopeFile(envelope)).toBe(`${encoded}\n`)
  })

  it("decodes links, fragments, bare text and padded base64url", () => {
    const encoded = encodeEnvelope(envelope)
    const [, header, age] = encoded.split(".")

    for (const input of [
      envelopeLink(envelope),
      `#${encoded}`,
      ` ${encoded}\n`,
      `v1.${header}==.${age}=`,
    ]) {
      expect(decodeEnvelope(input)).toEqual(envelope)
    }
  })

  it("tags packed envelopes with v2 and refuses newer versions", () => {
    const packed = { ...envelope, packed: true }
    const encoded = encodeEnvelope(packed)

    expect(encoded).toMatch(/^v2\./)
    expect(decodeEnvelope(encoded)).toEqual(packed)
    expect(parsePayload(envelopeLink(packed))).toMatchObject({ packed: true })
    expect(() => parsePayload(encoded.replace("v2", "v3"))).toThrow(/newer/)
  })

  it("rejects malformed envelopes", () => {
    const inputs = ["", "v2.a.b", "v1.a", "v1.@@@.AAAA", "https://x/o#v1..AA"]
    for (const input of inputs) {
      expect(() => decodeEnvelope(input)).toThrow(EnvsiftCryptoError)
    }
  })
})

describe("payload formats", () => {
  it("recognizes links, .envsift files, binary and armored age", async () => {
    const { publicLine } = generateEd25519Key()
    const age = await encryptText("A=1", [parseRecipient(publicLine)])
    const envelope = {
      header: createHeader({ to: ["octocat"], kind: "value" }),
      age,
    }

    expect(parsePayload(envelopeLink(envelope)).format).toBe("link")
    expect(parsePayload(envelopeFile(envelope))).toMatchObject({
      format: "envsift",
      header: envelope.header,
    })
    expect(parsePayload(utf8(envelopeFile(envelope))).format).toBe("envsift")
    expect(parsePayload(age)).toEqual({ age, format: "age" })
    expect(parsePayload(armor.encode(age))).toEqual({ age, format: "armored" })
    expect(parsePayload(utf8(armor.encode(age))).format).toBe("armored")
    expect(() => parsePayload("hello")).toThrow(EnvsiftCryptoError)
  })
})
