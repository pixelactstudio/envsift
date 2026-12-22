import { fromBase64Url, fromUtf8, toBase64Url, utf8 } from "./bytes"
import { toAgeBinary } from "./age"
import { EnvsiftCryptoError } from "./errors"

export const DEFAULT_LINK_BASE = "https://envsift.damnlabs.com"

/** The version tag of an encoded envelope. */
const VERSION = /^v\d+\./

export type EnvelopeKind = "env" | "value" | "request-response"

/** The non-secret envelope header (spec §4.4). */
export type EnvelopeHeader = {
  v: 1
  to: string[]
  from?: string
  kind: EnvelopeKind
  vars?: number
  createdAt: string
  /** OpenSSH SSHSIG armor (namespace `envsift`) over the age bytes, base64url. */
  sig?: string
}

export type Envelope = {
  header: EnvelopeHeader
  /** The binary age file. */
  age: Uint8Array
  /** `v2`: `sealText` made the age file. In `v1` it holds only the text. */
  packed?: boolean
}

export type PayloadFormat = "link" | "envsift" | "age" | "armored"

export type ParsedPayload = {
  header?: EnvelopeHeader
  age: Uint8Array
  packed?: boolean
  format: PayloadFormat
}

const KINDS: readonly EnvelopeKind[] = ["env", "value", "request-response"]

function invalid(message = "That is not a valid EnvSift link or file.") {
  return new EnvsiftCryptoError("invalid_payload", message)
}

/** Builds a header with fields in the canonical order. */
export function createHeader({
  to,
  from,
  kind,
  vars,
  createdAt = new Date().toISOString(),
  sig,
}: {
  to: readonly string[]
  from?: string
  kind: EnvelopeKind
  vars?: number
  createdAt?: string
  sig?: string
}): EnvelopeHeader {
  const header: EnvelopeHeader = { v: 1, to: [...to], kind, createdAt }
  return canonicalHeader({ ...header, from, vars, sig })
}

function canonicalHeader(header: EnvelopeHeader): EnvelopeHeader {
  return {
    v: 1,
    to: header.to,
    ...(header.from === undefined ? {} : { from: header.from }),
    kind: header.kind,
    ...(header.vars === undefined ? {} : { vars: header.vars }),
    createdAt: header.createdAt,
    ...(header.sig === undefined ? {} : { sig: header.sig }),
  }
}

export function serializeHeader(header: EnvelopeHeader) {
  return JSON.stringify(canonicalHeader(header))
}

export function parseHeader(json: string): EnvelopeHeader {
  let value: unknown
  try {
    value = JSON.parse(json)
  } catch {
    throw invalid("The link header is not valid JSON.")
  }
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    throw invalid("The link header is not an object.")
  }
  const header = value as Record<string, unknown>
  if (header.v !== 1) {
    throw invalid("This link was made by a newer EnvSift version.")
  }
  if (
    !Array.isArray(header.to) ||
    !header.to.every((item) => typeof item === "string")
  ) {
    throw invalid("The link header has no recipients.")
  }
  if (!KINDS.includes(header.kind as EnvelopeKind)) {
    throw invalid("The link header has an unknown kind.")
  }
  if (typeof header.createdAt !== "string") {
    throw invalid("The link header has no creation time.")
  }
  if (header.from !== undefined && typeof header.from !== "string") {
    throw invalid("The link header has an invalid sender.")
  }
  if (
    header.vars !== undefined &&
    (!Number.isInteger(header.vars) || (header.vars as number) < 0)
  ) {
    throw invalid("The link header has an invalid variable count.")
  }
  if (header.sig !== undefined && typeof header.sig !== "string") {
    throw invalid("The link header has an invalid signature.")
  }
  return canonicalHeader({
    v: 1,
    to: header.to as string[],
    from: header.from as string | undefined,
    kind: header.kind as EnvelopeKind,
    vars: header.vars as number | undefined,
    createdAt: header.createdAt,
    sig: header.sig as string | undefined,
  })
}

/** `v2.<base64url(header JSON)>.<base64url(age bytes)>` */
export function encodeEnvelope(envelope: Envelope) {
  return [
    envelope.packed ? "v2" : "v1",
    toBase64Url(utf8(serializeHeader(envelope.header))),
    toBase64Url(envelope.age),
  ].join(".")
}

export function envelopeLink(envelope: Envelope, base = DEFAULT_LINK_BASE) {
  return `${base.replace(/\/+$/, "")}/o#${encodeEnvelope(envelope)}`
}

/** `.envsift` file contents: the encoded envelope on one line. */
export function envelopeFile(envelope: Envelope) {
  return `${encodeEnvelope(envelope)}\n`
}

/** Decodes `v2.<h>.<a>` or `v1.<h>.<a>`, optionally inside a link or after a `#`. */
export function decodeEnvelope(text: string): Envelope {
  const trimmed = text.trim()
  const hash = trimmed.indexOf("#")
  const encoded = hash >= 0 ? trimmed.slice(hash + 1) : trimmed
  const parts = encoded.split(".")
  const [version] = parts
  if (parts.length !== 3 || !VERSION.test(encoded)) throw invalid()
  if (version !== "v1" && version !== "v2") {
    throw invalid("This link was made by a newer EnvSift version.")
  }
  let headerJson: string
  try {
    headerJson = fromUtf8(fromBase64Url(parts[1]))
  } catch {
    throw invalid()
  }
  const header = parseHeader(headerJson)
  const age = fromBase64Url(parts[2])
  if (!age.length) throw invalid()
  return version === "v2" ? { header, age, packed: true } : { header, age }
}

/**
 * Accepts every format `envsift open` accepts: a link, `.envsift` text,
 * a binary `.age` file, or an ASCII-armored age file.
 */
export function parsePayload(input: string | Uint8Array): ParsedPayload {
  if (typeof input !== "string") {
    let text: string | undefined
    try {
      text = fromUtf8(input)
    } catch {
      text = undefined
    }
    if (text !== undefined && VERSION.test(text.trim())) {
      return { ...decodeEnvelope(text), format: "envsift" }
    }
    const age = toAgeBinary(input)
    return { age, format: age === input ? "age" : "armored" }
  }
  const text = input.trim()
  if (/#v\d+\./.test(text)) return { ...decodeEnvelope(text), format: "link" }
  if (VERSION.test(text)) {
    return { ...decodeEnvelope(text), format: "envsift" }
  }
  const age = toAgeBinary(text)
  return { age, format: text.startsWith("-----BEGIN") ? "armored" : "age" }
}
