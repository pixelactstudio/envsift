import { useMemo, useState } from "react"
import { createFileRoute } from "@tanstack/react-router"

import { EnvEditor, OutputPanel, ToolPage } from "@/components/tool-ui"
import { Badge } from "@/components/ui/badge"
import { NativeSelect, NativeSelectOption } from "@/components/ui/native-select"
import { useToolCompletion } from "@/lib/analytics"
import { generateExample, parseEnv } from "@envsift/core"
import { seoHead } from "@/lib/seo"
import { plural } from "@/lib/utils"

export const Route = createFileRoute("/example")({
  head: () =>
    seoHead(
      "Free .env.example Generator — Remove Secret Values",
      "Generate a safe .env.example template by removing environment variable values locally in your browser.",
      "/example",
      { image: "example", kind: "tool" }
    ),
  component: ExamplePage,
})

function ExamplePage() {
  const [source, setSource] = useState("")
  const [mode, setMode] = useState<"preserve" | "sort">("preserve")
  const document = useMemo(() => parseEnv(source), [source])
  const output = useMemo(
    () => generateExample(source, mode === "sort"),
    [source, mode]
  )
  const hasError = document.issues.some(({ severity }) => severity === "error")
  useToolCompletion({
    tool: "example",
    operation: source,
    active: Boolean(source.trim() && (document.entries.length || hasError)),
    variableCount: document.entries.length,
    errorCode: hasError ? "invalid_input" : undefined,
  })

  return (
    <ToolPage
      tool="example"
      title=".env.example Generator"
      description="Turn a real ENV file into a shareable template. Values are removed locally, also from commented-out lines, before you copy or download anything."
    >
      <div className="mb-4 flex flex-wrap items-center gap-3 border bg-muted/30 p-3">
        <label htmlFor="example-mode" className="text-xs font-medium">
          Output order
        </label>
        <NativeSelect
          id="example-mode"
          value={mode}
          onChange={(event) => setMode(event.target.value as typeof mode)}
        >
          <NativeSelectOption value="preserve">
            Preserve comments and order
          </NativeSelectOption>
          <NativeSelectOption value="sort">
            Sort and deduplicate keys
          </NativeSelectOption>
        </NativeSelect>
        <Badge variant="outline">
          {plural(document.entries.length, "variable")} found
        </Badge>
        {document.duplicateKeys.length ? (
          <Badge variant="destructive">
            {plural(document.duplicateKeys.length, "duplicate key")}
          </Badge>
        ) : null}
      </div>
      <div className="grid gap-4 lg:grid-cols-2">
        <EnvEditor
          tool="example"
          fileCount={1}
          id="example-input"
          label="Source ENV"
          description="Comments and blank lines are preserved unless sorted output is selected."
          value={source}
          onChange={setSource}
        />
        <OutputPanel
          tool="example"
          id="example-output"
          label="Safe template"
          description="Keys and passwords in comments are blanked. Still read the comments before committing."
          value={output}
          filename=".env.example"
        />
      </div>
    </ToolPage>
  )
}
