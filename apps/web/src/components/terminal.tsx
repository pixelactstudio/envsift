import { cn } from "@/lib/utils"

/** Terminal output as envsift prints it. Lines starting with `$ ` were typed. */
export function Terminal({
  lines,
  caption,
}: {
  lines: readonly string[]
  caption: string
}) {
  return (
    <figure className="min-w-0">
      <pre className="border bg-muted/40 p-4 font-mono text-xs/relaxed [overflow-wrap:anywhere] whitespace-pre-wrap">
        <code>
          {lines.map((line, index) => (
            <span
              key={`${index}-${line}`}
              className={cn(
                "block",
                line.startsWith("$ ")
                  ? "text-foreground"
                  : "text-muted-foreground"
              )}
            >
              {line || " "}
            </span>
          ))}
        </code>
      </pre>
      <figcaption className="mt-2 text-xs text-muted-foreground">
        {caption}
      </figcaption>
    </figure>
  )
}
