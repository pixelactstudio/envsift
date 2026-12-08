import { fileURLToPath } from "node:url"
import { defineConfig, devices } from "@playwright/test"

const PORT = 4173
const BASE_URL = `http://127.0.0.1:${PORT}`
const WEB_CWD = fileURLToPath(new URL("../web/", import.meta.url))
const isCI = Boolean(process.env.CI)

export default defineConfig({
  testDir: "./tests",
  fullyParallel: true,
  forbidOnly: isCI,
  retries: isCI ? 1 : 0,
  reporter: isCI ? [["github"], ["html", { open: "never" }]] : "list",
  use: {
    baseURL: BASE_URL,
    trace: "retain-on-failure",
  },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
  webServer: {
    command: `vp preview --host 127.0.0.1 --port ${PORT} --strictPort`,
    cwd: WEB_CWD,
    url: BASE_URL,
    reuseExistingServer: !isCI,
    timeout: 120_000,
    env: { VITE_POSTHOG_KEY: "" },
  },
})
