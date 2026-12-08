/*
 * bcrypt_pbkdf as used by OpenSSH to protect private keys with a passphrase.
 * Ported from OpenBSD bcrypt_pbkdf.c (Copyright (c) 2013 Ted Unangst, ISC
 * license) and blowfish.c (Copyright 1997 Niels Provos, BSD license).
 */
import { sha512 } from "@noble/hashes/sha2.js"

import {
  BLOWFISH_P,
  BLOWFISH_S0,
  BLOWFISH_S1,
  BLOWFISH_S2,
  BLOWFISH_S3,
} from "./blowfish-constants"

const HASH_SIZE = 32
const BLOCKS = 8
// "OxychromaticBlowfishSwatDynamite"
const MAGIC = new TextEncoder().encode("OxychromaticBlowfishSwatDynamite")

function words(hex: string) {
  const output = new Uint32Array(hex.length / 8)
  for (let index = 0; index < output.length; index += 1) {
    output[index] = Number.parseInt(hex.slice(index * 8, index * 8 + 8), 16)
  }
  return output
}

let initialState: { p: Uint32Array; s: Uint32Array[] } | undefined

function initial() {
  initialState ??= {
    p: words(BLOWFISH_P),
    s: [BLOWFISH_S0, BLOWFISH_S1, BLOWFISH_S2, BLOWFISH_S3].map(words),
  }
  return initialState
}

class Blowfish {
  readonly p: Uint32Array
  readonly s0: Uint32Array
  readonly s1: Uint32Array
  readonly s2: Uint32Array
  readonly s3: Uint32Array
  private readonly block = new Uint32Array(2)

  constructor() {
    const state = initial()
    this.p = state.p.slice()
    this.s0 = state.s[0].slice()
    this.s1 = state.s[1].slice()
    this.s2 = state.s[2].slice()
    this.s3 = state.s[3].slice()
  }

  private f(x: number) {
    return (
      (((this.s0[x >>> 24] + this.s1[(x >>> 16) & 0xff]) ^
        this.s2[(x >>> 8) & 0xff]) +
        this.s3[x & 0xff]) |
      0
    )
  }

  /** Encrypts the two words in `block` in place. */
  encipher(block: Uint32Array, offset = 0) {
    let left = block[offset]
    let right = block[offset + 1]
    left ^= this.p[0]
    for (let index = 1; index < 16; index += 2) {
      right ^= this.f(left) ^ this.p[index]
      left ^= this.f(right) ^ this.p[index + 1]
    }
    block[offset] = right ^ this.p[17]
    block[offset + 1] = left
  }

  expand0State(key: Uint8Array) {
    const cursor = { position: 0 }
    for (let index = 0; index < 18; index += 1) {
      this.p[index] ^= streamToWord(key, cursor)
    }
    const block = this.block
    block[0] = 0
    block[1] = 0
    for (let index = 0; index < 18; index += 2) {
      this.encipher(block)
      this.p[index] = block[0]
      this.p[index + 1] = block[1]
    }
    for (const box of [this.s0, this.s1, this.s2, this.s3]) {
      for (let index = 0; index < 256; index += 2) {
        this.encipher(block)
        box[index] = block[0]
        box[index + 1] = block[1]
      }
    }
  }

  expandState(data: Uint8Array, key: Uint8Array) {
    const keyCursor = { position: 0 }
    for (let index = 0; index < 18; index += 1) {
      this.p[index] ^= streamToWord(key, keyCursor)
    }
    const dataCursor = { position: 0 }
    const block = this.block
    block[0] = 0
    block[1] = 0
    for (let index = 0; index < 18; index += 2) {
      block[0] ^= streamToWord(data, dataCursor)
      block[1] ^= streamToWord(data, dataCursor)
      this.encipher(block)
      this.p[index] = block[0]
      this.p[index + 1] = block[1]
    }
    for (const box of [this.s0, this.s1, this.s2, this.s3]) {
      for (let index = 0; index < 256; index += 2) {
        block[0] ^= streamToWord(data, dataCursor)
        block[1] ^= streamToWord(data, dataCursor)
        this.encipher(block)
        box[index] = block[0]
        box[index + 1] = block[1]
      }
    }
  }
}

function streamToWord(data: Uint8Array, cursor: { position: number }) {
  let word = 0
  for (let index = 0; index < 4; index += 1) {
    if (cursor.position >= data.length) cursor.position = 0
    word = (word << 8) | data[cursor.position]
    cursor.position += 1
  }
  return word >>> 0
}

function bcryptHash(sha2pass: Uint8Array, sha2salt: Uint8Array) {
  const state = new Blowfish()
  state.expandState(sha2salt, sha2pass)
  for (let round = 0; round < 64; round += 1) {
    state.expand0State(sha2salt)
    state.expand0State(sha2pass)
  }

  const cdata = new Uint32Array(BLOCKS)
  const cursor = { position: 0 }
  for (let index = 0; index < BLOCKS; index += 1) {
    cdata[index] = streamToWord(MAGIC, cursor)
  }
  for (let round = 0; round < 64; round += 1) {
    for (let index = 0; index < BLOCKS; index += 2) {
      state.encipher(cdata, index)
    }
  }

  const output = new Uint8Array(HASH_SIZE)
  for (let index = 0; index < BLOCKS; index += 1) {
    output[4 * index + 3] = cdata[index] >>> 24
    output[4 * index + 2] = cdata[index] >>> 16
    output[4 * index + 1] = cdata[index] >>> 8
    output[4 * index] = cdata[index]
  }
  return output
}

/** bcrypt_pbkdf(3) from OpenBSD. */
export function bcryptPbkdf(
  password: Uint8Array,
  salt: Uint8Array,
  rounds: number,
  keyLength: number
): Uint8Array {
  if (
    rounds < 1 ||
    !password.length ||
    !salt.length ||
    keyLength < 1 ||
    keyLength > HASH_SIZE * HASH_SIZE ||
    salt.length > 1 << 20
  ) {
    throw new RangeError("Invalid bcrypt_pbkdf parameters.")
  }

  const key = new Uint8Array(keyLength)
  const stride = Math.ceil(keyLength / HASH_SIZE)
  let amount = Math.ceil(keyLength / stride)
  const sha2pass = sha512(password)
  const countSalt = new Uint8Array(salt.length + 4)
  countSalt.set(salt)
  let remaining = keyLength

  for (let count = 1; remaining > 0; count += 1) {
    countSalt[salt.length] = (count >>> 24) & 0xff
    countSalt[salt.length + 1] = (count >>> 16) & 0xff
    countSalt[salt.length + 2] = (count >>> 8) & 0xff
    countSalt[salt.length + 3] = count & 0xff

    let temp = bcryptHash(sha2pass, sha512(countSalt))
    const output = temp.slice()
    for (let round = 1; round < rounds; round += 1) {
      temp = bcryptHash(sha2pass, sha512(temp))
      for (let index = 0; index < output.length; index += 1) {
        output[index] ^= temp[index]
      }
    }

    amount = Math.min(amount, remaining)
    let index = 0
    for (; index < amount; index += 1) {
      const destination = index * stride + (count - 1)
      if (destination >= keyLength) break
      key[destination] = output[index]
    }
    remaining -= index
  }

  return key
}
