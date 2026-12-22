import {
  Decrypter,
  Encrypter,
  armor,
  identityToRecipient,
} from "age-encryption"

import {
  SshEd25519Identity,
  SshEd25519Recipient,
  SshRsaIdentity,
  SshRsaRecipient,
} from "./age-ssh"
import { fromUtf8, startsWithBytes, utf8 } from "./bytes"
import { EnvsiftCryptoError, isEnvsiftCryptoError } from "./errors"
import type { Recipient } from "./keys"
import { parseSshPrivateKey } from "./private-keys"
import type { SshPrivateKey } from "./private-keys"

export const AGE_MAGIC = utf8("age-encryption.org/v1\n")
const ARMOR_BEGIN = "-----BEGIN AGE ENCRYPTED FILE-----"

export type DecryptionIdentity =
  | { kind: "ssh"; key: SshPrivateKey; fingerprint: string }
  | { kind: "age"; secret: string; recipient: string; fingerprint: string }

/** Encrypts UTF-8 text to every recipient as a binary age file. */
export function encryptText(
  plaintext: string,
  recipients: readonly Recipient[]
): Promise<Uint8Array> {
  return encryptBytes(utf8(plaintext), recipients)
}

/** Encrypts bytes to every recipient as a binary age file. */
export async function encryptBytes(
  plaintext: Uint8Array<ArrayBuffer>,
  recipients: readonly Recipient[]
): Promise<Uint8Array> {
  if (!recipients.length) {
    throw new EnvsiftCryptoError(
      "no_recipients",
      "Add at least one recipient with a supported key."
    )
  }
  const encrypter = new Encrypter()
  for (const recipient of recipients) {
    if (recipient.kind === "age") {
      encrypter.addRecipient(recipient.recipient)
    } else if (recipient.key.type === "ssh-ed25519") {
      encrypter.addRecipient(new SshEd25519Recipient(recipient.key))
    } else {
      encrypter.addRecipient(new SshRsaRecipient(recipient.key))
    }
  }
  return encrypter.encrypt(plaintext)
}

/**
 * Parses a private key file: an OpenSSH ed25519/rsa key (optionally
 * passphrase-protected) or an age identity (`AGE-SECRET-KEY-1...`).
 */
export async function parseIdentity(
  text: string,
  passphrase?: string
): Promise<DecryptionIdentity> {
  const ageSecret = text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .find((line) => line.startsWith("AGE-SECRET-KEY-1"))
  if (ageSecret) {
    try {
      const recipient = await identityToRecipient(ageSecret)
      return {
        kind: "age",
        secret: ageSecret,
        recipient,
        fingerprint: recipient,
      }
    } catch {
      throw new EnvsiftCryptoError("invalid_key", "Invalid age identity.")
    }
  }
  const key = parseSshPrivateKey(text, passphrase)
  return { kind: "ssh", key, fingerprint: key.fingerprint }
}

/** Normalizes binary or ASCII-armored age input to binary. */
export function toAgeBinary(input: Uint8Array | string): Uint8Array {
  if (typeof input === "string") {
    if (input.trimStart().startsWith(ARMOR_BEGIN)) {
      try {
        return armor.decode(input.trim() + "\n")
      } catch {
        throw new EnvsiftCryptoError(
          "invalid_payload",
          "The armored age file is damaged."
        )
      }
    }
    return toAgeBinary(utf8(input))
  }
  if (startsWithBytes(input, AGE_MAGIC)) return input
  const head = new TextDecoder().decode(input.subarray(0, 64))
  if (head.trimStart().startsWith(ARMOR_BEGIN)) {
    return toAgeBinary(new TextDecoder().decode(input))
  }
  throw new EnvsiftCryptoError("invalid_payload", "That is not an age file.")
}

/** Decrypts an age file to UTF-8 text with the given identity. */
export async function decryptText(
  file: Uint8Array,
  identity: DecryptionIdentity
): Promise<string> {
  const plaintext = await decryptBytes(file, identity)
  try {
    return fromUtf8(plaintext)
  } catch {
    throw new EnvsiftCryptoError(
      "decrypt_failed",
      "The decrypted payload is not UTF-8 text."
    )
  }
}

/** Decrypts an age file with the given identity. */
export async function decryptBytes(
  file: Uint8Array,
  identity: DecryptionIdentity
): Promise<Uint8Array> {
  const decrypter = new Decrypter()
  if (identity.kind === "age") {
    decrypter.addIdentity(identity.secret)
  } else if (identity.key.type === "ssh-ed25519") {
    decrypter.addIdentity(new SshEd25519Identity(identity.key))
  } else {
    decrypter.addIdentity(new SshRsaIdentity(identity.key))
  }

  try {
    return await decrypter.decrypt(file)
  } catch (error) {
    if (isEnvsiftCryptoError(error)) throw error
    const message = error instanceof Error ? error.message : ""
    if (message.includes("no identity matched")) {
      throw new EnvsiftCryptoError(
        "no_matching_key",
        "This key is not one of the recipients."
      )
    }
    throw new EnvsiftCryptoError(
      "decrypt_failed",
      "The payload could not be decrypted. It may be damaged."
    )
  }
}
