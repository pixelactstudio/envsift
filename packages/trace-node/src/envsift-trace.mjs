// EnvSift trace hook for Node.js.
//
// `envsift trace` loads this file with
// NODE_OPTIONS="--import <file URL>?<trace file>,<project root>". The query
// survives tools that start tasks with a filtered environment (Turborepo keeps
// NODE_OPTIONS but drops other variables); ENVSIFT_TRACE_FILE and
// ENVSIFT_TRACE_ROOT are the fallback.
//
// It replaces `process.env` with a Proxy that records which variables are read,
// listed, set or deleted, and by whom (the app or an npm package, with file and
// line). It also records `.env*` files read through `fs.readFileSync`,
// `fs.promises.readFile`, `process.loadEnvFile` or `--env-file`. Events are JSON
// lines. Values are never recorded. Without a trace file the module does
// nothing.

import { Buffer } from "node:buffer"
import fs from "node:fs"
import { syncBuiltinESMExports } from "node:module"
import path from "node:path"
import process from "node:process"
import { setInterval } from "node:timers"
import { URL, fileURLToPath } from "node:url"

export const TRACE_FILE_ENV = "ENVSIFT_TRACE_FILE"
export const TRACE_ROOT_ENV = "ENVSIFT_TRACE_ROOT"

const FLUSH_INTERVAL_MS = 1000
const STACK_LIMIT = 20
const INSTALLED = Symbol.for("envsift.trace.installed")
const HOOK_URL = import.meta.url
const HOOK_FILE = fileURLToPath(HOOK_URL)
// `?<trace file>,<project root>`, each percent-encoded.
const [QUERY_TRACE, QUERY_ROOT] = new URL(HOOK_URL).search
  .slice(1)
  .split(",")
  .map(decodeURIComponent)
const { openSync, realpathSync, writeSync } = fs
const originalReadFileSync = fs.readFileSync
const ROOT = realPath(
  QUERY_ROOT || process.env[TRACE_ROOT_ENV] || process.cwd()
)

// Property names that runtimes and libraries probe on any object. They only
// count as env reads when the variable really exists.
const PROBED_KEYS = new Set([
  "$$typeof",
  "@@__IMMUTABLE_ITERABLE__@@",
  "@@__IMMUTABLE_RECORD__@@",
  "__proto__",
  "asymmetricMatch",
  "constructor",
  "hasOwnProperty",
  "inspect",
  "isPrototypeOf",
  "nodeType",
  "propertyIsEnumerable",
  "then",
  "toJSON",
  "toLocaleString",
  "toString",
  "valueOf",
])

const ASSIGNMENT = /^\s*(?:export\s+)?([A-Za-z_][\w.-]*)\s*=(.*)$/

let busy = false

// Runs `action` unless the hook is already running on this thread, so lookups
// made by the hook itself (paths, stacks) are never traced. Errors are
// swallowed: tracing must never break the host program.
function guarded(action, fallback) {
  if (busy) {
    return fallback
  }
  busy = true
  try {
    return action()
  } catch {
    return fallback
  } finally {
    busy = false
  }
}

function realPath(file) {
  try {
    return realpathSync(file)
  } catch {
    return file
  }
}

function toPath(file) {
  if (!file.startsWith("file:")) {
    return file
  }
  try {
    return fileURLToPath(file)
  } catch {
    return file
  }
}

// Relative to the project root, or absolute when the file is outside it.
function displayFile(file) {
  // Bundler ids such as `webpack-internal:` are not paths.
  if (file.includes("://") && !file.startsWith("file:")) {
    return file
  }
  try {
    const full = path.resolve(toPath(file))
    const relative = path.relative(ROOT, full)
    const outside = relative.startsWith("..") || path.isAbsolute(relative)
    return (outside ? full : relative).split(path.sep).join("/")
  } catch {
    return file
  }
}

/**
 * Maps a stack frame file to the code that owns it: `app`, an npm package
 * name, or `null` for Node.js internals.
 */
