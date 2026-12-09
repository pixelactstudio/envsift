import { describe, expect, it } from "vite-plus/test"

import {
  LauncherError,
  PLATFORMS,
  binaryName,
  candidatePlatforms,
  detectLibc,
  libcFromReport,
  packageName,
  resolveBinary,
} from "../envsift/lib/platform.js"
import type { HostInfo, Libc } from "../envsift/lib/platform.js"

const ROOT = "/project/node_modules"

function host(platform: string, arch: string, libc?: Libc): HostInfo {
  return { platform, arch, libc }
}

function installed(...ids: string[]) {
  const requests: string[] = []
  const manifests = new Map<string, string>()
  for (const id of ids) manifests.set(`${packageName(id)}/package.json`, id)
  const resolvePackage = (request: string) => {
    requests.push(request)
    const id = manifests.get(request)
    if (id === undefined) throw new Error(`Cannot find module '${request}'`)
    return `${ROOT}/${packageName(id)}/package.json`
  }
  return { requests, resolvePackage }
}

function resolveFor(
  target: HostInfo,
  ids: string[],
  env: Record<string, string> = {}
) {
  return resolveBinary({ ...target, env, ...installed(...ids) })
}

function errorOf(run: () => unknown): LauncherError {
  try {
    run()
  } catch (error) {
    if (error instanceof LauncherError) return error
    throw error
  }
  throw new Error("expected a LauncherError")
}

describe("platform table", () => {
  it("has one unique package and target per platform", () => {
    const ids = PLATFORMS.map((platform) => platform.id)
    const targets = PLATFORMS.map((platform) => platform.target)
    expect(new Set(ids).size).toBe(PLATFORMS.length)
    expect(new Set(targets).size).toBe(PLATFORMS.length)
  })

  it("covers every release target", () => {
    const targets = PLATFORMS.map((platform) => platform.target)
    expect(targets.toSorted()).toEqual([
      "aarch64-apple-darwin",
      "aarch64-unknown-linux-gnu",
      "x86_64-apple-darwin",
      "x86_64-pc-windows-msvc",
      "x86_64-unknown-linux-gnu",
      "x86_64-unknown-linux-musl",
    ])
  })

  it("names packages and binaries", () => {
    expect(packageName("linux-x64")).toBe("@envsift/cli-linux-x64")
    expect(binaryName("win32")).toBe("envsift.exe")
    expect(binaryName("darwin")).toBe("envsift")
    expect(binaryName("linux")).toBe("envsift")
  })
})

describe("libc detection", () => {
  it("reads glibc from the Node.js report", () => {
    const report = { header: { glibcVersionRuntime: "2.39" } }
    expect(libcFromReport(report)).toBe("glibc")
  })

  it("treats a report without glibc as musl", () => {
    expect(libcFromReport({ header: {} })).toBe("musl")
  })

  it("falls back to glibc when the report is unusable", () => {
    expect(libcFromReport(undefined)).toBe("glibc")
    expect(libcFromReport({ header: null })).toBe("glibc")
  })

  it("only detects libc on Linux", () => {
    expect(detectLibc("darwin")).toBeUndefined()
    expect(detectLibc("win32")).toBeUndefined()
  })
})

describe("candidate platforms", () => {
  const cases: [string, string, Libc | undefined, string[]][] = [
    ["linux", "x64", "glibc", ["linux-x64", "linux-x64-musl"]],
    ["linux", "x64", "musl", ["linux-x64-musl"]],
    ["linux", "arm64", "glibc", ["linux-arm64"]],
    ["linux", "arm64", "musl", []],
    ["linux", "ia32", "glibc", []],
    ["darwin", "arm64", undefined, ["darwin-arm64", "darwin-x64"]],
    ["darwin", "x64", undefined, ["darwin-x64"]],
    ["win32", "x64", undefined, ["win32-x64"]],
    ["win32", "arm64", undefined, ["win32-x64"]],
    ["freebsd", "x64", undefined, []],
  ]

  it.each(cases)("%s %s %s", (platform, arch, libc, expected) => {
    expect(candidatePlatforms(host(platform, arch, libc))).toEqual(expected)
  })

  it("only names packages that exist", () => {
    const ids = new Set(PLATFORMS.map((platform) => platform.id))
    for (const [platform, arch, libc] of cases) {
      for (const id of candidatePlatforms(host(platform, arch, libc))) {
        expect(ids.has(id)).toBe(true)
      }
    }
  })
})

describe("resolveBinary", () => {
  const linux = host("linux", "x64", "glibc")

  it("returns the binary inside the matching package", () => {
    const binary = resolveFor(linux, ["linux-x64"])
    expect(binary).toBe(`${ROOT}/@envsift/cli-linux-x64/bin/envsift`)
  })

  it("uses envsift.exe on Windows", () => {
    const binary = resolveFor(host("win32", "x64"), ["win32-x64"])
    expect(binary).toMatch(/cli-win32-x64[/\\]bin[/\\]envsift\.exe$/)
  })

  it("falls back to the next candidate", () => {
    const { requests, resolvePackage } = installed("darwin-x64")
    const mac = host("darwin", "arm64")
    const binary = resolveBinary({ ...mac, env: {}, resolvePackage })
    expect(binary).toContain("cli-darwin-x64")
    expect(requests).toEqual([
      "@envsift/cli-darwin-arm64/package.json",
      "@envsift/cli-darwin-x64/package.json",
    ])
  })

  it("prefers ENVSIFT_BINARY over installed packages", () => {
    const env = { ENVSIFT_BINARY: "/opt/envsift/bin/envsift" }
    const binary = resolveFor(linux, ["linux-x64"], env)
    expect(binary).toBe("/opt/envsift/bin/envsift")
  })

  it("ignores an empty ENVSIFT_BINARY", () => {
    const binary = resolveFor(linux, ["linux-x64"], { ENVSIFT_BINARY: "" })
    expect(binary).toContain("cli-linux-x64")
  })

  it("explains unsupported platforms", () => {
    const error = errorOf(() => resolveFor(host("freebsd", "x64"), []))
    expect(error.code).toBe("unsupported")
    expect(error.message).toContain("freebsd-x64")
    expect(error.message).toContain("cargo install")
    expect(error.message).toContain("ENVSIFT_BINARY")
  })

  it("mentions musl for unsupported musl hosts", () => {
    const error = errorOf(() => resolveFor(host("linux", "arm64", "musl"), []))
    expect(error.message).toContain("linux-arm64 (musl)")
  })

  it("explains a missing optional dependency", () => {
    const error = errorOf(() => resolveFor(linux, []))
    expect(error.code).toBe("missing")
    expect(error.message).toContain("@envsift/cli-linux-x64")
    expect(error.message).toContain("--include=optional")
  })
})
