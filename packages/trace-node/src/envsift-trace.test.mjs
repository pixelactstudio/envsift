import { spawnSync } from "node:child_process"
import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs"
import { tmpdir } from "node:os"
import path from "node:path"
import process from "node:process"
import { afterEach, describe, expect, it } from "vite-plus/test"

import {
  callerFromSites,
  createEnvProxy,
  createRecorder,
  envFileKeys,
  packageFromPath,
} from "./envsift-trace.mjs"

const HOOK_URL = new URL("./envsift-trace.mjs", import.meta.url).href

function site(file, line) {
  return { getFileName: () => file, getLineNumber: () => line }
}

describe("packageFromPath", () => {
  it("maps stack frame files to the app or a package", () => {
    const cases = [
      ["/srv/app/src/server.js", "app"],
      ["file:///srv/app/src/main.mjs", "app"],
      ["/srv/app/node_modules/dotenv/lib/main.js", "dotenv"],
      ["/srv/app/node_modules/@next/env/dist/index.js", "@next/env"],
      [
        "/srv/app/node_modules/.pnpm/dotenv@16.4.5/node_modules/dotenv/main.js",
        "dotenv",
      ],
      ["C:\\app\\node_modules\\@prisma\\client\\index.js", "@prisma/client"],
      ["node:internal/modules/cjs/loader", null],
      ["", null],
    ]
    for (const [file, owner] of cases) {
      expect(packageFromPath(file)).toBe(owner)
    }
  })
})

describe("callerFromSites", () => {
  it("skips Node.js internals and keeps app locations", () => {
    const internal = site("node:internal/modules/cjs/loader", 10)
    const dependency = site("/srv/app/node_modules/fake-pkg/index.js", 2)
    expect(callerFromSites([internal, dependency])).toEqual({
      by: "fake-pkg",
    })
    const app = site(path.join(process.cwd(), "src", "main.js"), 7)
    const caller = callerFromSites([internal, app])
    expect(caller).toEqual({ by: "app", file: "src/main.js", line: 7 })
    expect(callerFromSites([internal])).toEqual({ by: "node" })
  })
})

describe("envFileKeys", () => {
  it("lists names without values", () => {
    const text = 'A=1\nexport B="multi\nC=inside\n"\n# D=1\nE = x\n1F=2\nA=3'
    expect(envFileKeys(text)).toEqual(["A", "B", "E"])
  })
})

describe("createRecorder", () => {
  it("writes the first event and flushes repeats as counts", () => {
    const lines = []
    const recorder = createRecorder("unused", {
      append: (text) => lines.push(...text.trim().split("\n")),
      now: () => 5,
      pid: 7,
    })
    const caller = { by: "app", file: "src/a.js", line: 3 }
    recorder.record("read", "PORT", caller)
    recorder.record("read", "PORT", caller)
    recorder.record("read", "PORT", caller)
    recorder.record("enumerate", undefined, { by: "dotenv" })
    recorder.flush()
    recorder.flush()
    recorder.load(".env", { by: "dotenv" }, ["PORT"])
    const events = lines.map((line) => JSON.parse(line))
    expect(events).toEqual([
      {
        t: "read",
        var: "PORT",
        by: "app",
        file: "src/a.js",
        line: 3,
        runtime: "node",
        pid: 7,
        ts: 5,
      },
      { t: "enumerate", by: "dotenv", runtime: "node", pid: 7, ts: 5 },
      {
        t: "read",
        var: "PORT",
        by: "app",
        runtime: "node",
        pid: 7,
        ts: 5,
        n: 2,
      },
      {
        t: "load",
        by: "dotenv",
        file: ".env",
        runtime: "node",
        pid: 7,
        ts: 5,
        keys: ["PORT"],
      },
    ])
  })
})

describe("createEnvProxy", () => {
  const names = ["ENVSIFT_TEST_A", "ENVSIFT_TEST_B", "ENVSIFT_TEST_NUM"]

  afterEach(() => {
    for (const name of names) {
      delete process.env[name]
    }
  })

  function traced() {
    const events = []
    const recorder = {
      record: (kind, name, caller) => events.push([kind, name, caller.by]),
      load: () => {},
      flush: () => {},
    }
    const proxy = createEnvProxy(process.env, recorder, () => ({ by: "app" }))
    return { events, proxy }
  }

  it("keeps process.env semantics", () => {
    const { proxy } = traced()
    proxy.ENVSIFT_TEST_NUM = 42
    expect(proxy.ENVSIFT_TEST_NUM).toBe("42")
    expect(process.env.ENVSIFT_TEST_NUM).toBe("42")
    proxy.ENVSIFT_TEST_A = "one"
    expect("ENVSIFT_TEST_A" in proxy).toBe(true)
    expect(Object.keys(proxy)).toContain("ENVSIFT_TEST_A")
    expect({ ...proxy }.ENVSIFT_TEST_A).toBe("one")
    expect(JSON.parse(JSON.stringify(proxy)).ENVSIFT_TEST_A).toBe("one")
    expect(Object.hasOwn(proxy, "ENVSIFT_TEST_A")).toBe(true)
    expect(delete proxy.ENVSIFT_TEST_A).toBe(true)
    expect("ENVSIFT_TEST_A" in proxy).toBe(false)
    expect(proxy.ENVSIFT_TEST_B).toBeUndefined()
  })

  it("records reads, listings, writes and deletes", async () => {
    const { events, proxy } = traced()
    proxy.ENVSIFT_TEST_A = "one"
    const value = proxy.ENVSIFT_TEST_A
    const missing = proxy.ENVSIFT_TEST_B
    const keys = Object.keys(proxy)
    const duringListing = proxy.ENVSIFT_TEST_A
    await Promise.resolve()
    const later = proxy.ENVSIFT_TEST_A
    const probe = proxy.toJSON
    delete proxy.ENVSIFT_TEST_A

    expect(keys).toContain("ENVSIFT_TEST_A")
    expect([value, missing, duringListing, later, probe]).toEqual([
      "one",
      undefined,
      "one",
      "one",
      undefined,
    ])
    expect(events).toEqual([
      ["set", "ENVSIFT_TEST_A", "app"],
      ["read", "ENVSIFT_TEST_A", "app"],
      ["read", "ENVSIFT_TEST_B", "app"],
      ["enumerate", undefined, "app"],
      ["read", "ENVSIFT_TEST_A", "app"],
      ["delete", "ENVSIFT_TEST_A", "app"],
    ])
  })
})

