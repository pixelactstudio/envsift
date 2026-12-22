import { useState } from "react"
import { CheckIcon, ClipboardIcon } from "lucide-react"

import { Button } from "@/components/ui/button"
import type { InstallMethod } from "@/data/cli-commands"
import { useAnalytics } from "@/lib/analytics"
import { copyText } from "@/lib/clipboard"

/** One way to install the CLI, with a copy button. Goes in a list. */
export function InstallRow({ method }: { method: InstallMethod }) {
  const track = useAnalytics()
  const [status, setStatus] = useState<"idle" | "copied" | "failed">("idle")

  async function copy() {
    try {
      await copyText(method.command)
      setStatus("copied")
      track("install command copied", { method: method.id })
    } catch {
      setStatus("failed")
    }
  }

  return (
    <li className="mb-4 flex flex-wrap items-center gap-3 border bg-muted/30 p-3">
      <span className="text-xs font-medium">{method.label}</span>
      <code className="min-w-0 flex-1 basis-full font-mono text-xs [overflow-wrap:anywhere] sm:basis-0">
        {method.command}
      </code>
      <Button
        type="button"
        variant="outline"
        size="sm"
        onClick={copy}
        aria-label={`Copy the ${method.label} install command`}
      >
        {status === "copied" ? (
          <CheckIcon data-icon="inline-start" />
        ) : (
          <ClipboardIcon data-icon="inline-start" />
        )}
        {{ idle: "Copy", copied: "Copied", failed: "Copy failed" }[status]}
      </Button>
    </li>
  )
}
