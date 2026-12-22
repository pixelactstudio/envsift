import { useEffect, useMemo, useState } from "react"
import { createFileRoute } from "@tanstack/react-router"
import {
  CheckIcon,
  ClipboardIcon,
  DownloadIcon,
  ImageIcon,
  SparklesIcon,
  TerminalIcon,
} from "lucide-react"

import { EnvEditor, ToolPage } from "@/components/tool-ui"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import {
  Card,
  CardAction,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card"
import {
  DEFAULT_SECRET_RULES,
  scoreBadgeMarkdown,
  scoreEnv,
} from "@envsift/core"
import type { EnvScore, ScoreSeverity } from "@envsift/core"
import {
  useAnalytics,
  useToolCompletion,
  variableCountBucket,
} from "@/lib/analytics"
import { copyText } from "@/lib/clipboard"
import { scoreCardData } from "@/lib/score-share"
import { seoHead } from "@/lib/seo"
import { cn, plural } from "@/lib/utils"

export const Route = createFileRoute("/score")({
  head: () =>
    seoHead(
      "Free .env Validator — Check and Score an ENV File",
      "Validate a .env file in your browser: syntax errors, leaked and weak secrets, public prefixes, duplicates and drift from .env.example, with a score.",
      "/score",
      { image: "validator", kind: "tool" }
    ),
  component: ScorePage,
})

const SAMPLE_ENV = [
  "# Sample file with fake values",
  "DATABASE_URL=postgres://localhost:5432/app",
  "PORT=3000",
  "PORT=4000",
  "JWT_SECRET=changeme",
  "NEXT_PUBLIC_ADMIN_PASSWORD=letmein",
  "session_timeout=3600",
  "GREETING=hello world",
  "SMTP_PASSWORD=",
].join("\n")
const SAMPLE_EXAMPLE = [
  "DATABASE_URL=",
  "PORT=",
  "JWT_SECRET=",
  "STRIPE_WEBHOOK_SECRET=",
].join("\n")

const SEVERITY_BADGE: Record<
  ScoreSeverity,
  "destructive" | "default" | "secondary" | "outline"
> = {
  critical: "destructive",
  high: "destructive",
  medium: "secondary",
  low: "outline",
}

function gradeClass(grade: EnvScore["grade"]) {
  if (grade === "A") return "text-emerald-600 dark:text-emerald-400"
  if (grade === "B") return "text-lime-600 dark:text-lime-400"
  if (grade === "C") return "text-yellow-600 dark:text-yellow-400"
  if (grade === "D") return "text-orange-600 dark:text-orange-400"
  return "text-destructive"
}

function barClass(score: number) {
  if (score >= 90) return "bg-emerald-500"
  if (score >= 70) return "bg-yellow-500"
  if (score >= 40) return "bg-orange-500"
  return "bg-destructive"
}

function ScorePage() {
  const track = useAnalytics()
  const [source, setSource] = useState("")
  const [example, setExample] = useState("")
  const result = useMemo(
    () => scoreEnv(source, { example, rules: DEFAULT_SECRET_RULES }),
    [source, example]
  )
  const hasInput = Boolean(source.trim())
  const hasError = result.findings.some(({ id }) =>
    id.startsWith("format:error:")
  )

  useToolCompletion({
    tool: "score",
    operation: `${source}\u0000${example}`,
    active: hasInput,
    variableCount: result.variableCount,
    errorCode: hasError ? "invalid_input" : undefined,
  })

  useEffect(() => {
    if (!hasInput) return
    const timeout = window.setTimeout(() => {
      track("score computed", {
        grade: result.grade,
        variable_count: variableCountBucket(result.variableCount),
        has_example: result.exampleProvided ? "yes" : "no",
      })
    }, 800)
    return () => window.clearTimeout(timeout)
  }, [
    hasInput,
    result.grade,
    result.variableCount,
    result.exampleProvided,
    track,
  ])

  return (
    <ToolPage
      tool="score"
      title="ENV Validator"
      description="Find errors and leaked secrets in a .env file and grade it from 0 to 100. Every finding names the variable and the fix, never the value, and everything runs in this tab."
    >
      <div className="mb-4 flex flex-wrap items-center gap-3 border bg-muted/30 p-3">
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={() => {
            setSource(SAMPLE_ENV)
            setExample(SAMPLE_EXAMPLE)
          }}
        >
          <SparklesIcon data-icon="inline-start" />
          Try a sample
        </Button>
        <p className="text-xs text-muted-foreground">
          The sample uses fake values. Your own file never leaves the browser.
        </p>
      </div>
      <div className="grid gap-4 lg:grid-cols-2">
        <EnvEditor
          tool="score"
          fileCount={1}
          id="score-env"
          label=".env file"
          description={plural(result.variableCount, "variable")}
          value={source}
          onChange={setSource}
        />
        <EnvEditor
          tool="score"
          fileCount={2}
          id="score-example"
          label=".env.example (optional)"
          description="Adds the missing-from-example checks."
          value={example}
          onChange={setExample}
          placeholder={"# Paste the matching template\nDATABASE_URL=\nAPI_KEY="}
        />
      </div>
      {hasInput ? (
        <ScoreResult result={result} />
      ) : (
        <Card className="mt-4">
          <CardContent>
            <div className="border border-dashed px-4 py-10 text-center text-sm text-muted-foreground">
              Paste or load a .env file to get its score.
            </div>
          </CardContent>
        </Card>
      )}
    </ToolPage>
  )
}

function ScoreResult({ result }: { result: EnvScore }) {
  const cardData = useMemo(() => scoreCardData(result), [result])

  return (
    <div className="mt-4 grid gap-4 lg:grid-cols-[1fr_1.4fr]">
      <Card>
        <CardHeader>
          <CardTitle>Score</CardTitle>
          <CardDescription>{cardData.band}</CardDescription>
        </CardHeader>
        <CardContent className="space-y-6">
          <div className="flex items-end gap-4">
            <p
              id="score-value"
              className="text-6xl font-semibold tracking-tight tabular-nums"
            >
              {result.score}
              <span className="text-xl text-muted-foreground">/100</span>
            </p>
            <p
              className={cn(
                "pb-2 text-2xl font-semibold",
                gradeClass(result.grade)
              )}
            >
              Grade {result.grade}
            </p>
          </div>
          <p className="text-sm/relaxed text-muted-foreground italic">
            {cardData.roast}
          </p>
          <ul className="grid gap-3" aria-label="Category breakdown">
            {result.categories.map((category) => (
              <li key={category.id}>
                <div className="flex items-center justify-between gap-2 text-xs">
                  <span className="font-medium">{category.label}</span>
                  <span className="text-muted-foreground">
                    {!category.checked
                      ? "add .env.example"
                      : category.findings
                        ? `${category.findings} found`
                        : "clean"}
                  </span>
                </div>
                <div className="mt-1.5 h-1.5 bg-muted">
                  <div
                    className={cn(
                      "h-full",
                      category.checked ? barClass(category.score) : ""
                    )}
                    style={{
                      width: `${category.checked ? category.score : 0}%`,
                    }}
                  />
                </div>
              </li>
            ))}
          </ul>
        </CardContent>
      </Card>

      <Card className="min-w-0">
        <CardHeader>
          <CardTitle>Findings</CardTitle>
          <CardDescription>
            {result.findings.length
              ? `${result.findings.length} to fix, most severe first.`
              : "Nothing to fix."}
          </CardDescription>
        </CardHeader>
        <CardContent>
          {result.findings.length ? (
            <ol className="env-scrollbar grid max-h-[32rem] gap-2 overflow-auto">
              {result.findings.map((finding) => (
                <li key={finding.id} className="border p-3">
                  <div className="flex flex-wrap items-center gap-2">
                    <Badge variant={SEVERITY_BADGE[finding.severity]}>
                      {finding.severity}
                    </Badge>
                    {finding.variable ? (
                      <code className="text-xs font-medium">
                        {finding.variable}
                      </code>
                    ) : null}
                    {finding.line ? (
                      <span className="text-xs text-muted-foreground">
                        {finding.file === "example" ? ".env.example " : ""}
                        line {finding.line}
                      </span>
                    ) : null}
                  </div>
                  <p className="mt-2 text-sm font-medium">{finding.title}</p>
                  <p className="mt-1 text-xs/relaxed text-muted-foreground">
                    {finding.fix}
                  </p>
                  {finding.revokeUrl ? (
                    <a
                      href={finding.revokeUrl}
                      target="_blank"
                      rel="noreferrer"
                      className="mt-1 inline-block text-xs text-primary underline underline-offset-3"
                    >
                      Rotate the {finding.provider ?? "provider"} key
                    </a>
                  ) : null}
                </li>
              ))}
            </ol>
          ) : (
            <div className="border border-dashed px-4 py-10 text-center text-sm text-muted-foreground">
              No findings. Frame it.
            </div>
          )}
        </CardContent>
      </Card>

      <ShareCard result={result} />

      <Card>
        <CardHeader>
          <CardTitle className="flex items-center gap-2">
            <TerminalIcon className="size-4" />
            Score a whole project
          </CardTitle>
          <CardDescription>
            The CLI scores every env file together with how your code reads each
            variable, on your machine.
          </CardDescription>
        </CardHeader>
        <CardContent>
          <pre className="border bg-muted/40 p-3 text-xs">envsift report</pre>
        </CardContent>
      </Card>
    </div>
  )
}

function ShareCard({ result }: { result: EnvScore }) {
  const track = useAnalytics()
  const cardData = useMemo(() => scoreCardData(result), [result])
  const cardJson = useMemo(() => JSON.stringify(cardData), [cardData])
  const badge = scoreBadgeMarkdown(result)
  const [image, setImage] = useState<{ blob: Blob; url: string }>()
  const [status, setStatus] = useState("")

  useEffect(() => {
    let cancelled = false
    let url = ""
    const timeout = window.setTimeout(() => {
      // The canvas code only loads once there is something to draw.
      void import("@/lib/score-card")
        .then(async ({ canvasToPng, drawScoreCard }) => {
          const canvas = document.createElement("canvas")
          drawScoreCard(canvas, JSON.parse(cardJson))
          const blob = await canvasToPng(canvas)
          if (cancelled) return
          url = URL.createObjectURL(blob)
          setImage({ blob, url })
        })
        .catch(() => {
          if (!cancelled) setStatus("The share card could not be drawn.")
        })
    }, 250)

    return () => {
      cancelled = true
      window.clearTimeout(timeout)
      if (url) URL.revokeObjectURL(url)
    }
  }, [cardJson])

  function download() {
    if (!image) return
    const anchor = document.createElement("a")
    anchor.href = image.url
    anchor.download = `envsift-score-${result.score}.png`
    anchor.click()
    track("output downloaded", { tool: "score" })
    track("score shared", { method: "download" })
  }

  async function copyImage() {
    if (!image) return
    try {
      await navigator.clipboard.write([
        new ClipboardItem({ "image/png": image.blob }),
      ])
      setStatus("Image copied.")
      track("score shared", { method: "clipboard_image" })
    } catch {
      setStatus("Your browser blocked copying images. Download it instead.")
      track("tool error", { tool: "score", error_code: "copy_failed" })
    }
  }

  async function copyBadge() {
    try {
      await copyText(badge)
      setStatus("Badge markdown copied.")
      track("output copied", { tool: "score" })
      track("score shared", { method: "badge" })
    } catch {
      setStatus("Copy failed. Select the markdown and copy it manually.")
      track("tool error", { tool: "score", error_code: "copy_failed" })
    }
  }

  return (
    <Card className="min-w-0 lg:col-span-2">
      <CardHeader>
        <CardTitle>Share it</CardTitle>
        <CardDescription>
          The card and badge show the score, counts, and variable names. No
          values.
        </CardDescription>
        <CardAction className="flex flex-wrap gap-2">
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={!image}
            onClick={download}
          >
            <DownloadIcon data-icon="inline-start" />
            Download PNG
          </Button>
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={!image}
            onClick={copyImage}
          >
            <ImageIcon data-icon="inline-start" />
            Copy image
          </Button>
        </CardAction>
      </CardHeader>
      <CardContent className="grid gap-4 lg:grid-cols-[1.4fr_1fr]">
        <figure
          data-testid="score-card"
          data-card={cardJson}
          className="aspect-[1200/630] border bg-muted/30"
        >
          {image ? (
            <img
              src={image.url}
              alt={`Share card: ${result.score}/100, grade ${result.grade}`}
              className="size-full object-contain"
            />
          ) : null}
        </figure>
        <div className="min-w-0 space-y-3">
          <p className="text-xs font-medium">README badge</p>
          <pre className="env-scrollbar overflow-x-auto border bg-muted/40 p-3 text-xs break-all whitespace-pre-wrap">
            {badge}
          </pre>
          <Button type="button" variant="outline" size="sm" onClick={copyBadge}>
            {status === "Badge markdown copied." ? (
              <CheckIcon data-icon="inline-start" />
            ) : (
              <ClipboardIcon data-icon="inline-start" />
            )}
            Copy badge markdown
          </Button>
          <p className="text-xs text-muted-foreground" role="status">
            {status}
          </p>
        </div>
      </CardContent>
    </Card>
  )
}
