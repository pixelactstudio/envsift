// @vitest-environment jsdom

import { createElement } from "react"
import { render, waitFor } from "@testing-library/react"
import { beforeEach, expect, it, vi } from "vite-plus/test"

beforeEach(() => {
  vi.resetModules()
  vi.stubEnv("VITE_POSTHOG_KEY", "")
})

it("exposes every existing ENV operation without returning validator values", async () => {
  const { WEBMCP_TOOLS } = await import("./webmcp-tools")

  expect(WEBMCP_TOOLS.map(({ name }) => name)).toEqual([
    "compare_env_files",
    "validate_env_file",
    "format_env_file",
    "generate_env_example",
    "merge_env_files",
    "convert_env_file",
    "score_env_file",
    "explain_env_var",
  ])

  const validate = WEBMCP_TOOLS.find(
    ({ name }) => name === "validate_env_file"
  )!
  const validation = validate.execute({
    source: "DATABASE_URL=secret-value\nEMPTY=",
  })
  expect(validation).toContain('"variable_count":2')
  expect(validation).not.toContain("secret-value")

  const format = WEBMCP_TOOLS.find(({ name }) => name === "format_env_file")!
  expect(format.execute({ source: "B=2\nA=hello world" })).toBe(
    'A="hello world"\nB=2'
  )
})

it("registers tools progressively and cleans them up with one abort signal", async () => {
  const registered: Array<Record<string, unknown>> = []
  const signals: AbortSignal[] = []
  const registerTool = vi.fn(
    async (
      tool: Record<string, unknown>,
      options?: { signal?: AbortSignal }
    ) => {
      registered.push(tool)
      if (options?.signal) signals.push(options.signal)
    }
  )
  Object.defineProperty(document, "modelContext", {
    configurable: true,
    value: { registerTool },
  })

  const { WebMcp } = await import("./webmcp")
  const view = render(createElement(WebMcp))
  // The tools load on demand, so registration waits for their chunk.
  await waitFor(() => expect(registerTool).toHaveBeenCalledTimes(8), {
    timeout: 5_000,
  })
  expect(signals).toHaveLength(8)
  expect(signals.every((signal) => !signal.aborted)).toBe(true)

  view.unmount()
  expect(signals.every((signal) => signal.aborted)).toBe(true)
  expect(registered).toHaveLength(8)
})

it("scores ENV files without returning values", async () => {
  const { WEBMCP_TOOLS } = await import("./webmcp-tools")
  const score = WEBMCP_TOOLS.find(({ name }) => name === "score_env_file")!

  const output = JSON.parse(
    score.execute({
      source: "JWT_SECRET=changeme\nPORT=1\nPORT=2",
      example: "PORT=\nMISSING_HERE=",
    })
  )
  expect(output.score).toBeLessThan(100)
  expect(output.categories).toHaveLength(7)
  const names = output.findings.map(
    ({ variable }: { variable?: string }) => variable
  )
  expect(names).toEqual(
    expect.arrayContaining(["JWT_SECRET", "PORT", "MISSING_HERE"])
  )
  expect(JSON.stringify(output)).not.toContain("changeme")
  expect(() => score.execute({ source: 42 })).toThrow(
    "source must be a string."
  )
})

it("explains undefined variables with the why engine", async () => {
  const { WEBMCP_TOOLS } = await import("./webmcp-tools")
  const explain = WEBMCP_TOOLS.find(({ name }) => name === "explain_env_var")!

  const output = JSON.parse(
    explain.execute({
      variable: "API_URL",
      stack: "next",
      side: "client",
      location: "env",
      when: "dev",
      restarted: true,
    })
  )
  expect(output.diagnosis.id).toBe("client-prefix-missing")
  expect(output.client_prefix).toBe("missing")
  expect(output.cli).toBe("envsift why API_URL")
  expect(output.load_order.length).toBeGreaterThan(0)

  const rails = () => explain.execute({ variable: "API_URL", stack: "rails" })
  expect(rails).toThrow("stack must be one of")
  const invalid = () => explain.execute({ variable: "9LIVES", stack: "next" })
  expect(invalid).toThrow("portable ENV variable name")
})

it("does not load the tools when the browser has no model context", async () => {
  Reflect.deleteProperty(document, "modelContext")
  let loads = 0
  vi.doMock("./webmcp-tools", () => {
    loads += 1
    return { WEBMCP_TOOLS: [], inputLength: () => 0 }
  })

  const { WebMcp } = await import("./webmcp")
  const view = render(createElement(WebMcp))
  await vi.dynamicImportSettled()
  view.unmount()

  expect(loads).toBe(0)
  vi.doUnmock("./webmcp-tools")
})
