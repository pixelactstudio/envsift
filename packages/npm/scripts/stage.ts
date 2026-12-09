// Stages the npm packages for one release:
//   node scripts/stage.ts --version 1.2.3 --binaries <dir> --out <dir>
// <binaries>/<rust target>/ holds envsift (or envsift.exe) and, on Linux, the
// optional libenvsift_trace.so. Writes one directory per package to <out> and
// <out>/publish-order.txt (platform packages first, the wrapper last).
import {
  chmodSync,
  copyFileSync,
  cpSync,
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs"
import path from "node:path"
import process from "node:process"
import { fileURLToPath } from "node:url"
import { parseArgs } from "node:util"

import { PLATFORMS, binaryName } from "../envsift/lib/platform.js"
import {
  isValidVersion,
  platformManifest,
  wrapperManifest,
} from "../src/manifest.ts"
import type { PackageManifest } from "../src/manifest.ts"

const TRACE_LIBRARY = "libenvsift_trace.so"
const packageRoot = fileURLToPath(new URL("..", import.meta.url))
const repositoryRoot = path.resolve(packageRoot, "../..")

function fail(message: string): never {
  process.stderr.write(`stage: ${message}\n`)
  process.exit(1)
}

function writeJson(file: string, value: unknown) {
  writeFileSync(file, `${JSON.stringify(value, null, 2)}\n`)
}

const { values } = parseArgs({
  options: {
    version: { type: "string" },
    binaries: { type: "string" },
    out: { type: "string" },
  },
})

const version = values.version ?? fail("--version is required")
const binaries = path.resolve(values.binaries ?? fail("--binaries is required"))
const out = path.resolve(values.out ?? fail("--out is required"))
if (!isValidVersion(version)) fail(`"${version}" is not a semver version`)

rmSync(out, { recursive: true, force: true })
mkdirSync(out, { recursive: true })

const license = path.join(repositoryRoot, "LICENSE")
const order: string[] = []

for (const platform of PLATFORMS) {
  const source = path.join(binaries, platform.target)
  const binary = binaryName(platform.os)
  if (!existsSync(path.join(source, binary))) {
    fail(`missing ${path.join(source, binary)}`)
  }

  const target = path.join(out, platform.id)
  const bin = path.join(target, "bin")
  mkdirSync(bin, { recursive: true })
  copyFileSync(path.join(source, binary), path.join(bin, binary))
  chmodSync(path.join(bin, binary), 0o755)
  if (platform.os === "linux" && existsSync(path.join(source, TRACE_LIBRARY))) {
    copyFileSync(
      path.join(source, TRACE_LIBRARY),
      path.join(bin, TRACE_LIBRARY)
    )
  }

  const manifest = platformManifest(platform, version)
  writeJson(path.join(target, "package.json"), manifest)
  writeFileSync(
    path.join(target, "README.md"),
    `# ${manifest.name}\n\nThe envsift binary for ${platform.target}. ` +
      "Install the `@envsift/cli` package instead of this one.\n"
  )
  copyFileSync(license, path.join(target, "LICENSE"))
  order.push(platform.id)
}

const wrapperSource = path.join(packageRoot, "envsift")
const wrapper = path.join(out, "envsift")
cpSync(wrapperSource, wrapper, { recursive: true })
const template = JSON.parse(
  readFileSync(path.join(wrapperSource, "package.json"), "utf8")
) as PackageManifest
writeJson(
  path.join(wrapper, "package.json"),
  wrapperManifest(template, version)
)
rmSync(path.join(wrapper, "lib", "platform.d.ts"), { force: true })
chmodSync(path.join(wrapper, "bin", "envsift.js"), 0o755)
copyFileSync(license, path.join(wrapper, "LICENSE"))
order.push("envsift")

writeFileSync(path.join(out, "publish-order.txt"), `${order.join("\n")}\n`)
process.stdout.write(`Staged ${order.length} packages for ${version}\n`)