export function packageFromPath(file) {
  if (!file || file.startsWith("node:") || file.startsWith("internal/")) {
    return null
  }
  const normalized = toPath(file).replaceAll("\\", "/")
  const marker = "/node_modules/"
  const index = normalized.lastIndexOf(marker)
  if (index === -1) {
    return "app"
  }
  const rest = normalized.slice(index + marker.length)
  const [first = "", second = ""] = rest.split("/")
  if (first.startsWith("@") && second) {
    return `${first}/${second}`
  }
  return first || "app"
}

// Stack frames repeat on every read, so each file is described once.
const described = new Map()

function describeFile(file) {
  let info = described.get(file)
  if (!info) {
    const by = packageFromPath(file)
    info = { by, shown: by === null ? undefined : displayFile(file) }
    described.set(file, info)
  }
  return info
}

// Which part of Node.js sits between `process.env` and the code that called it.
// A child process or a worker that gets the environment is a `spawn`.
function internalFrame(file, via) {
  if (
    via === "spawn" ||
    file.includes("child_process") ||
    file.includes("internal/worker")
  ) {
    return "spawn"
  }
  return via ?? (file.includes("internal/modules/") ? "modules" : "node")
}

/**
 * The caller described by V8 call sites: the first frame outside this file
 * and outside Node.js internals, with its file and position. `via` says that
 * Node.js itself touched `process.env` while that caller was running.
 */
export function callerFromSites(sites) {
  let via
  for (const site of sites) {
    const file = site.getFileName?.()
    if (!file || file === HOOK_URL || file === HOOK_FILE) {
      continue
    }
    const { by, shown } = describeFile(file)
    if (by === null) {
      via = internalFrame(file, via)
      continue
    }
    return {
      by,
      file: shown,
      line: site.getLineNumber?.() ?? undefined,
      column: site.getColumnNumber?.() ?? undefined,
      via,
    }
  }
  return { by: "node" }
}

/** Finds who called into `process.env` or `fs` from a cheap stack capture. */
export function captureCaller() {
  const previousLimit = Error.stackTraceLimit
  const previousPrepare = Error.prepareStackTrace
  const holder = {}
  let sites = []
  try {
    Error.stackTraceLimit = STACK_LIMIT
    Error.prepareStackTrace = (_error, callSites) => callSites
    Error.captureStackTrace(holder, captureCaller)
    sites = holder.stack
  } catch {
    // A broken stack leaves the caller unknown.
  } finally {
    Error.stackTraceLimit = previousLimit
    Error.prepareStackTrace = previousPrepare
  }
  return callerFromSites(Array.isArray(sites) ? sites : [])
}

function unclosedQuote(value) {
  const trimmed = value.trimStart()
  const quote = trimmed[0]
  if (quote !== '"' && quote !== "'" && quote !== "`") {
    return null
  }
  return trimmed.slice(1).includes(quote) ? null : quote
}

/** Names assigned in an env file, without duplicates. Values are not kept. */
export function envFileKeys(text) {
  const keys = []
  let openQuote = null
  for (const line of text.split(/\r?\n/)) {
    if (openQuote) {
      if (line.includes(openQuote)) {
        openQuote = null
      }
      continue
    }
    const match = ASSIGNMENT.exec(line)
    if (!match) {
      continue
    }
    if (!keys.includes(match[1])) {
      keys.push(match[1])
    }
    openQuote = unclosedQuote(match[2])
  }
  return keys
}

function appender(traceFile) {
  let fd = null
  return (text) => {
    if (fd === null) {
      fd = openSync(traceFile, "a")
    }
    writeSync(fd, text)
  }
}

/**
 * Writes events as JSON lines. The first event per (kind, variable, caller)
 * is written right away; repeats are counted and written by `flush` as `n`.
 */
