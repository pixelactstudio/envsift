/* Test helpers: keys are generated at runtime and never committed. */
import { ctr } from "@noble/ciphers/aes.js"
import { ed25519 } from "@noble/curves/ed25519.js"
import { randomBytes } from "@noble/hashes/utils.js"

import { bcryptPbkdf } from "./bcrypt-pbkdf"
import { concatBytes, fromBase64Url, toBase64, utf8 } from "./bytes"
import {
  encodeSshEd25519Wire,
  encodeSshRsaWire,
  parseSshPublicKeyWire,
  sshFingerprint,
} from "./keys"
import type { SshEd25519PublicKey, SshRsaPublicKey } from "./keys"
import type {
  SshEd25519PrivateKey,
  SshPrivateKey,
  SshRsaPrivateKey,
} from "./private-keys"
import { sshMpint, sshString, sshUint32 } from "./ssh-wire"

export function generateEd25519Key(
  comment = "test@envsift",
  seed: Uint8Array = randomBytes(32)
): {
  key: SshEd25519PrivateKey // gitleaks:allow
  publicLine: string
} {
  const publicBytes = ed25519.getPublicKey(seed)
  const wire = encodeSshEd25519Wire(publicBytes)
  const publicKey = parseSshPublicKeyWire(wire, comment) as SshEd25519PublicKey
  return {
    key: {
      type: "ssh-ed25519",
      publicKey,
      seed,
      fingerprint: sshFingerprint(wire),
    },
    publicLine: `ssh-ed25519 ${toBase64(wire)} ${comment}`,
  }
}

export async function generateRsaKey(
  bits = 2048,
  comment = "test@envsift"
): Promise<{ key: SshRsaPrivateKey; publicLine: string }> {
  const pair = await crypto.subtle.generateKey(
    {
      name: "RSA-OAEP",
      modulusLength: bits,
      publicExponent: new Uint8Array([1, 0, 1]),
      hash: "SHA-256",
    },
    true,
    ["encrypt", "decrypt"]
  )
  const jwk = await crypto.subtle.exportKey("jwk", pair.privateKey)
  const part = (value: string | undefined) => fromBase64Url(value ?? "")
  const n = part(jwk.n)
  const e = part(jwk.e)
  const wire = encodeSshRsaWire(n, e)
  const publicKey = parseSshPublicKeyWire(wire, comment) as SshRsaPublicKey
  return {
    key: {
      type: "ssh-rsa",
      publicKey,
      n,
      e,
      d: part(jwk.d),
      p: part(jwk.p),
      q: part(jwk.q),
      iqmp: part(jwk.qi),
      fingerprint: sshFingerprint(wire),
    },
    publicLine: `ssh-rsa ${toBase64(wire)} ${comment}`,
  }
}

/** Writes an `openssh-key-v1` file, encrypted with aes256-ctr when given a passphrase. */
export function encodeOpenSshPrivateKey(
  key: SshPrivateKey,
  { passphrase, rounds = 4 }: { passphrase?: string; rounds?: number } = {}
) {
  const check = sshUint32(Math.floor(Math.random() * 0xffffffff))
  const keyData =
    key.type === "ssh-ed25519"
      ? concatBytes(
          sshString("ssh-ed25519"),
          sshString(key.publicKey.publicKey),
          sshString(concatBytes(key.seed, key.publicKey.publicKey))
        )
      : concatBytes(
          sshString("ssh-rsa"),
          sshMpint(key.n),
          sshMpint(key.e),
          sshMpint(key.d),
          sshMpint(key.iqmp),
          sshMpint(key.p),
          sshMpint(key.q)
        )
  const blockSize = passphrase ? 16 : 8
  let body = concatBytes(check, check, keyData, sshString("test@envsift"))
  const padding: number[] = []
  for (let index = 1; (body.length + padding.length) % blockSize; index += 1) {
    padding.push(index)
  }
  body = concatBytes(body, new Uint8Array(padding))

  let cipher = "none"
  let kdf = "none"
  let kdfOptions = new Uint8Array(0)
  if (passphrase) {
    const salt = randomBytes(16)
    const derived = bcryptPbkdf(utf8(passphrase), salt, rounds, 48)
    body = ctr(derived.subarray(0, 32), derived.subarray(32)).encrypt(body)
    cipher = "aes256-ctr"
    kdf = "bcrypt"
    kdfOptions = concatBytes(sshString(salt), sshUint32(rounds))
  }

  const blob = concatBytes(
    utf8("openssh-key-v1\0"),
    sshString(cipher),
    sshString(kdf),
    sshString(kdfOptions),
    sshUint32(1),
    sshString(key.publicKey.wire),
    sshString(body)
  )
  const lines = toBase64(blob).match(/.{1,70}/g) ?? []
  return [
    "-----BEGIN OPENSSH PRIVATE KEY-----", // gitleaks:allow
    ...lines,
    "-----END OPENSSH PRIVATE KEY-----",
    "",
  ].join("\n")
}
