import { useEffect } from "react"

import { contentSizeBucket, useAnalytics } from "@/lib/analytics"
import type { ToolInput, WebMcpTool } from "@/lib/webmcp-tools"

type ModelContext = {
  registerTool: (
    tool: Omit<WebMcpTool, "execute"> & {
      execute: (input: ToolInput) => string | Promise<string>
    },
    options?: { signal?: AbortSignal }
  ) => Promise<void>
}

/**
 * Registers the WebMCP tools when the browser exposes `document.modelContext`.
 * The tools and the env engine they use load on demand, so pages without an
 * agent never download them.
 */
export function WebMcp() {
  const track = useAnalytics()

  useEffect(() => {
    const modelContext = (
      document as Document & { modelContext?: ModelContext }
    ).modelContext
    if (!modelContext) return

    const controller = new AbortController()
    void import("@/lib/webmcp-tools")
      .then(({ WEBMCP_TOOLS, inputLength }) => {
        if (controller.signal.aborted) return
        WEBMCP_TOOLS.forEach((tool) => {
          void modelContext
            .registerTool(
              {
                ...tool,
                execute: async (input) => {
                  try {
                    const output = tool.execute(input)
                    track("webmcp tool called", {
                      tool: tool.name,
                      result: "success",
                      input_size: contentSizeBucket(inputLength(input)),
                    })
                    return output
                  } catch (error) {
                    track("webmcp tool called", {
                      tool: tool.name,
                      result: "failure",
                      input_size: contentSizeBucket(inputLength(input)),
                    })
                    throw error
                  }
                },
              },
              { signal: controller.signal }
            )
            .catch(() => {
              // Unsupported permission policies leave the visible app unaffected.
            })
        })
      })
      .catch(() => {
        // A failed chunk load only means the tools are not offered on this page.
      })

    return () => controller.abort()
  }, [track])

  return null
}
