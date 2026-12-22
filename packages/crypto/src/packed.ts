/*
 * The content of a `v2` payload: a line of JSON with the sender's terms, then
 * the text, compressed with raw deflate and encrypted as an age file. The
 * command line has the same format in `crates/envsift-crypto/src/send.rs`, and
 * `fixtures/crypto/links.json` has links that both must open.
 */
import { decryptBytes, decryptText, encryptBytes } from "./age"
import type { DecryptionIdentity } from "./age"
import { concatBytes, fromUtf8, own, utf8 } from "./bytes"
import type { ParsedPayload } from "./envelope"
import { EnvsiftCryptoError } from "./errors"
import type { Recipient } from "./keys"

/** Largest text in bytes. Without a limit, a small payload could unpack to any size. */
const MAX_TEXT = 4 * 1024 * 1024
const LINE_BREAK = 10

/** What the sender says about the text. A signature covers it, too. */
export type Terms = {
  /**
   * When to stop showing the text, in seconds since 1970. Whoever has the key
   * can still decrypt the payload with other tools.
   */
  expires?: number
  /** A message for the recipients. */
  note?: string
}

/** Compresses text and its terms and encrypts them to every recipient. */
export async function sealText(
  text: string,
  recipients: readonly Recipient[],
  terms: Terms = {}
): Promise<Uint8Array> {
  const content = utf8(`${JSON.stringify(terms)}\n${text}`)
  if (content.length > MAX_TEXT) {
    throw new EnvsiftCryptoError(
      "invalid_payload",
      "The text is larger than 4 MB."
    )
  }
  const packed = await run(content, new CompressionStream("deflate-raw"))
  return encryptBytes(packed, recipients)
}

/**
 * Decrypts a payload of any version. Old links and raw age files have no terms.
 * Throws `expired` when the sender's end date is before `now` (milliseconds).
 */
export async function openPayload(
  payload: Pick<ParsedPayload, "age" | "packed">,
  identity: DecryptionIdentity,
  now = Date.now()
): Promise<{ text: string; terms: Terms }> {
  if (!payload.packed) {
    return { text: await decryptText(payload.age, identity), terms: {} }
  }
  const packed = own(await decryptBytes(payload.age, identity))
  const { text, terms } = await unpack(packed)
  if (terms.expires !== undefined && terms.expires * 1000 <= now) {
    const day = new Date(terms.expires * 1000).toISOString().slice(0, 10)
    throw new EnvsiftCryptoError(
      "expired",
      `This expired on ${day}. Ask the sender to send it again.`
    )
  }
  return { text, terms }
}

async function unpack(packed: Uint8Array<ArrayBuffer>) {
  try {
    const content = await run(packed, new DecompressionStream("deflate-raw"))
    const end = content.indexOf(LINE_BREAK)
    if (end < 0) throw new RangeError("no terms")
    return {
      terms: parseTerms(fromUtf8(content.subarray(0, end))),
      text: fromUtf8(content.subarray(end + 1)),
    }
  } catch {
    throw new EnvsiftCryptoError(
      "decrypt_failed",
      "The decrypted content is damaged or too large."
    )
  }
}

/** Newer senders may add terms that this version does not know. */
function parseTerms(json: string): Terms {
  const { expires, note } = JSON.parse(json) as Record<string, unknown>
  const terms: Terms = {}
  if (expires !== undefined) {
    if (typeof expires !== "number" || !Number.isInteger(expires)) {
      throw new TypeError("expires")
    }
    terms.expires = expires
  }
  if (note !== undefined) {
    if (typeof note !== "string") throw new TypeError("note")
    terms.note = note
  }
  return terms
}

async function run(
  bytes: Uint8Array<ArrayBuffer>,
  transform: CompressionStream | DecompressionStream
) {
  const reader = new Blob([bytes]).stream().pipeThrough(transform).getReader()
  const chunks: Uint8Array[] = []
  let size = 0
  for (;;) {
    const { done, value } = await reader.read()
    if (done) return concatBytes(...chunks)
    size += value.length
    if (size > MAX_TEXT) {
      await reader.cancel()
      throw new RangeError("too large")
    }
    chunks.push(value)
  }
}
