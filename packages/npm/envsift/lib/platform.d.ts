export type Libc = "glibc" | "musl"

export interface PlatformInfo {
  id: string
  os: string
  cpu: string
  libc: Libc | undefined
  target: string
}

export interface HostInfo {
  platform: string
  arch: string
  libc: Libc | undefined
}

export interface ResolveOptions extends HostInfo {
  env: Record<string, string | undefined>
  resolvePackage: (request: string) => string
}

export type LauncherErrorCode = "unsupported" | "missing"

export declare const PLATFORMS: readonly PlatformInfo[]

export declare class LauncherError extends Error {
  constructor(code: LauncherErrorCode, message: string)
  readonly code: LauncherErrorCode
}

export declare function packageName(id: string): string
export declare function binaryName(os: string): string
export declare function libcFromReport(report: unknown): Libc
export declare function detectLibc(platform?: string): Libc | undefined
export declare function candidatePlatforms(host: HostInfo): string[]
export declare function describePlatform(host: HostInfo): string
export declare function resolveBinary(options: ResolveOptions): string