const PACKAGE_JSON = JSON.stringify({ name: "fake-pkg", main: "index.js" })

const PACKAGE_SOURCE = `
const fs = require("fs")
const path = require("path")
exports.loadEnv = () => fs.readFileSync(path.join(process.cwd(), ".env"), "utf8")
exports.readSecret = () => process.env.STRIPE_SECRET_KEY
`

const MAIN_SOURCE = `
import { readFileSync } from "node:fs"
import { readFile } from "node:fs/promises"
import { createRequire } from "node:module"

const require = createRequire(import.meta.url)
const fakePkg = require("fake-pkg")
fakePkg.loadEnv()
const first = process.env.APP_VAR
const second = process.env.APP_VAR
fakePkg.readSecret()
process.env.SET_BY_APP = 1
const coerced = process.env.SET_BY_APP
const copy = { ...process.env }
delete process.env.SET_BY_APP
const own = readFileSync(".env.local", "utf8")
const later = await readFile(".env.local", "utf8")
process.stdout.write(JSON.stringify({
  first,
  second,
  coerced,
  copied: copy.APP_VAR,
  deleted: "SET_BY_APP" in process.env,
  files: own === later,
}))
`

function matches(event, match) {
  return Object.entries(match).every(([key, value]) => event[key] === value)
}

function total(events, match) {
  return events
    .filter((event) => matches(event, match))
    .reduce((sum, event) => sum + (event.n ?? 1), 0)
}

describe("envsift-trace.mjs in a Node.js process", () => {
  it("records reads by the app and packages, and env file loads", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "envsift-trace-"))
    try {
      const traceFile = path.join(dir, "trace.jsonl")
      const pkg = path.join(dir, "node_modules", "fake-pkg")
      mkdirSync(pkg, { recursive: true })
      writeFileSync(path.join(pkg, "package.json"), PACKAGE_JSON)
      writeFileSync(path.join(pkg, "index.js"), PACKAGE_SOURCE)
      writeFileSync(path.join(dir, "main.mjs"), MAIN_SOURCE)
      writeFileSync(path.join(dir, ".env"), "FROM_FILE=1\nOTHER=2\n")
      writeFileSync(path.join(dir, ".env.local"), "LOCAL=1\n")

      const env = {
        ...process.env,
        APP_VAR: "app-value",
        ENVSIFT_TRACE_FILE: traceFile,
        STRIPE_SECRET_KEY: "not-a-real-key",
      }
      delete env.NODE_OPTIONS
      const args = ["--import", HOOK_URL, "main.mjs"]
      const options = { cwd: dir, encoding: "utf8", env }
      const result = spawnSync(process.execPath, args, options)
      const outcome = { status: result.status, stderr: result.stderr }
      expect(outcome).toMatchObject({ status: 0 })
      expect(JSON.parse(result.stdout)).toEqual({
        first: "app-value",
        second: "app-value",
        coerced: "1",
        copied: "app-value",
        deleted: false,
        files: true,
      })

      const text = readFileSync(traceFile, "utf8")
      expect(text).not.toContain("app-value")
      expect(text).not.toContain("not-a-real-key")
      const events = text
        .trim()
        .split("\n")
        .map((line) => JSON.parse(line))
      const read = { t: "read", runtime: "node" }
      expect(total(events, { ...read, var: "APP_VAR", by: "app" })).toBe(2)
      const secret = { ...read, var: "STRIPE_SECRET_KEY", by: "fake-pkg" }
      expect(total(events, secret)).toBe(1)
      expect(total(events, { t: "set", var: "SET_BY_APP", by: "app" })).toBe(1)
      expect(total(events, { t: "delete", by: "app" })).toBe(1)
      expect(total(events, { t: "enumerate", by: "app" })).toBe(1)

      const loads = events.filter((event) => event.t === "load")
      expect(loads).toContainEqual(
        expect.objectContaining({
          by: "fake-pkg",
          file: ".env",
          keys: ["FROM_FILE", "OTHER"],
        })
      )
      const ownLoads = loads.filter((event) => event.file === ".env.local")
      expect(ownLoads).toHaveLength(2)
      expect(ownLoads.every((event) => event.by === "app")).toBe(true)
    } finally {
      rmSync(dir, { force: true, recursive: true })
    }
  })
})
