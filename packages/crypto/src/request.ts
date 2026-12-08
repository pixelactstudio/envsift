import { fromBase64Url, fromUtf8, toBase64Url, utf8 } from "./bytes"
import { DEFAULT_LINK_BASE } from "./envelope"
import { EnvsiftCryptoError } from "./errors"
import { formatRecipient, parseRecipient } from "./keys"
import type { Recipient } from "./keys"

export const REQUEST_PREFIX = "r1."
const MAX_FIELDS = 500

export type RequestField = {
  name: string
  help?: string
  /** Hide the input while typing. */
  secret: boolean
  required: boolean
}

/**
 * A key request: who the answers are encrypted to and which variables to
 * ask for. It travels in the link fragment and never contains values.
 */
export type RequestSpec = {
  v: 1
  /** GitHub username of the requester, shown to the person filling it in. */
  from?: string
  /** Recipient public keys (`ssh-ed25519 ...`, `ssh-rsa ...`, `age1...`). */
  recipients: string[]
  fields: RequestField[]
  note?: string
  createdAt: string
}

function invalid(message = "That is not a valid key request link.") {
  return new EnvsiftCryptoError("invalid_request", message)
}

export function createRequestSpec({
  from,
  recipients,
  fields,
  note,
  createdAt = new Date().toISOString(),
}: {
  from?: string
  recipients: readonly Recipient[]
  fields: readonly RequestField[]
  note?: string
  createdAt?: string
}): RequestSpec {
  if (!recipients.length) {
    throw new EnvsiftCryptoError(
      "no_recipients",
      "Add a GitHub username or an age public key to encrypt answers to."
    )
  }
  if (!fields.length) throw invalid("Add at least one variable to request.")
  return {
    v: 1,
    ...(from ? { from } : {}),
    recipients: recipients.map(formatRecipient),
    fields: fields.map((field) => ({
      name: field.name,
      ...(field.help ? { help: field.help } : {}),
      secret: field.secret,
      required: field.required,
    })),
    ...(note ? { note } : {}),
    createdAt,
  }
}

export function encodeRequest(spec: RequestSpec) {
  return `${REQUEST_PREFIX}${toBase64Url(utf8(JSON.stringify(spec)))}`
}

export function requestLink(spec: RequestSpec, base = DEFAULT_LINK_BASE) {
  return `${base.replace(/\/+$/, "")}/request#${encodeRequest(spec)}`
}

function isField(value: unknown): value is RequestField {
  if (!value || typeof value !== "object") return false
  const field = value as Record<string, unknown>
  return (
    typeof field.name === "string" &&
    /^[A-Za-z_][A-Za-z0-9_.-]*$/.test(field.name) &&
    (field.help === undefined || typeof field.help === "string") &&
    typeof field.secret === "boolean" &&
    typeof field.required === "boolean"
  )
}

/** Decodes `r1.<base64url(JSON)>`, optionally inside a link. */
export function decodeRequest(text: string): RequestSpec {
  const trimmed = text.trim()
  const hash = trimmed.indexOf("#")
  const encoded = hash >= 0 ? trimmed.slice(hash + 1) : trimmed
  if (!encoded.startsWith(REQUEST_PREFIX)) throw invalid()
  let value: unknown
  try {
    value = JSON.parse(
      fromUtf8(fromBase64Url(encoded.slice(REQUEST_PREFIX.length)))
    )
  } catch {
    throw invalid()
  }
  if (!value || typeof value !== "object") throw invalid()
  const spec = value as Record<string, unknown>
  if (spec.v !== 1) throw invalid("This request was made by a newer EnvSift.")
  if (
    !Array.isArray(spec.recipients) ||
    !spec.recipients.length ||
    !spec.recipients.every((item) => typeof item === "string")
  ) {
    throw invalid("The request has no recipients.")
  }
  if (
    !Array.isArray(spec.fields) ||
    !spec.fields.length ||
    spec.fields.length > MAX_FIELDS ||
    !spec.fields.every(isField)
  ) {
    throw invalid("The request has no valid variables.")
  }
  if (spec.from !== undefined && typeof spec.from !== "string") throw invalid()
  if (spec.note !== undefined && typeof spec.note !== "string") throw invalid()
  if (typeof spec.createdAt !== "string") throw invalid()
  return {
    v: 1,
    ...(spec.from ? { from: spec.from as string } : {}),
    recipients: spec.recipients as string[],
    fields: spec.fields as RequestField[],
    ...(spec.note ? { note: spec.note as string } : {}),
    createdAt: spec.createdAt,
  }
}

/** Parses the recipients in a request; throws if any is invalid. */
export function requestRecipients(spec: RequestSpec): Recipient[] {
  return spec.recipients.map((recipient) => parseRecipient(recipient))
}
