export type CryptoErrorCode =
  | "invalid_payload"
  | "invalid_key"
  | "unsupported_key"
  | "passphrase_required"
  | "wrong_passphrase"
  | "no_recipients"
  | "no_matching_key"
  | "decrypt_failed"
  | "expired"
  | "invalid_username"
  | "github_not_found"
  | "github_rate_limited"
  | "github_failed"
  | "invalid_signature"
  | "invalid_request"

/** An error with a stable code that callers can map to copy or analytics. */
export class EnvsiftCryptoError extends Error {
  readonly code: CryptoErrorCode

  constructor(code: CryptoErrorCode, message: string) {
    super(message)
    this.name = "EnvsiftCryptoError"
    this.code = code
  }
}

export function isEnvsiftCryptoError(
  error: unknown
): error is EnvsiftCryptoError {
  return error instanceof EnvsiftCryptoError
}
