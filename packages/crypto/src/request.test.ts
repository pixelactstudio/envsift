import { describe, expect, it } from "vite-plus/test"

import { EnvsiftCryptoError } from "./errors"
import { parseRecipient } from "./keys"
import {
  createRequestSpec,
  decodeRequest,
  encodeRequest,
  requestLink,
  requestRecipients,
} from "./request"
import { generateEd25519Key } from "./testing"

describe("key request links", () => {
  const { publicLine } = generateEd25519Key("requester@laptop")
  const spec = createRequestSpec({
    from: "octocat",
    recipients: [parseRecipient(publicLine)],
    fields: [
      {
        name: "STRIPE_SECRET_KEY",
        help: "Live key",
        secret: true,
        required: true,
      },
      { name: "PORT", secret: false, required: false },
    ],
    note: "For the March launch",
    createdAt: "2026-01-02T03:04:05.000Z",
  })

  it("round trips through the fragment", () => {
    const link = requestLink(spec)

    expect(link).toMatch(/^https:\/\/envsift\.damnlabs\.com\/request#r1\./)
    expect(decodeRequest(link)).toEqual(spec)
    expect(decodeRequest(encodeRequest(spec))).toEqual(spec)
  })

  it("stores recipients without key comments and parses them back", () => {
    expect(spec.recipients[0]).not.toContain("requester@laptop")
    expect(requestRecipients(spec)[0].fingerprint).toBe(
      parseRecipient(publicLine).fingerprint
    )
  })

  it("never puts values in the link", () => {
    expect(JSON.stringify(spec)).not.toContain("=")
  })

  it("rejects requests without recipients or fields", () => {
    const { fields } = spec
    const recipients = requestRecipients(spec)

    expect(() => createRequestSpec({ recipients: [], fields })).toThrow(
      EnvsiftCryptoError
    )
    expect(() => createRequestSpec({ recipients, fields: [] })).toThrow(
      EnvsiftCryptoError
    )
    expect(() => decodeRequest("r1.e30")).toThrow(EnvsiftCryptoError)
    expect(() => decodeRequest("hello")).toThrow(EnvsiftCryptoError)
  })
})
