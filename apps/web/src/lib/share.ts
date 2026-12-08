import type { CryptoErrorCode } from "@envsift/crypto"

import type { ToolErrorCode } from "@/lib/analytics"

/** Crypto code is only loaded on the sharing routes, when it is needed. */
export function loadCrypto() {
  return import("@envsift/crypto")
}

function errorCode(error: unknown): CryptoErrorCode | undefined {
  if (!error || typeof error !== "object" || !("code" in error)) return
  const { code } = error as { code: unknown }
  return typeof code === "string" ? (code as CryptoErrorCode) : undefined
}

export function errorMessage(error: unknown, fallback: string) {
  return errorCode(error) && error instanceof Error ? error.message : fallback
}

export function isCryptoError(error: unknown, code: CryptoErrorCode) {
  return errorCode(error) === code
}

/** Maps a crypto error to the coarse analytics code (never the message). */
export function analyticsErrorCode(
  error: unknown,
  fallback: ToolErrorCode
): ToolErrorCode {
  const code = errorCode(error)
  if (!code) return fallback
  if (code.startsWith("github_") || code === "invalid_username") {
    return "lookup_failed"
  }
  if (code === "invalid_payload" || code === "invalid_request") {
    return "invalid_link"
  }
  return fallback
}

export function downloadBlob(data: BlobPart, filename: string, type: string) {
  const url = URL.createObjectURL(new Blob([data], { type }))
  const anchor = document.createElement("a")
  anchor.href = url
  anchor.download = filename
  anchor.click()
  URL.revokeObjectURL(url)
}

/** Shortens long identifiers for display: `SHA256:abcd…wxyz`. */
export function shortFingerprint(fingerprint: string) {
  return fingerprint.length > 28
    ? `${fingerprint.slice(0, 18)}…${fingerprint.slice(-6)}`
    : fingerprint
}

export function readHash() {
  return typeof window === "undefined" ? "" : window.location.hash.slice(1)
}
