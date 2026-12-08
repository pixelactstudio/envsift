import { writeFileSync } from "node:fs"
import { join } from "node:path"
import { gzipSync } from "node:zlib"
import viteReact from "@vitejs/plugin-react"
import type { Plugin } from "vite"
import { defineConfig } from "vite-plus"

/** The single-file report must stay small: it is embedded in the CLI. */
const MAX_GZIP_BYTES = 150 * 1024

const CONTENT_SECURITY_POLICY = [
  "default-src 'none'",
  "script-src 'unsafe-inline'",
  "style-src 'unsafe-inline'",
  "img-src data:",
  "base-uri 'none'",
  "form-action 'none'",
].join("; ")

function escapeRegExp(value: string) {
  return value.replaceAll(/[.*+?^${}()|[\]\\]/g, "\\$&")
}

/** Keeps `</script` inside inlined code from closing the script element. */
function escapeInlineScript(code: string) {
  return code.replaceAll(/<\/script/gi, "<\\/script")
}

/**
 * Inlines the built JS and CSS into one self-contained `dist/report.html`
 * that makes no network requests.
 */
function singleFileReport(): Plugin {
  return {
    name: "envsift:single-file-report",
    apply: "build",
    enforce: "post",
    transformIndexHtml(html) {
      return html.replace(
        "<head>",
        `<head>\n    <meta http-equiv="Content-Security-Policy" content="${CONTENT_SECURITY_POLICY}" />`
      )
    },
    writeBundle(options, bundle) {
      const page = bundle["index.html"]
      if (!page || page.type !== "asset") {
        throw new Error("The report build did not produce index.html.")
      }
      let html = String(page.source)
      for (const [fileName, output] of Object.entries(bundle)) {
        const name = escapeRegExp(fileName)
        if (output.type === "chunk") {
          const tag = new RegExp(
            `<script[^>]*src="[^"]*${name}"[^>]*></script>`
          )
          const code = escapeInlineScript(output.code)
          const script = `<script type="module">${code}</script>`
          html = html.replace(tag, () => script)
        } else if (fileName.endsWith(".css")) {
          const tag = new RegExp(`<link[^>]*href="[^"]*${name}"[^>]*>`)
          const css = String(output.source)
          html = html.replace(tag, () => `<style>${css}</style>`)
        }
      }
      if (/<script[^>]*\ssrc=|<link[^>]*stylesheet/.test(html)) {
        throw new Error("report.html still references external files.")
      }
      const size = gzipSync(html).byteLength
      if (size > MAX_GZIP_BYTES) {
        throw new Error(
          `report.html is ${Math.round(size / 1024)} KB gzipped; the limit is 150 KB.`
        )
      }
      writeFileSync(join(options.dir ?? "dist", "report.html"), html)
    },
  }
}

export default defineConfig({
  plugins: [viteReact(), singleFileReport()],
  build: {
    target: "es2022",
    modulePreload: false,
    cssCodeSplit: false,
    assetsInlineLimit: Number.MAX_SAFE_INTEGER,
    chunkSizeWarningLimit: 1024,
  },
  test: {
    passWithNoTests: true,
    coverage: {
      provider: "v8",
      reporter: ["text-summary", "lcov"],
      include: ["src/**/*.{ts,tsx}"],
      exclude: ["src/main.tsx"],
    },
    projects: [
      {
        extends: true,
        test: {
          name: "unit",
          environment: "node",
          include: ["src/**/*.test.ts"],
        },
      },
      {
        extends: true,
        test: {
          name: "integration",
          environment: "jsdom",
          include: ["src/**/*.test.tsx"],
        },
      },
    ],
  },
})
