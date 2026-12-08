import { cbc, ctr } from "@noble/ciphers/aes.js"

import { bcryptPbkdf } from "./bcrypt-pbkdf"
import { equalBytes, fromBase64, fromUtf8, utf8 } from "./bytes"
import { EnvsiftCryptoError } from "./errors"
import { MIN_RSA_BITS, parseSshPublicKeyWire, sshFingerprint } from "./keys"
import type { SshEd25519PublicKey, SshRsaPublicKey } from "./keys"
import { SshReader } from "./ssh-wire"

export type SshEd25519PrivateKey = {
  type: "ssh-ed25519"
  publicKey: SshEd25519PublicKey
  /** The 32-byte Ed25519 seed. */
  seed: Uint8Array
  fingerprint: string
}

export type SshRsaPrivateKey = {
  type: "ssh-rsa"
  publicKey: SshRsaPublicKey
  n: Uint8Array
  e: Uint8Array
  d: Uint8Array
  p: Uint8Array
  q: Uint8Array
  iqmp: Uint8Array
  fingerprint: string
}

export type SshPrivateKey = SshEd25519PrivateKey | SshRsaPrivateKey // gitleaks:allow

const MAGIC = utf8("openssh-key-v1\0")
const BEGIN = "-----BEGIN OPENSSH PRIVATE KEY-----" // gitleaks:allow
const END = "-----END OPENSSH PRIVATE KEY-----"

type CipherSpec = {
  keyLength: number
  ivLength: number
  decrypt: (key: Uint8Array, iv: Uint8Array, data: Uint8Array) => Uint8Array
}

const CIPHERS: Partial<Record<string, CipherSpec>> = {
  "aes128-ctr": aesCtr(16),
  "aes192-ctr": aesCtr(24),
  "aes256-ctr": aesCtr(32),
  "aes128-cbc": aesCbc(16),
  "aes192-cbc": aesCbc(24),
  "aes256-cbc": aesCbc(32),
}

function aesCtr(keyLength: number): CipherSpec {
  return {
    keyLength,
    ivLength: 16,
    decrypt: (key, iv, data) => ctr(key, iv).decrypt(data),
  }
}

function aesCbc(keyLength: number): CipherSpec {
  return {
    keyLength,
    ivLength: 16,
    decrypt: (key, iv, data) =>
      cbc(key, iv, { disablePadding: true }).decrypt(data),
  }
}

function pemBody(text: string) {
  const start = text.indexOf(BEGIN)
  const end = start < 0 ? -1 : text.indexOf(END, start)
  return end < 0 ? undefined : text.slice(start + BEGIN.length, end)
}

function decodeOpenSshKey(text: string) {
  const body = pemBody(text)
  if (body === undefined) {
    if (/-----BEGIN (RSA |EC |ENCRYPTED )?PRIVATE KEY-----/.test(text)) {
      throw new EnvsiftCryptoError(
        "unsupported_key",
        "This key uses the old PEM format. Convert it with: ssh-keygen -p -o -f <key file>"
      )
    }
    throw new EnvsiftCryptoError(
      "invalid_key",
      "That is not an OpenSSH private key."
    )
  }
  let data: Uint8Array
  try {
    data = fromBase64(body)
  } catch {
    throw new EnvsiftCryptoError("invalid_key", "The private key is damaged.")
  }
  if (!equalBytes(data.subarray(0, MAGIC.length), MAGIC)) {
    throw new EnvsiftCryptoError(
      "invalid_key",
      "That is not an OpenSSH private key."
    )
  }
  const reader = new SshReader(data.subarray(MAGIC.length))
  const cipher = reader.text()
  const kdf = reader.text()
  const kdfOptions = reader.string()
  const count = reader.uint32()
  if (count !== 1) {
    throw new EnvsiftCryptoError(
      "unsupported_key",
      "Key files with more than one key are not supported."
    )
  }
  const publicWire = reader.string()
  const secret = reader.string()
  return { cipher, kdf, kdfOptions, publicWire, secret }
}

