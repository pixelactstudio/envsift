import { tanstackStart } from "@tanstack/react-start/plugin/vite"
import viteReact from "@vitejs/plugin-react"
import tailwindcss from "@tailwindcss/vite"
import { defineConfig } from "vite-plus"

import { SITE_CONFIG } from "./src/constants/site"

const config = defineConfig({
  resolve: { tsconfigPaths: true },
  plugins: [
    tailwindcss(),
    tanstackStart({
      prerender: { enabled: true, crawlLinks: true, failOnError: true },
      sitemap: { enabled: true, host: SITE_CONFIG.url },
      pages: [
        { path: "/send" },
        { path: "/request" },
        { path: "/handover" },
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
