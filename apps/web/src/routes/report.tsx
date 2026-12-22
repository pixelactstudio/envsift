import { useEffect, useState } from "react"
import type { CSSProperties } from "react"
import { createFileRoute } from "@tanstack/react-router"
import { useTheme } from "next-themes"
import {
  decodeReportData,
  DropZone,
  ReportView,
  reportDataFromHash,
} from "@envsift/report-ui"
import type { Report, ReportSource, ReportTheme } from "@envsift/report-ui"
import reportCss from "@envsift/report-ui/styles.css?url"

import { useAnalytics, variableCountBucket } from "@/lib/analytics"
import { seoHead } from "@/lib/seo"

export const Route = createFileRoute("/report")({
  head: () => {
    const head = seoHead(
      "EnvSift Report Viewer",
      "Open an envsift report in your browser: health score, variables, findings and env files. The report never leaves this tab.",
      "/report",
      { kind: "tool" }
    )
    return {
      ...head,
      links: [...head.links, { rel: "stylesheet", href: reportCss }],
    }
  },
  component: ReportPage,
})

function ReportPage() {
  const track = useAnalytics()
  const { resolvedTheme, setTheme } = useTheme()
  const [report, setReport] = useState<Report | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [loading, setLoading] = useState(false)
  const theme: ReportTheme = resolvedTheme === "light" ? "light" : "dark"

  useEffect(() => {
    const timeout = window.setTimeout(() =>
      track("tool opened", { tool: "report" })
    )
    return () => window.clearTimeout(timeout)
  }, [track])

  useEffect(() => {
    const data = reportDataFromHash(window.location.hash)
    if (!data) return
    let active = true
    setLoading(true)
    void decodeReportData(data).then((result) => {
      if (!active) return
      setLoading(false)
      if (result.ok) {
        setReport(result.report)
      } else {
        setError(result.error)
        track("tool error", { tool: "report", error_code: "invalid_input" })
      }
    })
    return () => {
      active = false
    }
  }, [track])

  useEffect(() => {
    if (!report) return
    track("tool completed", {
      tool: "report",
      variable_count: variableCountBucket(report.variables.length),
      result: "success",
    })
  }, [report, track])

  function openReport(next: Report, source: ReportSource) {
    setError(null)
    setReport(next)
    window.scrollTo(0, 0)
    track("input added", { tool: "report", source, file_count: "1" })
  }

  function onError() {
    track("tool error", { tool: "report", error_code: "invalid_input" })
  }

  async function loadSample() {
    const { loadSampleReport } = await import("@envsift/report-ui/sample")
    setError(null)
    setReport(loadSampleReport())
    window.scrollTo(0, 0)
  }

  function closeReport() {
    setReport(null)
    if (window.location.hash) {
      window.history.replaceState(null, "", window.location.pathname)
    }
  }

  if (report) {
    return (
      // The viewer pads itself, and its tabs stick below the site header.
      <main
        className="mx-auto w-full max-w-7xl py-4 sm:px-6 lg:px-8 lg:py-8"
        style={{ "--esr-sticky-top": "3.5rem" } as CSSProperties}
      >
        <ReportView
          report={report}
          theme={theme}
          onThemeChange={setTheme}
          onMarkdownCopied={() => track("output copied", { tool: "report" })}
          onClose={closeReport}
        />
      </main>
    )
  }

  return (
    <main className="mx-auto min-h-[calc(100svh-3.5rem)] w-full max-w-5xl px-4 py-10 sm:px-6 lg:px-8 lg:py-16">
      <p className="text-xs font-semibold tracking-[0.18em] text-primary uppercase">
        Local report viewer
      </p>
      <h1 className="mt-3 max-w-3xl text-3xl font-semibold tracking-tight sm:text-5xl">
        See your whole env setup at a glance
      </h1>
      <p className="mt-4 max-w-3xl text-base/relaxed text-muted-foreground">
        Open a report from{" "}
        <code className="whitespace-nowrap">
          envsift report --json-file
        </code>{" "}
        and see what to fix first, every variable, and the env files that set
        it. The file is read in this tab and never uploaded.
      </p>

      <div className="mt-10">
        <DropZone
          theme={theme}
          onReport={openReport}
          onError={onError}
          onLoadSample={() => void loadSample()}
        >
          {loading ? <p role="status">Opening the report…</p> : null}
          {error ? (
            <p className="esr-error" role="alert">
              {error}
            </p>
          ) : null}
        </DropZone>
      </div>

      <section className="mt-12 grid gap-6 sm:grid-cols-2">
        <div className="border bg-card p-5">
          <h2 className="font-semibold">Create a report</h2>
          <p className="mt-3 text-sm/relaxed text-muted-foreground">
            Run this in your project, then open the file above:
          </p>
          <pre className="mt-3 overflow-x-auto border bg-muted p-3 text-xs">
            <code>envsift report --json-file report.json</code>
          </pre>
          <p className="mt-3 text-sm/relaxed text-muted-foreground">
            Or run envsift report without flags to open the same viewer on
            127.0.0.1, served by the CLI.
          </p>
        </div>
        <div className="border bg-card p-5">
          <h2 className="font-semibold">What a report contains</h2>
          <p className="mt-3 text-sm/relaxed text-muted-foreground">
            Reports hold variable names, value shapes and salted fingerprints.
            They never contain values, so you can share one with a teammate.
          </p>
        </div>
      </section>
    </main>
  )
}
