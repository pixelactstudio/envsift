import { sha256 } from "@noble/hashes/sha2.js"
import { bech32 } from "@scure/base"

import { concatBytes, fromBase64, toBase64, toBase64NoPad } from "./bytes"
import { EnvsiftCryptoError } from "./errors"
import { SshReader, sshMpint, sshString } from "./ssh-wire"

export const MIN_RSA_BITS = 2048

export type SshEd25519PublicKey = {
  type: "ssh-ed25519"
  /** The SSH wire encoding of the key (what fingerprints hash). */
  wire: Uint8Array
  publicKey: Uint8Array
  comment: string
}

export type SshRsaPublicKey = {
  type: "ssh-rsa"
  wire: Uint8Array
  /** Modulus and exponent as unsigned big-endian bytes. */
  n: Uint8Array
  e: Uint8Array
  bits: number
  comment: string
}

export type SshPublicKey = SshEd25519PublicKey | SshRsaPublicKey

export type Recipient =
  | { kind: "ssh"; key: SshPublicKey; fingerprint: string }
  | { kind: "age"; recipient: string; fingerprint: string }

/** OpenSSH `SHA256:` fingerprint of a public key's wire encoding. */
export function sshFingerprint(wire: Uint8Array) {
  return `SHA256:${toBase64NoPad(sha256(wire))}`
}

/** The 4-byte key tag the age SSH recipient stanzas carry. */
export function sshKeyTag(wire: Uint8Array) {
  return toBase64NoPad(sha256(wire).subarray(0, 4))
}

function bitLength(bytes: Uint8Array) {
  let start = 0
  while (start < bytes.length && bytes[start] === 0) start += 1
  if (start === bytes.length) return 0
  return (bytes.length - start - 1) * 8 + (32 - Math.clz32(bytes[start]))
}

export function parseSshPublicKeyWire(
  wire: Uint8Array,
  comment = ""
): SshPublicKey {
  const reader = new SshReader(wire)
  const type = reader.text()
  if (type === "ssh-ed25519") {
    const publicKey = reader.string()
    if (publicKey.length !== 32 || reader.remaining) {
      throw new EnvsiftCryptoError("invalid_key", "Invalid ssh-ed25519 key.")
    }
    return { type, wire, publicKey, comment }
  }
  if (type === "ssh-rsa") {
    const e = reader.mpint()
    const n = reader.mpint()
    if (!e.length || !n.length || reader.remaining) {
      throw new EnvsiftCryptoError("invalid_key", "Invalid ssh-rsa key.")
    }
    return { type, wire, n, e, bits: bitLength(n), comment }
  }
  throw new EnvsiftCryptoError(
    "unsupported_key",
    `${type || "This"} keys are not supported. Use an ssh-ed25519 or ssh-rsa key.`
  )
}

/** Parses one `authorized_keys` style line: `ssh-ed25519 AAAA... comment`. */
export function parseSshPublicKey(line: string): SshPublicKey {
  const [type, data, ...comment] = line.trim().split(/\s+/)
  if (!type || !data) {
    throw new EnvsiftCryptoError("invalid_key", "That is not an SSH key.")
  }
  let wire: Uint8Array
  try {
    wire = fromBase64(data)
  } catch {
    throw new EnvsiftCryptoError("invalid_key", "That is not an SSH key.")
  }
  const key = parseSshPublicKeyWire(wire, comment.join(" "))
  if (key.type !== type) {
    throw new EnvsiftCryptoError("invalid_key", "The key type does not match.")
  }
  return key
}

export function encodeSshEd25519Wire(publicKey: Uint8Array) {
  return concatBytes(sshString("ssh-ed25519"), sshString(publicKey))
}

export function encodeSshRsaWire(n: Uint8Array, e: Uint8Array) {
  return concatBytes(sshString("ssh-rsa"), sshMpint(e), sshMpint(n))
}

export function formatSshPublicKey(key: SshPublicKey) {
  return [key.type, toBase64(key.wire), key.comment].filter(Boolean).join(" ")
}

export function isAgeRecipient(text: string) {
  const value = text.trim()
  if (!value.startsWith("age1")) return false
  try {
    const decoded = bech32.decodeToBytes(value)
    return decoded.prefix === "age" && decoded.bytes.length === 32
  } catch {
    return false
  }
}

/** Parses an SSH public key line or an age X25519 recipient (`age1...`). */
export function parseRecipient(text: string): Recipient {
  const value = text.trim()
  if (value.startsWith("age1")) {
    if (!isAgeRecipient(value)) {
      throw new EnvsiftCryptoError("invalid_key", "Invalid age recipient.")
    }
    return { kind: "age", recipient: value, fingerprint: value }
  }
  const key = parseSshPublicKey(value)
  if (key.type === "ssh-rsa" && key.bits < MIN_RSA_BITS) {
    throw new EnvsiftCryptoError(
      "unsupported_key",
      `RSA keys need at least ${MIN_RSA_BITS} bits.`
    )
  }
  return { kind: "ssh", key, fingerprint: sshFingerprint(key.wire) }
}

/** A stable text form of a recipient, suitable for request links. */
export function formatRecipient(recipient: Recipient) {
  return recipient.kind === "age"
    ? recipient.recipient
    : formatSshPublicKey({ ...recipient.key, comment: "" })
}

export function recipientLabel(recipient: Recipient) {
  return recipient.kind === "age" ? "age X25519" : recipient.key.type
}
