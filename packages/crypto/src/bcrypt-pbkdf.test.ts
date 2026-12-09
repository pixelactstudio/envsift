import { bytesToHex } from "@noble/hashes/utils.js"
import { expect, it } from "vite-plus/test"

import { bcryptPbkdf } from "./bcrypt-pbkdf"
import { utf8 } from "./bytes"

it("matches the published bcrypt_pbkdf test vector", () => {
  const key = bcryptPbkdf(utf8("password"), utf8("salt"), 4, 32)

  expect(bytesToHex(key)).toBe(
    "5bbf0cc293587f1c3635555c27796598d47e579071bf427e9d8fbe842aba34d9"
  )
})

it("derives keys longer than one hash block", () => {
  const salt = utf8("0123456789abcdef")
  const key = bcryptPbkdf(utf8("hunter2"), salt, 2, 48)
  const again = bcryptPbkdf(utf8("hunter2"), salt, 2, 48)
  const other = bcryptPbkdf(utf8("hunter3"), salt, 2, 48)

  expect(key).toHaveLength(48)
  expect(again).toEqual(key)
  expect(other).not.toEqual(key)
})

it("rejects invalid parameters", () => {
  expect(() => bcryptPbkdf(utf8("x"), utf8("salt"), 0, 32)).toThrow(RangeError)
  expect(() => bcryptPbkdf(utf8(""), utf8("salt"), 4, 32)).toThrow(RangeError)
})
