import { concatBytes, fromUtf8, utf8 } from "./bytes"
import { EnvsiftCryptoError } from "./errors"

/** Reads the SSH wire format (RFC 4251 section 5). */
export class SshReader {
  private readonly bytes: Uint8Array
  private offset = 0

  constructor(bytes: Uint8Array) {
    this.bytes = bytes
  }

  get remaining() {
    return this.bytes.length - this.offset
  }

  take(length: number): Uint8Array {
    if (length < 0 || this.offset + length > this.bytes.length) {
      throw new EnvsiftCryptoError("invalid_key", "The key data is truncated.")
    }
    const value = this.bytes.subarray(this.offset, this.offset + length)
    this.offset += length
    return value
  }

  uint32() {
    const [a, b, c, d] = this.take(4)
    return ((a << 24) | (b << 16) | (c << 8) | d) >>> 0
  }

  string(): Uint8Array {
    return this.take(this.uint32())
  }

  text() {
    try {
      return fromUtf8(this.string())
    } catch {
      throw new EnvsiftCryptoError("invalid_key", "The key data is malformed.")
    }
  }

  /** An mpint as unsigned big-endian bytes. */
  mpint(): Uint8Array {
    const value = this.string()
    let start = 0
    while (start < value.length && value[start] === 0) start += 1
    return value.subarray(start)
  }
}

export function sshUint32(value: number) {
  return new Uint8Array([
    (value >>> 24) & 0xff,
    (value >>> 16) & 0xff,
    (value >>> 8) & 0xff,
    value & 0xff,
  ])
}

export function sshString(value: Uint8Array | string) {
  const bytes = typeof value === "string" ? utf8(value) : value
  return concatBytes(sshUint32(bytes.length), bytes)
}

/** Encodes unsigned big-endian bytes as an mpint. */
export function sshMpint(value: Uint8Array) {
  let start = 0
  while (start < value.length && value[start] === 0) start += 1
  const trimmed = value.subarray(start)
  return sshString(
    trimmed.length && trimmed[0] & 0x80
      ? concatBytes(new Uint8Array([0]), trimmed)
      : trimmed
  )
}