/** Whether an OpenSSH private key file needs a passphrase. */
export function isEncryptedPrivateKey(text: string) {
  if (pemBody(text) === undefined) return false
  try {
    return decodeOpenSshKey(text).cipher !== "none"
  } catch {
    return false
  }
}

/**
 * Parses an OpenSSH private key (`-----BEGIN OPENSSH PRIVATE KEY-----`),
 * decrypting it with bcrypt-pbkdf when it is passphrase-protected.
 */
export function parseSshPrivateKey(
  text: string,
  passphrase?: string
): SshPrivateKey {
  const { cipher, kdf, kdfOptions, publicWire, secret } = decodeOpenSshKey(text)
  let plain = secret
  if (cipher !== "none") {
    if (!passphrase) {
      throw new EnvsiftCryptoError(
        "passphrase_required",
        "This key is protected with a passphrase."
      )
    }
    const spec = CIPHERS[cipher]
    if (kdf !== "bcrypt" || !spec) {
      throw new EnvsiftCryptoError(
        "unsupported_key",
        `Keys encrypted with ${cipher} are not supported. Re-encrypt with: ssh-keygen -p -Z aes256-ctr -f <key file>`
      )
    }
    const options = new SshReader(kdfOptions)
    const salt = options.string()
    const rounds = options.uint32()
    const derived = bcryptPbkdf(
      utf8(passphrase),
      salt,
      rounds,
      spec.keyLength + spec.ivLength
    )
    if (secret.length % 16 !== 0) {
      throw new EnvsiftCryptoError("invalid_key", "The private key is damaged.")
    }
    plain = spec.decrypt(
      derived.subarray(0, spec.keyLength),
      derived.subarray(spec.keyLength),
      secret
    )
  }

  const reader = new SshReader(plain)
  const check1 = reader.uint32()
  const check2 = reader.uint32()
  if (check1 !== check2) {
    throw new EnvsiftCryptoError(
      cipher === "none" ? "invalid_key" : "wrong_passphrase",
      cipher === "none"
        ? "The private key is damaged."
        : "The passphrase is not correct."
    )
  }

  const publicKey = parseSshPublicKeyWire(publicWire)
  const type = reader.text()
  if (type !== publicKey.type) {
    throw new EnvsiftCryptoError("invalid_key", "The private key is damaged.")
  }
  const fingerprint = sshFingerprint(publicWire)

  if (publicKey.type === "ssh-ed25519") {
    const embeddedPublic = reader.string()
    const privateBytes = reader.string()
    readComment(reader)
    if (
      privateBytes.length !== 64 ||
      !equalBytes(embeddedPublic, publicKey.publicKey) ||
      !equalBytes(privateBytes.subarray(32), publicKey.publicKey)
    ) {
      throw new EnvsiftCryptoError("invalid_key", "The private key is damaged.")
    }
    return {
      type: "ssh-ed25519",
      publicKey,
      seed: privateBytes.slice(0, 32),
      fingerprint,
    }
  }

  const n = reader.mpint()
  const e = reader.mpint()
  const d = reader.mpint()
  const iqmp = reader.mpint()
  const p = reader.mpint()
  const q = reader.mpint()
  readComment(reader)
  if (!equalBytes(n, publicKey.n) || !equalBytes(e, publicKey.e)) {
    throw new EnvsiftCryptoError("invalid_key", "The private key is damaged.")
  }
  if (publicKey.bits < MIN_RSA_BITS) {
    throw new EnvsiftCryptoError(
      "unsupported_key",
      `RSA keys need at least ${MIN_RSA_BITS} bits.`
    )
  }
  return {
    type: "ssh-rsa",
    publicKey,
    n: n.slice(),
    e: e.slice(),
    d: d.slice(),
    p: p.slice(),
    q: q.slice(),
    iqmp: iqmp.slice(),
    fingerprint,
  }
}

function readComment(reader: SshReader) {
  try {
    return fromUtf8(reader.string())
  } catch {
    return ""
  }
}
