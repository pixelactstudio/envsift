import { base64, base64nopad, base64urlnopad } from "@scure/base"

import { EnvsiftCryptoError } from "./errors"

const encoder = new TextEncoder()
const decoder = new TextDecoder("utf-8", { fatal: true })

export function utf8(text: string): Uint8Array<ArrayBuffer> {
  return encoder.encode(text)
}

export function fromUtf8(bytes: Uint8Array) {
  return decoder.decode(bytes)
}

/** Copies bytes into a fresh ArrayBuffer, which WebCrypto requires. */
export function own(bytes: Uint8Array): Uint8Array<ArrayBuffer> {
  return new Uint8Array(bytes)
}

export function concatBytes(...parts: Uint8Array[]): Uint8Array<ArrayBuffer> {
  const output = new Uint8Array(
    parts.reduce((total, part) => total + part.length, 0)
  )
  let offset = 0
  for (const part of parts) {
    output.set(part, offset)
    offset += part.length
  }
  return output
}

export function equalBytes(left: Uint8Array, right: Uint8Array) {
  if (left.length !== right.length) return false
  let difference = 0
  for (let index = 0; index < left.length; index += 1) {
    difference |= left[index] ^ right[index]
  }
  return difference === 0
}

export function startsWithBytes(bytes: Uint8Array, prefix: Uint8Array) {
  return (
    bytes.length >= prefix.length &&
    equalBytes(bytes.subarray(0, prefix.length), prefix)
  )
}

/** base64url without padding, as used in links and `.envsift` files. */
export function toBase64Url(bytes: Uint8Array) {
  return base64urlnopad.encode(bytes)
}

/** Decodes base64url, tolerating trailing `=` padding. */
export function fromBase64Url(text: string): Uint8Array {
  const clean = text.trim().replace(/=+$/, "")
  if (!/^[A-Za-z0-9_-]*$/.test(clean)) {
    throw new EnvsiftCryptoError(
      "invalid_payload",
      "The payload is not valid base64url."
    )
  }
  try {
    return base64urlnopad.decode(clean)
  } catch {
    throw new EnvsiftCryptoError(
      "invalid_payload",
      "The payload is not valid base64url."
    )
  }
}

/** Standard base64 with padding (SSH keys, PEM bodies). */
export function toBase64(bytes: Uint8Array) {
  return base64.encode(bytes)
}

export function fromBase64(text: string): Uint8Array {
  const clean = text.replace(/\s+/g, "")
  return clean.endsWith("=") ? base64.decode(clean) : base64nopad.decode(clean)
}

/** Standard base64 without padding (age stanzas, SSH fingerprints). */
export function toBase64NoPad(bytes: Uint8Array) {
  return base64nopad.encode(bytes)
}

export function bytesToBigInt(bytes: Uint8Array) {
  let value = 0n
  for (const byte of bytes) value = (value << 8n) | BigInt(byte)
  return value
}

export function bigIntToBytes(value: bigint): Uint8Array<ArrayBuffer> {
  if (value === 0n) return new Uint8Array([0])
  const bytes: number[] = []
  let rest = value
  while (rest > 0n) {
    bytes.unshift(Number(rest & 0xffn))
    rest >>= 8n
  }
  return new Uint8Array(bytes)
}

/** Removes leading zero bytes (SSH mpints carry a sign byte). */
export function stripLeadingZeros(bytes: Uint8Array) {
  let start = 0
  while (start < bytes.length - 1 && bytes[start] === 0) start += 1
  return bytes.subarray(start)
}
