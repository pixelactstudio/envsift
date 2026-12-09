import { expect, it } from "vite-plus/test"

import { EnvsiftCryptoError } from "@envsift/crypto"

import {
  analyticsErrorCode,
  errorMessage,
  isCryptoError,
  shortFingerprint,
} from "./share"

it("maps crypto errors to coarse analytics codes", () => {
  const notFound = new EnvsiftCryptoError("github_not_found", "No such user")
  const badLink = new EnvsiftCryptoError("invalid_payload", "Bad link")

  expect(analyticsErrorCode(notFound, "encrypt_failed")).toBe("lookup_failed")
  expect(analyticsErrorCode(badLink, "decrypt_failed")).toBe("invalid_link")
  expect(analyticsErrorCode(new Error("x"), "decrypt_failed")).toBe(
    "decrypt_failed"
  )
  expect(isCryptoError(notFound, "github_not_found")).toBe(true)
})

it("shows crypto error messages but hides unexpected ones", () => {
  const known = new EnvsiftCryptoError("wrong_passphrase", "Wrong passphrase.")

  expect(errorMessage(known, "Fallback")).toBe("Wrong passphrase.")
  expect(errorMessage(new Error("internal detail"), "Fallback")).toBe(
    "Fallback"
  )
})

it("shortens long fingerprints", () => {
  const fingerprint = "SHA256:abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG"

  expect(shortFingerprint(fingerprint)).toBe("SHA256:abcdefghijk…BCDEFG")
  expect(shortFingerprint("age1short")).toBe("age1short")
})