export function createRecorder(traceFile, options = {}) {
  const now = options.now ?? Date.now
  const pid = options.pid ?? process.pid
  const append = options.append ?? appender(traceFile)
  const seen = new Map()

  function write(events) {
    if (events.length === 0) {
      return
    }
    const text = events.map((item) => `${JSON.stringify(item)}\n`).join("")
    try {
      append(text)
    } catch {
      // Tracing must never break the host program.
    }
  }

  function event(kind, name, caller, count) {
    return {
      t: kind,
      var: name,
      by: caller.by,
      file: caller.file,
      line: caller.line,
      runtime: "node",
      pid,
      ts: now(),
      n: count > 1 ? count : undefined,
    }
  }

  function record(kind, name, caller) {
    const key = `${kind}\u0000${name ?? ""}\u0000${caller.by}`
    const entry = seen.get(key)
    if (entry) {
      entry.pending += 1
      return
    }
    seen.set(key, { kind, name, caller, pending: 0 })
    write([event(kind, name, caller, 1)])
  }

  function load(file, caller, keys) {
    const base = event("load", undefined, caller, 1)
    write([{ ...base, file, line: undefined, keys }])
  }

  function flush() {
    const events = []
    for (const entry of seen.values()) {
      if (entry.pending > 0) {
        const { kind, name, caller, pending } = entry
        events.push(event(kind, name, caller, pending))
        entry.pending = 0
      }
    }
    write(events)
  }

  return { record, load, flush }
}

/**
 * Wraps an env object (normally `process.env`) in a Proxy that reports reads,
 * listings, writes and deletes to `recorder`. Every operation is forwarded to
 * the original object, so Node.js semantics (string coercion, `delete`, `in`,
 * `Object.keys`, spreading, JSON) stay the same.
 *
 * A listing reads every variable by itself; those reads are part of it, told
 * apart by their call site. A child process handed `process.env` is a `spawn`,
 * not a listing; current Node.js copies the environment natively for one started
 * without `env`, which is not seen. What Node.js reads on its own account while
 * some code runs (module loading, colors, TLS) belongs to `node`.
 */
export function createEnvProxy(target, recorder, findCaller = captureCaller) {
  let listing = null

  // The descriptor checks of a listing (a `for...in` loop checks every name on
  // its own line), and the value reads of a spread or `Object.entries`.
  function partOfListing(trap, caller) {
    return (
      listing !== null &&
      listing.via === caller.via &&
      listing.by === caller.by &&
      listing.file === caller.file &&
      listing.line === caller.line &&
      (trap !== "get" || listing.column === caller.column)
    )
  }

  function track(kind, key, trap) {
    if (typeof key !== "string") {
      return
    }
    guarded(() => {
      if (PROBED_KEYS.has(key) && !Object.hasOwn(target, key)) {
        return
      }
      const caller = findCaller()
      if (kind === "read" && partOfListing(trap, caller)) {
        return
      }
      recorder.record(kind, key, caller.via ? { by: "node" } : caller)
    })
  }

  function trackListing() {
    guarded(() => {
      const caller = findCaller()
      const kind = caller.via === "spawn" ? "spawn" : "enumerate"
      const reader = caller.via === "modules" ? { by: "node" } : caller
      recorder.record(kind, undefined, reader)
      if (listing === null) {
        Promise.resolve().then(() => {
          listing = null
        })
      }
      listing = caller
    })
  }

  return new Proxy(target, {
    get(env, key) {
      track("read", key, "get")
      return Reflect.get(env, key)
    },
    has(env, key) {
      track("read", key, "has")
      return Reflect.has(env, key)
    },
    getOwnPropertyDescriptor(env, key) {
      track("read", key, "describe")
      return Reflect.getOwnPropertyDescriptor(env, key)
    },
    ownKeys(env) {
      trackListing()
      return Reflect.ownKeys(env)
    },
    set(env, key, value) {
      track("set", key)
      return Reflect.set(env, key, value)
    },
    defineProperty(env, key, descriptor) {
      track("set", key)
      return Reflect.defineProperty(env, key, descriptor)
    },
    deleteProperty(env, key) {
      track("delete", key)
      return Reflect.deleteProperty(env, key)
    },
  })
}

