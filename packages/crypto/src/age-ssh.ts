/*
 * The age `ssh-ed25519` and `ssh-rsa` recipient types, implemented as in
 * filippo.io/age/agessh so files interoperate with `age -R ~/.ssh/id.pub`
 * and `age -d -i ~/.ssh/id_ed25519`.
 */
import { chacha20poly1305 } from "@noble/ciphers/chacha.js"
import { ed25519, x25519 } from "@noble/curves/ed25519.js"
import { hkdf } from "@noble/hashes/hkdf.js"
import { sha256 } from "@noble/hashes/sha2.js"
import { randomBytes } from "@noble/hashes/utils.js"
import { Stanza } from "age-encryption"
import type { Identity, Recipient } from "age-encryption"

import {
  bigIntToBytes,
  bytesToBigInt,
  concatBytes,
  fromBase64,
  own,
  toBase64NoPad,
  toBase64Url,
  utf8,
} from "./bytes"
import { EnvsiftCryptoError } from "./errors"
import { sshKeyTag } from "./keys"
import type { SshEd25519PublicKey, SshRsaPublicKey } from "./keys"
import type { SshEd25519PrivateKey, SshRsaPrivateKey } from "./private-keys"

const ED25519_LABEL = utf8("age-encryption.org/v1/ssh-ed25519")
const RSA_LABEL = utf8("age-encryption.org/v1/ssh-rsa")
const FILE_KEY_SIZE = 16
const ZERO_NONCE = new Uint8Array(12)

function ed25519Tweak(wire: Uint8Array) {
  return hkdf(sha256, new Uint8Array(0), wire, ED25519_LABEL, 32)
}

export class SshEd25519Recipient implements Recipient {
  private readonly wire: Uint8Array
  private readonly theirKey: Uint8Array
  private readonly tag: string

  constructor(key: SshEd25519PublicKey) {
    this.wire = key.wire
    this.theirKey = ed25519.utils.toMontgomery(key.publicKey)
    this.tag = sshKeyTag(key.wire)
  }

  wrapFileKey(fileKey: Uint8Array): Stanza[] {
    const ephemeral = randomBytes(32)
    const share = x25519.scalarMultBase(ephemeral)
    const shared = x25519.scalarMult(
      ed25519Tweak(this.wire),
      x25519.scalarMult(ephemeral, this.theirKey)
    )
    const salt = concatBytes(share, this.theirKey)
    const key = hkdf(sha256, shared, salt, ED25519_LABEL, 32)
    const body = chacha20poly1305(key, ZERO_NONCE).encrypt(fileKey)
    return [new Stanza(["ssh-ed25519", this.tag, toBase64NoPad(share)], body)]
  }
}

export class SshEd25519Identity implements Identity {
  private readonly wire: Uint8Array
  private readonly ourKey: Uint8Array
  private readonly secret: Uint8Array
  private readonly tag: string

  constructor(key: SshEd25519PrivateKey) {
    this.wire = key.publicKey.wire
    this.ourKey = ed25519.utils.toMontgomery(key.publicKey.publicKey)
    this.secret = ed25519.utils.toMontgomerySecret(key.seed)
    this.tag = sshKeyTag(key.publicKey.wire)
  }

  unwrapFileKey(stanzas: Stanza[]): Uint8Array | null {
    for (const stanza of stanzas) {
      const [type, tag, encodedShare] = stanza.args
      if (type !== "ssh-ed25519" || tag !== this.tag) continue
      if (stanza.args.length !== 3 || !encodedShare) {
        throw new EnvsiftCryptoError(
          "invalid_payload",
          "Invalid ssh-ed25519 recipient stanza."
        )
      }
      const share = fromBase64(encodedShare)
      if (share.length !== 32 || stanza.body.length !== FILE_KEY_SIZE + 16) {
        throw new EnvsiftCryptoError(
          "invalid_payload",
          "Invalid ssh-ed25519 recipient stanza."
        )
      }
      let shared: Uint8Array
      try {
        shared = x25519.scalarMult(
          ed25519Tweak(this.wire),
          x25519.scalarMult(this.secret, share)
        )
      } catch {
        continue
      }
      const salt = concatBytes(share, this.ourKey)
      const key = hkdf(sha256, shared, salt, ED25519_LABEL, 32)
      try {
        return chacha20poly1305(key, ZERO_NONCE).decrypt(stanza.body)
      } catch {
        continue
      }
    }
    return null
  }
}

function rsaAlgorithm() {
  return { name: "RSA-OAEP", hash: "SHA-256" } as const
}

export class SshRsaRecipient implements Recipient {
  private readonly key: SshRsaPublicKey
  private readonly tag: string

  constructor(key: SshRsaPublicKey) {
    this.key = key
    this.tag = sshKeyTag(key.wire)
  }

  async wrapFileKey(fileKey: Uint8Array): Promise<Stanza[]> {
    const publicKey = await crypto.subtle.importKey(
      "jwk",
      {
        kty: "RSA",
        n: toBase64Url(this.key.n),
        e: toBase64Url(this.key.e),
        ext: true,
      },
      rsaAlgorithm(),
      false,
      ["encrypt"]
    )
    const body = await crypto.subtle.encrypt(
      { name: "RSA-OAEP", label: own(RSA_LABEL) },
      publicKey,
      own(fileKey)
    )
    return [new Stanza(["ssh-rsa", this.tag], new Uint8Array(body))]
  }
}

export class SshRsaIdentity implements Identity {
  private readonly key: SshRsaPrivateKey
  private readonly tag: string
  private cryptoKey: Promise<CryptoKey> | undefined

  constructor(key: SshRsaPrivateKey) {
    this.key = key
    this.tag = sshKeyTag(key.publicKey.wire)
  }

  private privateKey() {
    const { n, e, d, p, q, iqmp } = this.key
    const dValue = bytesToBigInt(d)
    this.cryptoKey ??= crypto.subtle.importKey(
      "jwk",
      {
        kty: "RSA",
        n: toBase64Url(n),
        e: toBase64Url(e),
        d: toBase64Url(d),
        p: toBase64Url(p),
        q: toBase64Url(q),
        dp: toBase64Url(bigIntToBytes(dValue % (bytesToBigInt(p) - 1n))),
        dq: toBase64Url(bigIntToBytes(dValue % (bytesToBigInt(q) - 1n))),
        qi: toBase64Url(iqmp),
        ext: true,
      },
      rsaAlgorithm(),
      false,
      ["decrypt"]
    )
    return this.cryptoKey
  }

  async unwrapFileKey(stanzas: Stanza[]): Promise<Uint8Array | null> {
    for (const stanza of stanzas) {
      const [type, tag] = stanza.args
      if (type !== "ssh-rsa" || tag !== this.tag) continue
      if (stanza.args.length !== 2) {
        throw new EnvsiftCryptoError(
          "invalid_payload",
          "Invalid ssh-rsa recipient stanza."
        )
      }
      try {
        const fileKey = await crypto.subtle.decrypt(
          { name: "RSA-OAEP", label: own(RSA_LABEL) },
          await this.privateKey(),
          own(stanza.body)
        )
        if (fileKey.byteLength === FILE_KEY_SIZE) return new Uint8Array(fileKey)
      } catch {
        // A colliding tag from another key; keep looking.
      }
    }
    return null
  }
}
