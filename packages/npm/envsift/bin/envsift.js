#!/usr/bin/env node
// Runs the native envsift binary from the matching @envsift/cli-<os>-<arch> package.
import { spawnSync } from "node:child_process"
import { createRequire } from "node:module"
import process from "node:process"

import { LauncherError, detectLibc, resolveBinary } from "../lib/platform.js"

const require = createRequire(import.meta.url)

let binary
try {
  binary = resolveBinary({
    platform: process.platform,
    arch: process.arch,
    libc: detectLibc(),
    env: process.env,
    resolvePackage: (request) => require.resolve(request),
  })
} catch (error) {
  if (error instanceof LauncherError) {
    process.stderr.write(`envsift: ${error.message}\n`)
    process.exit(3)
  }
  throw error
}

const result = spawnSync(binary, process.argv.slice(2), { stdio: "inherit" })

if (result.error) {
  process.stderr.write(
    `envsift: could not start ${binary}: ${result.error.message}\n`
  )
  process.exit(3)
}

if (result.signal) {
  process.kill(process.pid, result.signal)
}

process.exit(result.status ?? 3)
