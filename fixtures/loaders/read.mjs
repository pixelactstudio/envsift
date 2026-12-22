// Reads every case with the env file loaders of JavaScript tools: `node read.mjs cases.json`.
// They are installed in the folder in LOADERS. Prints { loader: [variables of each case] }.
import { spawnSync } from "node:child_process"
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs"
import { createRequire } from "node:module"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { pathToFileURL } from "node:url"

const cases = JSON.parse(readFileSync(process.argv[2], "utf8"))
const require = createRequire(join(process.env.LOADERS, "package.json"))
const load = (name) => import(pathToFileURL(require.resolve(name)).href)
const { loadEnv } = await load("vite")
const { setupDotenv } = await load("c12")
const { PATH, HOME } = process.env

// Each gets the paths, highest precedence first. A result of nothing means `process.env`.
const loaders = {
  dotenv(_folder, path) {
    require("dotenv").config({ path, processEnv: process.env, quiet: true })
  },
  "dotenv-expand"(_folder, paths) {
    const { parse } = require("dotenv")
    const files = paths.toReversed().map((path) => parse(readFileSync(path)))
    const parsed = Object.assign({}, ...files)
    require("dotenv-expand").expand({ parsed, processEnv: process.env })
  },
  next(folder) {
    delete require.cache[require.resolve("@next/env")]
    const log = { info() {}, error() {} }
    require("@next/env").loadEnvConfig(folder, true, log, true)
  },
  expo(_folder, paths) {
    require("@expo/env").loadEnvFiles(paths, { force: true, silent: true })
  },
  vite: (folder) => loadEnv("development", folder, ""),
  nuxt: (folder) => setupDotenv({ cwd: folder }),
  bun(folder) {
    const bun = require.resolve("@oven/bun-linux-x64/bin/bun")
    const print = "console.log(JSON.stringify(process.env))"
    const { env } = process
    const { stdout } = spawnSync(bun, ["-e", print], { cwd: folder, env })
    return JSON.parse(stdout)
  },
}

const { log } = console
console.log = console.warn = console.error = () => {}
const found = {}
for (const [loader, read] of Object.entries(loaders)) {
  found[loader] = []
  for (const { files, shell = {} } of cases) {
    const folder = mkdtempSync(join(tmpdir(), "loaders-"))
    const paths = Object.entries(files).map(([file, text]) => {
      writeFileSync(join(folder, file), text)
      return join(folder, file)
    })
    process.env = { PATH, HOME, ...shell }
    try {
      const result = await read(folder, paths)
      found[loader].push({ ...(result ?? process.env) })
    } catch {
      found[loader].push(null)
    }
  }
}
log(JSON.stringify(found))
