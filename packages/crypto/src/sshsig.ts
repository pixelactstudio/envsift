/*
 * OpenSSH SSHSIG signatures (PROTOCOL.sshsig), as made by
 * `ssh-keygen -Y sign -n envsift`.
 */
import { ed25519 } from "@noble/curves/ed25519.js"
import { sha256, sha512 } from "@noble/hashes/sha2.js"

import {
  concatBytes,
  equalBytes,
  fromBase64,
  fromBase64Url,
  fromUtf8,
  own,
  toBase64,
  toBase64Url,
  utf8,
} from "./bytes"
import { EnvsiftCryptoError } from "./errors"
import { parseSshPublicKeyWire, sshFingerprint } from "./keys"
import type { SshPublicKey } from "./keys"
import type { SshEd25519PrivateKey } from "./private-keys"
import { SshReader, sshString, sshUint32 } from "./ssh-wire"

export const SIGNATURE_NAMESPACE = "envsift"

const MAGIC = utf8("SSHSIG")
const BEGIN = "-----BEGIN SSH SIGNATURE-----"
const END = "-----END SSH SIGNATURE-----"

export type SignatureCheck =
  | { status: "valid"; fingerprint: string; key: SshPublicKey }
  | { status: "invalid"; reason: string }

type ParsedSignature = {
  publicKey: SshPublicKey
  namespace: string
  reserved: Uint8Array
  hashAlgorithm: string
  format: string
  signature: Uint8Array
}

function invalidSignature(message: string) {
  return new EnvsiftCryptoError("invalid_signature", message)
}

function hashMessage(algorithm: string, message: Uint8Array) {
  if (algorithm === "sha512") return sha512(message)
  if (algorithm === "sha256") return sha256(message)
  throw invalidSignature(`Unsupported signature hash ${algorithm}.`)
}

function signedData(
  namespace: string,
  reserved: Uint8Array,
  hashAlgorithm: string,
  message: Uint8Array
) {
  return concatBytes(
    MAGIC,
    sshString(namespace),
    sshString(reserved),
    sshString(hashAlgorithm),
    sshString(hashMessage(hashAlgorithm, message))
  )
}

export function parseSshSignature(armored: string): ParsedSignature {
  const start = armored.indexOf(BEGIN)
  const end = armored.indexOf(END)
  if (start < 0 || end < start) throw invalidSignature("Not an SSH signature.")
  let blob: Uint8Array
  try {
    blob = fromBase64(armored.slice(start + BEGIN.length, end))
  } catch {
    throw invalidSignature("The SSH signature is damaged.")
  }
  if (!equalBytes(blob.subarray(0, MAGIC.length), MAGIC)) {
    throw invalidSignature("Not an SSH signature.")
  }
  const reader = new SshReader(blob.subarray(MAGIC.length))
  if (reader.uint32() !== 1) {
    throw invalidSignature("Unsupported SSH signature version.")
  }
  const publicKey = parseSshPublicKeyWire(reader.string())
  const namespace = reader.text()
  const reserved = reader.string()
  const hashAlgorithm = reader.text()
  const signatureReader = new SshReader(reader.string())
  const format = signatureReader.text()
  const signature = signatureReader.string()
  return { publicKey, namespace, reserved, hashAlgorithm, format, signature }
}

async function verifyRaw(
  parsed: ParsedSignature,
  data: Uint8Array
): Promise<boolean> {
  const { publicKey, format, signature } = parsed
  if (publicKey.type === "ssh-ed25519") {
    return (
      format === "ssh-ed25519" &&
      signature.length === 64 &&
      ed25519.verify(signature, data, publicKey.publicKey)
    )
  }
  const hash =
    format === "rsa-sha2-512"
      ? "SHA-512"
      : format === "rsa-sha2-256"
        ? "SHA-256"
        : undefined
  if (!hash) return false
  const key = await crypto.subtle.importKey(
    "jwk",
    {
      kty: "RSA",
      n: toBase64Url(publicKey.n),
      e: toBase64Url(publicKey.e),
      ext: true,
    },
    { name: "RSASSA-PKCS1-v1_5", hash },
    false,
    ["verify"]
  )
  return crypto.subtle.verify(
    "RSASSA-PKCS1-v1_5",
    key,
    own(signature),
    own(data)
  )
}

/**
 * Verifies an armored SSHSIG over `message` and checks that the signing key
 * is one of `allowedKeys` (for example the sender's GitHub keys).
 */
export async function verifySshSignature({
  armored,
  message,
  allowedKeys,
  namespace = SIGNATURE_NAMESPACE,
}: {
  armored: string
  message: Uint8Array
  allowedKeys: readonly SshPublicKey[]
  namespace?: string
}): Promise<SignatureCheck> {
  let parsed: ParsedSignature
  try {
    parsed = parseSshSignature(armored)
  } catch (error) {
    return {
      status: "invalid",
      reason: error instanceof Error ? error.message : "Invalid signature.",
    }
  }
  if (parsed.namespace !== namespace) {
    return { status: "invalid", reason: "The signature namespace is wrong." }
  }
  let valid = false
  try {
    valid = await verifyRaw(
      parsed,
      signedData(
        parsed.namespace,
        parsed.reserved,
        parsed.hashAlgorithm,
        message
      )
    )
  } catch {
    valid = false
  }
  if (!valid) {
    return { status: "invalid", reason: "The signature does not match." }
  }
  const allowed = allowedKeys.some((key) =>
    equalBytes(key.wire, parsed.publicKey.wire)
  )
  if (!allowed) {
    return {
      status: "invalid",
      reason: "The signing key is not one of the sender's keys.",
    }
  }
  return {
    status: "valid",
    fingerprint: sshFingerprint(parsed.publicKey.wire),
    key: parsed.publicKey,
  }
}

/** Decodes the header `sig` field (base64url of the armored signature). */
export function decodeHeaderSignature(sig: string) {
  try {
    return fromUtf8(fromBase64Url(sig))
  } catch {
    throw invalidSignature("The signature is damaged.")
  }
}

export function encodeHeaderSignature(armored: string) {
  return toBase64Url(utf8(armored))
}

function armor(blob: Uint8Array) {
  const body = toBase64(blob).match(/.{1,70}/g) ?? []
  return [BEGIN, ...body, END, ""].join("\n")
}

/** Signs `message` with an Ed25519 key, like `ssh-keygen -Y sign`. */
export function signSshEd25519(
  key: SshEd25519PrivateKey,
  message: Uint8Array,
  namespace = SIGNATURE_NAMESPACE
) {
  const reserved = new Uint8Array(0)
  const data = signedData(namespace, reserved, "sha512", message)
  const signature = ed25519.sign(data, key.seed)
  return armor(
    concatBytes(
      MAGIC,
      sshUint32(1),
      sshString(key.publicKey.wire),
      sshString(namespace),
      sshString(reserved),
      sshString("sha512"),
      sshString(concatBytes(sshString("ssh-ed25519"), sshString(signature)))
    )
  )
}
