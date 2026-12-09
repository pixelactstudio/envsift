/*
 * Interop with the real `age` and `ssh-keygen` binaries. CI installs both;
 * locally the suite is skipped when either is missing.
 */
import { execFileSync, spawnSync } from "node:child_process"
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { afterAll, beforeAll, describe, expect, it } from "vite-plus/test"

import { decryptText, encryptText, parseIdentity, toAgeBinary } from "./age"
import { utf8 } from "./bytes"
import { parseRecipient, parseSshPublicKey, sshFingerprint } from "./keys"
import { parseSshPrivateKey } from "./private-keys"
import { signSshEd25519, verifySshSignature } from "./sshsig"

function available(command: string) {
  const result = spawnSync(command, ["-h"], { stdio: "pipe" })
  return !result.error
}

const missing = ["age", "age-keygen", "ssh-keygen"].filter(
  (command) => !available(command)
)
if (missing.length) {
  console.warn(`Skipping age interop tests: ${missing.join(", ")} not found.`)
}

const ENV = "DATABASE_URL=postgres://user:pass@db:5432/app\nTOKEN=abc def\n"

describe.skipIf(missing.length > 0)("interop with age and ssh-keygen", () => {
  let dir = ""

  beforeAll(() => {
    dir = mkdtempSync(join(tmpdir(), "envsift-crypto-"))
  })

  afterAll(() => {
    if (dir) rmSync(dir, { recursive: true, force: true })
  })

  function path(name: string) {
    return join(dir, name)
  }

  function sshKeygen(name: string, type: string, passphrase = "") {
    const args = ["-q", "-t", type, "-N", passphrase, "-C", "ci@envsift"]
    if (type === "rsa") args.push("-b", "3072")
    execFileSync("ssh-keygen", [...args, "-f", path(name)])
    return {
      privateKey: readFileSync(path(name), "utf8"),
      publicLine: readFileSync(`${path(name)}.pub`, "utf8").trim(),
    }
  }

  function ageDecrypt(file: Uint8Array, identityPath: string) {
    const input = path("payload.age")
    writeFileSync(input, file)
    return execFileSync("age", ["-d", "-i", identityPath, input], {
      encoding: "utf8",
    })
  }

  function ageEncrypt(args: string[], armor = false) {
    writeFileSync(path("plain.env"), ENV)
    execFileSync("age", [
      ...(armor ? ["-a"] : []),
      ...args,
      "-o",
      path("cli.age"),
      path("plain.env"),
    ])
    return armor
      ? readFileSync(path("cli.age"), "utf8")
      : new Uint8Array(readFileSync(path("cli.age")))
  }

  for (const type of ["ed25519", "rsa"] as const) {
    it(`TS encrypts to ssh-${type} and age -d decrypts`, async () => {
      const { publicLine } = sshKeygen(`ts-${type}`, type)
      const file = await encryptText(ENV, [parseRecipient(publicLine)])

      expect(ageDecrypt(file, path(`ts-${type}`))).toBe(ENV)
    })

    it(`age -R encrypts to ssh-${type} and TS decrypts`, async () => {
      const { privateKey } = sshKeygen(`cli-${type}`, type)
      const file = ageEncrypt(["-R", `${path(`cli-${type}`)}.pub`])

      const identity = await parseIdentity(privateKey)
      expect(typeof file).not.toBe("string")
      await expect(decryptText(file as Uint8Array, identity)).resolves.toBe(ENV)
    })

    it(`reads passphrase-protected ${type} keys from ssh-keygen`, () => {
      const { privateKey, publicLine } = sshKeygen(
        `locked-${type}`,
        type,
        "correct horse battery"
      )
      const expected = parseSshPublicKey(publicLine)

      const key = parseSshPrivateKey(privateKey, "correct horse battery")
      expect(key.fingerprint).toBe(sshFingerprint(expected.wire))
      expect(() => parseSshPrivateKey(privateKey, "wrong")).toThrow(
        /not correct/
      )
    })
  }

  it("matches ssh-keygen fingerprints", () => {
    const { publicLine } = sshKeygen("fingerprint", "ed25519")
    const output = execFileSync(
      "ssh-keygen",
      ["-l", "-E", "sha256", "-f", `${path("fingerprint")}.pub`],
      { encoding: "utf8" }
    )

    expect(output.split(" ")[1]).toBe(parseRecipient(publicLine).fingerprint)
  })

  it("interoperates with age X25519 identities", async () => {
    execFileSync("age-keygen", ["-o", path("identity.txt")], { stdio: "pipe" })
    const identityText = readFileSync(path("identity.txt"), "utf8")
    const recipient = identityText.match(/age1[0-9a-z]+/)?.[0] ?? ""

    const file = await encryptText(ENV, [parseRecipient(recipient)])
    expect(ageDecrypt(file, path("identity.txt"))).toBe(ENV)

    const armored = ageEncrypt(["-r", recipient], true)
    const identity = await parseIdentity(identityText)
    await expect(decryptText(toAgeBinary(armored), identity)).resolves.toBe(ENV)
  })

  it("verifies and makes SSHSIG signatures like ssh-keygen", async () => {
    const { privateKey, publicLine } = sshKeygen("signer", "ed25519")
    const message = utf8("age-encryption.org/v1\nsigned bytes")
    writeFileSync(path("message.bin"), message)
    execFileSync("ssh-keygen", [
      "-Y",
      "sign",
      "-f",
      path("signer"),
      "-n",
      "envsift",
      path("message.bin"),
    ])
    const armored = readFileSync(`${path("message.bin")}.sig`, "utf8")
    const publicKey = parseSshPublicKey(publicLine)

    await expect(
      verifySshSignature({ armored, message, allowedKeys: [publicKey] })
    ).resolves.toMatchObject({ status: "valid" })

    const key = parseSshPrivateKey(privateKey)
    if (key.type !== "ssh-ed25519") throw new Error("expected ed25519")
    writeFileSync(path("ts.sig"), signSshEd25519(key, message))
    const check = spawnSync(
      "ssh-keygen",
      ["-Y", "check-novalidate", "-n", "envsift", "-s", path("ts.sig")],
      { input: message }
    )
    expect(check.status).toBe(0)
  })
})