function pathOf(file) {
  if (typeof file === "string") {
    return file
  }
  if (file instanceof URL) {
    return fileURLToPath(file)
  }
  if (Buffer.isBuffer(file)) {
    return file.toString()
  }
  return null
}

function isEnvPath(file) {
  const filePath = pathOf(file)
  return filePath !== null && path.basename(filePath).startsWith(".env")
}

function envFileCaller(file) {
  return guarded(() => (isEnvPath(file) ? captureCaller() : null), null)
}

function noteLoad(recorder, file, content, caller) {
  guarded(() => {
    const text = Buffer.isBuffer(content) ? content.toString("utf8") : content
    const loaded = displayFile(pathOf(file))
    recorder.load(loaded, caller, envFileKeys(String(text)))
  })
}

function patchFs(recorder) {
  const readFileSync = fs.readFileSync
  fs.readFileSync = function envsiftReadFileSync(...args) {
    const content = Reflect.apply(readFileSync, this, args)
    const caller = envFileCaller(args[0])
    if (caller !== null) {
      noteLoad(recorder, args[0], content, caller)
    }
    return content
  }

  const promises = fs.promises
  const readFile = promises.readFile
  promises.readFile = async function envsiftReadFile(...args) {
    const caller = envFileCaller(args[0])
    const content = await Reflect.apply(readFile, this, args)
    if (caller !== null) {
      noteLoad(recorder, args[0], content, caller)
    }
    return content
  }
}

// `process.loadEnvFile` reads natively, past the patched `fs` functions.
function patchLoadEnvFile(recorder) {
  const loadEnvFile = process.loadEnvFile
  if (typeof loadEnvFile !== "function") {
    return
  }
  process.loadEnvFile = function envsiftLoadEnvFile(...args) {
    const result = Reflect.apply(loadEnvFile, this, args)
    noteEnvFile(recorder, args[0] ?? ".env", captureCaller())
    return result
  }
}

function noteEnvFile(recorder, file, caller) {
  try {
    noteLoad(recorder, file, originalReadFileSync(file), caller)
  } catch {
    // A missing `--env-file-if-exists` file loads nothing.
  }
}

/** The files named by `--env-file` flags, which Node.js loads before hooks. */
export function envFileArgs(args) {
  const files = []
  for (const [index, arg] of args.entries()) {
    const match = /^--env-file(?:-if-exists)?(?:=(.*))?$/.exec(arg)
    if (match) {
      files.push(match[1] ?? args[index + 1])
    }
  }
  return files.filter(Boolean)
}

function replaceProcessEnv(proxy) {
  try {
    Object.defineProperty(process, "env", {
      configurable: true,
      enumerable: true,
      value: proxy,
      writable: true,
    })
  } catch {
    // Leave `process.env` alone when this Node.js version does not allow it.
  }
}

/** Starts tracing into `traceFile`. Calling it again does nothing. */
export function install(traceFile) {
  if (globalThis[INSTALLED]) {
    return globalThis[INSTALLED]
  }
  const recorder = createRecorder(traceFile)
  // The script tells a package manager's own process apart.
  const main = process.argv[1]
  const file = main ? displayFile(realPath(main)) : undefined
  recorder.record("start", undefined, { by: "node", file })
  for (const file of envFileArgs(process.execArgv)) {
    noteEnvFile(recorder, file, { by: "node" })
  }
  const proxy = createEnvProxy(process.env, recorder)
  replaceProcessEnv(proxy)
  patchFs(recorder)
  patchLoadEnvFile(recorder)
  // ESM named imports of node:fs and node:process only see the patches after
  // this.
  syncBuiltinESMExports()
  setInterval(recorder.flush, FLUSH_INTERVAL_MS).unref()
  process.on("exit", recorder.flush)
  const state = { recorder, proxy }
  globalThis[INSTALLED] = state
  return state
}

const traceFile = QUERY_TRACE || process.env[TRACE_FILE_ENV]
if (traceFile) {
  try {
    install(traceFile)
  } catch {
    // Tracing must never break the host program.
  }
}
