import { tanstackStart } from "@tanstack/react-start/plugin/vite"
import viteReact from "@vitejs/plugin-react"
import tailwindcss from "@tailwindcss/vite"
import { defineConfig } from "vite-plus"

import { SITE_CONFIG } from "./src/constants/site"

const config = defineConfig({
  resolve: { tsconfigPaths: true },
  // Prerendering fetches each page from the preview server. One fixed address,
  // because "localhost" can listen on ::1 and time out on a slow builder.
  preview: { host: "127.0.0.1" },
  plugins: [
    tailwindcss(),
    tanstackStart({
      prerender: {
        enabled: true,
        crawlLinks: true,
        failOnError: true,
        // Write compare.html, not compare/index.html: Cloudflare Pages then
        // serves /compare as is instead of redirecting it to /compare/.
        autoSubfolderIndex: false,
      },
      sitemap: { enabled: true, host: SITE_CONFIG.url },
      pages: [
        { path: "/send" },
        { path: "/request" },
        { path: "/o", sitemap: { exclude: true } },
        {
          path: "/404",
          sitemap: { exclude: true },
          prerender: { enabled: true, outputPath: "/404.html" },
        },
      ],
    }),
    viteReact(),
  ],
  test: {
    passWithNoTests: true,
    coverage: {
      provider: "v8",
      reporter: ["text-summary", "lcov"],
      include: ["src/**/*.{ts,tsx}"],
      exclude: ["src/routeTree.gen.ts", "src/components/ui/**"],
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

export default config
