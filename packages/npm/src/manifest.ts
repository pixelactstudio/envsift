import { PLATFORMS, packageName } from "../envsift/lib/platform.js"
import type { PlatformInfo } from "../envsift/lib/platform.js"

export interface PackageManifest {
  name: string
  version: string
  [key: string]: unknown
}

const REPOSITORY_URL = "git+https://github.com/pixelactstudio/envsift.git"
const HOMEPAGE = "https://envsift.damnlabs.com"
const VERSION_PATTERN =
  /^\d+\.\d+\.\d+(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+[0-9A-Za-z.-]+)?$/

export function isValidVersion(version: string): boolean {
  return VERSION_PATTERN.test(version)
}

// Prereleases go to the "next" dist-tag so `npm install @envsift/cli` stays stable.
export function distTag(version: string): string {
  return version.includes("-") ? "next" : "latest"
}

export function platformManifest(
  platform: PlatformInfo,
  version: string
): PackageManifest {
  const manifest: PackageManifest = {
    name: packageName(platform.id),
    version,
    description: `The envsift CLI binary for ${platform.target}.`,
    license: "Apache-2.0",
    homepage: HOMEPAGE,
    repository: {
      type: "git",
      url: REPOSITORY_URL,
      directory: "packages/npm",
    },
    os: [platform.os],
    cpu: [platform.cpu],
    files: ["bin"],
    preferUnplugged: true,
  }
  if (platform.libc !== undefined) manifest.libc = [platform.libc]
  return manifest
}

export function wrapperManifest(
  template: PackageManifest,
  version: string
): PackageManifest {
  const optionalDependencies: Record<string, string> = {}
  for (const platform of PLATFORMS) {
    optionalDependencies[packageName(platform.id)] = version
  }
  return { ...template, version, optionalDependencies }
}
