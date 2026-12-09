// Resolves the native envsift binary for the current machine.
// Plain JavaScript so the published package runs on Node.js without a build step.
// Types live in platform.d.ts.
import path from "node:path"
import process from "node:process"

export const PLATFORMS = [
  {
    id: "linux-x64",
    os: "linux",
    cpu: "x64",
    libc: "glibc",
    target: "x86_64-unknown-linux-gnu",
  },
  {
    id: "linux-x64-musl",
    os: "linux",
    cpu: "x64",
    libc: "musl",
    target: "x86_64-unknown-linux-musl",
  },
  {
    id: "linux-arm64",
    os: "linux",
    cpu: "arm64",
    libc: "glibc",
    target: "aarch64-unknown-linux-gnu",
  },
  {
    id: "darwin-arm64",
    os: "darwin",
    cpu: "arm64",
    libc: undefined,
    target: "aarch64-apple-darwin",
  },
  {
    id: "darwin-x64",
    os: "darwin",
    cpu: "x64",
    libc: undefined,
    target: "x86_64-apple-darwin",
  },
  {
    id: "win32-x64",
    os: "win32",
    cpu: "x64",
    libc: undefined,
    target: "x86_64-pc-windows-msvc",
  },
]

export class LauncherError extends Error {
  constructor(code, message) {
    super(message)
    this.name = "LauncherError"
    this.code = code
  }
}

export function packageName(id) {
  return `@envsift/cli-${id}`
}

export function binaryName(os) {
  return os === "win32" ? "envsift.exe" : "envsift"
}

// Node.js reports the glibc version it runs against; musl systems have none.
export function libcFromReport(report) {
  if (report === null || typeof report !== "object") return "glibc"
  const header = report.header
  if (header === null || typeof header !== "object") return "glibc"
  return typeof header.glibcVersionRuntime === "string" ? "glibc" : "musl"
}

export function detectLibc(platform = process.platform) {
  if (platform !== "linux") return undefined
  try {
    return libcFromReport(process.report?.getReport())
  } catch {
    return "glibc"
  }
}

// Platform package ids to try, best match first.
export function candidatePlatforms({ platform, arch, libc }) {
  switch (`${platform}-${arch}`) {
    case "linux-x64":
      return libc === "musl"
        ? ["linux-x64-musl"]
        : ["linux-x64", "linux-x64-musl"]
    case "linux-arm64":
      return libc === "musl" ? [] : ["linux-arm64"]
    case "darwin-arm64":
      // Rosetta 2 runs the Intel build when only that one is installed.
      return ["darwin-arm64", "darwin-x64"]
    case "darwin-x64":
      return ["darwin-x64"]
    case "win32-x64":
    case "win32-arm64":
      // Windows on Arm runs x64 binaries through emulation.
      return ["win32-x64"]
    default:
      return []
  }
}

export function describePlatform({ platform, arch, libc }) {
  return libc === "musl" ? `${platform}-${arch} (musl)` : `${platform}-${arch}`
}

export function resolveBinary({ platform, arch, libc, env, resolvePackage }) {
  const override = env.ENVSIFT_BINARY
  if (typeof override === "string" && override !== "") return override

  const candidates = candidatePlatforms({ platform, arch, libc })
  if (candidates.length === 0) {
    throw new LauncherError(
      "unsupported",
      `no prebuilt envsift binary for ${describePlatform({ platform, arch, libc })}.\n` +
        "Supported: linux-x64, linux-x64 (musl), linux-arm64, darwin-arm64, darwin-x64, win32-x64.\n" +
        "Build from source with: cargo install --git https://github.com/pixelactstudio/envsift envsift-cli\n" +
        "or set ENVSIFT_BINARY to the path of an envsift binary."
    )
  }

  for (const id of candidates) {
    let manifest
    try {
      manifest = resolvePackage(`${packageName(id)}/package.json`)
    } catch {
      continue
    }
    return path.join(path.dirname(manifest), "bin", binaryName(platform))
  }

  throw new LauncherError(
    "missing",
    `the package ${packageName(candidates[0])} is not installed.\n` +
      "npm skips optional dependencies with --omit=optional or --no-optional.\n" +
      "Reinstall with optional dependencies, for example: npm install @envsift/cli --include=optional"
  )
}
