// EnvSift trace hook for Node.js.
//
// `envsift trace` writes a stub next to this file that calls `install` with the
// trace file and the project root, and loads the stub with `--require` in
// NODE_OPTIONS. Node.js takes that in every version from 16 on, and tools that
// start tasks with a filtered environment (Turborepo keeps NODE_OPTIONS but
// drops other variables) still pass both paths on.
//
// It replaces `process.env` with a Proxy that records which variables are read,
// listed, set or deleted, and by whom (the app or an npm package, with file and
// line). It also records `.env*` files read through `fs.readFileSync`,
// `fs.promises.readFile`, `process.loadEnvFile` or `--env-file`, and every
// program that is started, by name and never with its arguments. Events are
// JSON lines. Values are never recorded.

const { Buffer } = require("node:buffer")
const childProcess = require("node:child_process")
const fs = require("node:fs")
const { syncBuiltinESMExports } = require("node:module")
const path = require("node:path")
const process = require("node:process")
const { setInterval } = require("node:timers")
const { URL, fileURLToPath, pathToFileURL } = require("node:url")
const workerThreads = require("node:worker_threads")

const FLUSH_INTERVAL_MS = 1000
const STACK_LIMIT = 20
// Starting a program takes more frames than reading a variable.
const START_STACK_LIMIT = 50
const INSTALLED = Symbol.for("envsift.trace.installed")
const { openSync, realpathSync, writeSync } = fs
const originalReadFileSync = fs.readFileSync

