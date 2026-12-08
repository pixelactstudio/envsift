// Cloudflare Pages builds the repository root with `pnpm build` and serves `dist/client`.
// Turbo builds the site inside apps/web, so copy its output where Pages expects it.
import { cpSync, existsSync, rmSync } from "node:fs"
import { fileURLToPath } from "node:url"

const source = fileURLToPath(
  new URL("../apps/web/dist/client", import.meta.url)
)
const target = fileURLToPath(new URL("../dist/client", import.meta.url))

if (!existsSync(source)) {
  console.error(`Missing web build output at ${source}`)
  process.exit(1)
}

rmSync(target, { recursive: true, force: true })
cpSync(source, target, { recursive: true })
console.info(`Copied ${source} to ${target}`)
