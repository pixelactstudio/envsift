function optionalEnv(name: string, fallback = "") {
  return process.env[name]?.trim() || fallback
}

export function requireEnv(name: string): string {
  const value = optionalEnv(name)
  if (!value) throw new Error(`Set ${name}`)
  return value
}

export const readFlag = (key: string): boolean => process.env[key as keyof NodeJS.ProcessEnv] === "1"

export const label = (name: string) => name.toLowerCase()

export function setEnv(name: string, value: string) {
  process.env[name] = value
}

export function first(names: string[], index: number) {
  return process.env[names[index]]
}

export const region = optionalEnv("REGION", "eu") // reads: REGION