// Paths in events are relative to the project root, which `install` sets.
let root = realPath(process.cwd())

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
// Bundlers such as webpack name the module an `eval` came from in its source URL.
const BUNDLER_URL = /^webpack(?:-internal)?:/
// Names Node.js gives code that has no file: `vm` scripts and worker strings.
const UNNAMED = new Set([
  "evalmachine.<anonymous>",
  "[worker eval]",
  "[worker eval]-wrapper",
])
// Tells a worker that runs a string where it was started: a string has no file.
const STARTED_AT = "ENVSIFT_TRACE_STARTED_AT"
// In such a worker, the place its own code counts as.
let startedAt
// Reading it shows every variable.
const ENVIRON = /^\/proc\/(?:self|\d+)\/environ$/
const SHELLS = new Set([
  "ash",
  "bash",
  "cmd",
  "dash",
  "fish",
  "powershell",
  "pwsh",
  "sh",
  "zsh",
])
// What a program name may look like; anything else could be an argument.
const PROGRAM = /^[\w.+@-]{1,64}$/
// Libraries that start programs for whoever calls them.
const STARTERS = new Set([
  "cross-spawn",
  "execa",
  "foreground-child",
  "nano-spawn",
  "shelljs",
  "tinyexec",
  "zx",
])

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
    const relative = path.relative(root, full)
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
function packageFromPath(file) {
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

// Vite bundles your config, and what it imports from the project, into
// `.vite-temp` to run it. That code is yours, but its lines are not.
const VITE_CONFIG =
  /^(.*\/)node_modules\/\.vite-temp\/([^/]+)\.timestamp-[^/]*$/

// Stack frames repeat on every read, so each file is described once.
const described = new Map()

function describeFile(file) {
  let info = described.get(file)
  if (!info) {
    const by = packageFromPath(file)
    const config =
      by === null ? null : VITE_CONFIG.exec(toPath(file).replaceAll("\\", "/"))
    info = config
      ? { by: "app", shown: displayFile(config[1] + config[2]), bundled: true }
      : { by, shown: by === null ? undefined : displayFile(file) }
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

// The file a frame runs from and the line there. Code from `eval` or
// `new Function` belongs to the module a bundler names, or to its caller.
function siteLocation(site) {
  const file = site.getFileName?.()
  if (file) {
    if (startedAt && (UNNAMED.has(file) || file.startsWith("data:"))) {
      return startedAt
    }
    return UNNAMED.has(file) ? null : { file, line: site.getLineNumber?.() }
  }
  if (!site.isEval?.()) {
    return null
  }
  const url = site.getScriptNameOrSourceURL?.()
  if (url) {
    // Any other `sourceURL` comment can claim to be anything.
    const bundled = BUNDLER_URL.test(url)
    return bundled ? { file: url, line: site.getLineNumber?.() } : null
  }
  // "eval at name (/path/file.js:1:2), <anonymous>:3:4"
  const origin = /\(([^()]+):(\d+):\d+\)/.exec(site.getEvalOrigin?.() ?? "")
  return origin ? { file: origin[1], line: Number(origin[2]) } : null
}

// The hook and the stubs that load it, which lie next to it, are not callers.
const HOOK_FILES = /^envsift-trace(-[0-9a-f]+)?\.cjs$/

function isHook(file) {
  const name = path.basename(file)
  return path.dirname(file) === __dirname && HOOK_FILES.test(name)
}

/**
 * The caller described by V8 call sites: the first frame outside the hook and
 * outside Node.js internals, with its file and position. `via` says that
 * Node.js itself touched `process.env` while that caller was running. Frames
 * of the packages in `through` count only when nothing else called them.
 */
function callerFromSites(sites, through) {
  let via
  let passed
  for (const site of sites) {
    const at = siteLocation(site)
    if (!at || isHook(at.file)) {
      continue
    }
    const { by, shown, bundled } = describeFile(at.file)
    if (by === null) {
      via = internalFrame(at.file, via)
      continue
    }
    const caller = {
      by,
      file: shown,
      line: bundled ? undefined : (at.line ?? undefined),
      column: site.getColumnNumber?.() ?? undefined,
      via,
    }
    if (!through?.has(by)) {
      return caller
    }
    passed ??= caller
  }
  return passed ?? { by: "node" }
}

/** Finds who called into `process.env` or `fs` from a cheap stack capture. */
function captureCaller(through) {
  const previousLimit = Error.stackTraceLimit
  const previousPrepare = Error.prepareStackTrace
  const holder = {}
  let sites = []
  try {
    Error.stackTraceLimit = through ? START_STACK_LIMIT : STACK_LIMIT
    Error.prepareStackTrace = (_error, callSites) => callSites
    Error.captureStackTrace(holder, captureCaller)
    sites = holder.stack
  } catch {
    // A broken stack leaves the caller unknown.
  } finally {
    Error.stackTraceLimit = previousLimit
    Error.prepareStackTrace = previousPrepare
  }
  return callerFromSites(Array.isArray(sites) ? sites : [], through)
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
function envFileKeys(text) {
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

function baseName(file) {
  const name = String(file).split(/[\\/]/).pop()
  return name.replace(/\.exe$/i, "")
}

// The program a shell command runs, or none when it may run several.
function commandProgram(command) {
  const text = String(command)
    .trim()
    .replace(/^"(.*)"$/s, "$1")
  if (/[;&|<>()`$\n]/.test(text)) {
    return null
  }
  const word = text.split(/\s+/).find((item) => !item.includes("="))
  const name = baseName((word ?? "").replace(/^["']|["']$/g, ""))
  return PROGRAM.test(name) ? name : null
}

/**
 * The name of the program a child process runs, never its arguments. A shell
 * that runs one command is named after that command.
 */
function programName(file, args = []) {
  const name = baseName(file)
  if (SHELLS.has(name.toLowerCase())) {
    const flag = args.findIndex((arg) => /^(?:-c|\/c)$/i.test(arg))
    const inner = flag === -1 ? null : commandProgram(args[flag + 1] ?? "")
    if (inner) {
      return inner
    }
  }
  return PROGRAM.test(name) ? name : "a program"
}

// The program of a synchronous call: what its shell runs, or the file itself.
function syncProgram(file, args, options) {
  if (!options.shell) {
    return programName(file, [file, ...args])
  }
  const shell = typeof options.shell === "string" ? options.shell : "sh"
  return commandProgram([file, ...args].join(" ")) ?? programName(shell)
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
function createRecorder(traceFile, options = {}) {
  const now = options.now ?? Date.now
  const pid = options.pid ?? process.pid
  const append = options.append ?? appender(traceFile)
  const seen = new Map()
  const starts = new Map()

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

  // A started program: written once per caller, and again when it gets
  // variables that it did not get before. `keys` holds their names.
  function spawn(program, caller, names) {
    const key = `${program}\u0000${caller.by}`
    let entry = starts.get(key)
    const fresh = entry ? names.filter((n) => !entry.names.has(n)) : names
    if (entry && fresh.length === 0) {
      entry.pending += 1
      return
    }
    if (!entry) {
      entry = { program, caller, names: new Set(), pending: 0 }
      starts.set(key, entry)
    }
    for (const name of fresh) {
      entry.names.add(name)
    }
    const started = event("spawn", undefined, caller, 1)
    write([{ ...started, program, keys: fresh }])
  }

  function load(file, caller, keys) {
    const base = event("load", undefined, caller, 1)
    // `file` is the env file, so the code that read it goes into `from`.
    write([{ ...base, file, from: caller.file, keys }])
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
    for (const entry of starts.values()) {
      if (entry.pending > 0) {
        const { program, caller, pending } = entry
        events.push({
          ...event("spawn", undefined, caller, pending),
          program,
        })
        entry.pending = 0
      }
    }
    write(events)
  }

  return { record, spawn, load, flush }
}

/**
 * Wraps an env object (normally `process.env`) in a Proxy that reports reads,
 * listings, writes and deletes to `recorder`. Every operation is forwarded to
 * the original object, so Node.js semantics (string coercion, `delete`, `in`,
 * `Object.keys`, spreading, JSON) stay the same.
 *
 * A listing reads every variable by itself; those reads are part of it, told
 * apart by their call site. What Node.js reads to hand a child or a worker its
 * environment is left to the `spawn` events. What it reads on its own account
 * while some code runs (module loading, colors, TLS) belongs to `node`.
 */
function createEnvProxy(target, recorder, findCaller = captureCaller) {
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
      const probed = PROBED_KEYS.has(key)
      if (probed && !Object.prototype.hasOwnProperty.call(target, key)) {
        return
      }
      const caller = findCaller()
      const listed = kind === "read" && partOfListing(trap, caller)
      if (listed || caller.via === "spawn") {
        return
      }
      recorder.record(kind, key, caller.via ? { by: "node" } : caller)
    })
  }

  function trackListing() {
    guarded(() => {
      const caller = findCaller()
      if (caller.via === "spawn") {
        return
      }
      const reader = caller.via === "modules" ? { by: "node" } : caller
      recorder.record("enumerate", undefined, reader)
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

// What reading `file` gives away: an env file, the whole environment or nothing.
function readKind(file) {
  const name = pathOf(file)
  if (name === null) {
    return null
  }
  if (ENVIRON.test(name)) {
    return "environ"
  }
  return path.basename(name).startsWith(".env") ? "env" : null
}

// Taken before the read, while the caller is still on the stack.
function reading(file) {
  return guarded(() => {
    const kind = readKind(file)
    return kind ? { kind, caller: captureCaller() } : null
  }, null)
}

function noteLoad(recorder, file, content, caller) {
  guarded(() => {
    const text = Buffer.isBuffer(content) ? content.toString("utf8") : content
    const loaded = displayFile(pathOf(file))
    recorder.load(loaded, caller, envFileKeys(String(text)))
  })
}

function noteRead(recorder, file, content, { kind, caller }) {
  if (kind === "env") {
    noteLoad(recorder, file, content, caller)
  } else {
    guarded(() => recorder.record("enumerate", undefined, caller))
  }
}

function patchFs(recorder) {
  const readFileSync = fs.readFileSync
  fs.readFileSync = function envsiftReadFileSync(...args) {
    const content = Reflect.apply(readFileSync, this, args)
    const read = reading(args[0])
    if (read !== null) {
      noteRead(recorder, args[0], content, read)
    }
    return content
  }

  const promises = fs.promises
  const readFile = promises.readFile
  promises.readFile = async function envsiftReadFile(...args) {
    const read = reading(args[0])
    const content = await Reflect.apply(readFile, this, args)
    if (read !== null) {
      noteRead(recorder, args[0], content, read)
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
function envFileArgs(args) {
  const files = []
  for (const [index, arg] of args.entries()) {
    const match = /^--env-file(?:-if-exists)?(?:=(.*))?$/.exec(arg)
    if (match) {
      files.push(match[1] ?? args[index + 1])
    }
  }
  return files.filter(Boolean)
}

// The names a child gets: those of `env`, or else all of them.
function envNames(env) {
  const source = env ?? process.env
  return Object.keys(source).filter((name) => source[name] !== undefined)
}

// A package manager runs a dependency's install script in the package's folder.
function installScript(names, cwd) {
  if (typeof cwd !== "string" || !names.includes("npm_lifecycle_event")) {
    return null
  }
  const manifest = path.join(path.resolve(cwd), "package.json")
  const by = packageFromPath(manifest)
  return by === "app" ? null : { by, file: displayFile(manifest) }
}

// `env` is an object, the `NAME=value` pairs Node.js passes on, or none for all
// variables.
function noteStart(recorder, program, env, cwd) {
  guarded(() => {
    const names = Array.isArray(env)
      ? env.map((pair) => pair.slice(0, pair.indexOf("="))).filter(Boolean)
      : envNames(env)
    const caller = installScript(names, cwd) ?? captureCaller(STARTERS)
    recorder.spawn(program(), caller, names)
  })
}

// Node.js copies the environment for a child natively, so the programs that
// are started are recorded where they are asked for.
function patchChildProcess(recorder) {
  const { ChildProcess, execSync } = childProcess
  const { spawn } = ChildProcess.prototype
  // `spawn`, `exec`, `execFile` and `fork` all end here.
  ChildProcess.prototype.spawn = function envsiftSpawn(...call) {
    const [options] = call
    const program = () => programName(options.file, options.args)
    noteStart(recorder, program, options.envPairs, options.cwd)
    return Reflect.apply(spawn, this, call)
  }

  for (const name of ["spawnSync", "execFileSync"]) {
    const original = childProcess[name]
    childProcess[name] = function envsiftSync(...call) {
      // `(file, args, options)`, with `args` left out or nullish.
      const [file, second, third] = call
      const listed = Array.isArray(second)
      const args = listed ? second : []
      const options = (listed ? third : (second ?? third)) ?? {}
      const program = () => syncProgram(file, args, options)
      noteStart(recorder, program, options.env, options.cwd)
      return Reflect.apply(original, this, call)
    }
  }

  childProcess.execSync = function envsiftExecSync(...call) {
    const [command, options] = call
    const program = () => commandProgram(command) ?? "sh"
    noteStart(recorder, program, options?.env, options?.cwd)
    return Reflect.apply(execSync, this, call)
  }
}

// `env` is what a worker gets a copy of when it is given none.
function patchWorkers(recorder, env) {
  const { Worker, SHARE_ENV } = workerThreads
  workerThreads.Worker = class EnvsiftWorker extends Worker {
    constructor(file, options) {
      // A worker that runs a file gets this hook and is traced like any code.
      // One that runs a string, or has its own env or flags, may not.
      const string = options?.eval || String(file).startsWith("data:")
      const shared = options?.env === SHARE_ENV
      const own = shared ? undefined : options?.env
      let given = options
      if (string && !shared) {
        const at = captureCaller(STARTERS)
        if (at.file) {
          const place = JSON.stringify([at.file, at.line])
          // Copying `process.env` itself would count as the package listing it.
          const base = own && own !== process.env ? own : env
          given = { ...options, env: { ...base, [STARTED_AT]: place } }
        }
      }
      super(file, given)
      if (string || own || options?.execArgv) {
        noteStart(recorder, () => "worker", own)
      }
    }
  }
}

// Next.js passes only one `--require` of NODE_OPTIONS on to its workers. When
// someone else uses the option too, this hook loads with `--import` there.
function makeRoomInNext(stub) {
  const next = /[\\/]next$/.test(process.argv[1] ?? "")
  if (!next || !process.allowedNodeEnvironmentFlags.has("--import")) {
    return
  }
  const options = process.env.NODE_OPTIONS ?? ""
  const own =
    /--require=("[^"]*envsift-trace-[0-9a-f]+\.cjs"|[^" ]*envsift-trace-[0-9a-f]+\.cjs)/g
  const others = options.replace(own, "").trim()
  const required = /(^| )(--require|-r)\b/.test(others)
  if (others !== options && required && !/(^| )--import\b/.test(others)) {
    const file = pathToFileURL(stub).href
    process.env.NODE_OPTIONS = `${others} --import=${file}`
  }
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

function start(traceFile, projectRoot, stub) {
  if (projectRoot) {
    root = realPath(projectRoot)
  }
  if (stub) {
    makeRoomInNext(stub)
  }
  const recorder = createRecorder(traceFile)
  const passed = process.env[STARTED_AT]
  if (passed && !workerThreads.isMainThread) {
    const [from, line] = JSON.parse(passed)
    // A bundler's name for a module is not a path.
    const full = from.includes("://") ? from : path.resolve(root, from)
    startedAt = { file: full, line }
    delete process.env[STARTED_AT]
  }
  // The script tells a package manager's own process apart.
  const main = process.argv[1]
  const file = main ? displayFile(realPath(main)) : undefined
  recorder.record("start", undefined, { by: "node", file })
  for (const loaded of envFileArgs(process.execArgv)) {
    noteEnvFile(recorder, loaded, { by: "node" })
  }
  const env = process.env
  const proxy = createEnvProxy(env, recorder)
  replaceProcessEnv(proxy)
  patchFs(recorder)
  patchLoadEnvFile(recorder)
  patchChildProcess(recorder)
  patchWorkers(recorder, env)
  // ESM named imports of Node.js modules only see the patches after this.
  syncBuiltinESMExports()
  setInterval(recorder.flush, FLUSH_INTERVAL_MS).unref()
  process.on("exit", recorder.flush)
  return { recorder, proxy }
}

/**
 * Starts tracing into `traceFile`. Calling it again does nothing. `stub` is the
 * file that called, which `NODE_OPTIONS` names.
 */
function install(traceFile, projectRoot, stub) {
  if (!globalThis[INSTALLED]) {
    try {
      globalThis[INSTALLED] = start(traceFile, projectRoot, stub)
    } catch {
      // Tracing must never break the host program.
    }
  }
  return globalThis[INSTALLED]
}

exports.callerFromSites = callerFromSites
exports.captureCaller = captureCaller
exports.createEnvProxy = createEnvProxy
exports.createRecorder = createRecorder
exports.envFileArgs = envFileArgs
exports.envFileKeys = envFileKeys
exports.install = install
exports.packageFromPath = packageFromPath
exports.programName = programName
