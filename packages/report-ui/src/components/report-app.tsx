import { useEffect, useState } from "react"

import { decodeReportData, reportDataFromHash } from "../parse"
import type { ParseResult } from "../parse"
import type { Report } from "../report"
import { DropZone } from "./drop-zone"
import { preferredTheme, ReportView } from "./report-view"
import type { ReportTheme } from "./report-view"

const THEME_KEY = "envsift-report-theme"

function storedTheme(): ReportTheme {
  try {
    const value = window.localStorage.getItem(THEME_KEY)
    if (value === "light" || value === "dark") return value
  } catch {
    // Storage can be blocked, e.g. for file:// pages.
  }
  return preferredTheme()
}

function storeTheme(theme: ReportTheme) {
  try {
    window.localStorage.setItem(THEME_KEY, theme)
  } catch {
    // Ignore blocked storage.
  }
}

/**
 * The standalone viewer. Shows `initial` (the report the CLI embedded in the
 * page), then a `#data=` fragment, and otherwise a drop zone.
 */
export function ReportApp({ initial }: { initial?: ParseResult }) {
  const [report, setReport] = useState<Report | null>(
    initial?.ok ? initial.report : null
  )
  const [error, setError] = useState<string | null>(
    initial && !initial.ok ? initial.error : null
  )
  const [theme, setTheme] = useState<ReportTheme>(storedTheme)
  const [loading, setLoading] = useState(
    () => !initial && reportDataFromHash(window.location.hash) !== undefined
  )

  useEffect(() => {
    if (initial) return
    const data = reportDataFromHash(window.location.hash)
    if (!data) return
    let active = true
    void decodeReportData(data).then((result) => {
      if (!active) return
      if (result.ok) setReport(result.report)
      else setError(result.error)
      setLoading(false)
    })
    return () => {
      active = false
    }
  }, [initial])

  useEffect(() => {
    document.documentElement.dataset.theme = theme
    document.title = report
      ? `${report.project.name} - EnvSift report`
      : "EnvSift report"
  }, [theme, report])

  function changeTheme(next: ReportTheme) {
    setTheme(next)
    storeTheme(next)
  }

  if (report) {
    return (
      <ReportView
        report={report}
        theme={theme}
        onThemeChange={changeTheme}
        onClose={initial?.ok ? undefined : () => setReport(null)}
      />
    )
  }

  if (loading) {
    return (
      <main className="esr-app-empty">
        <p className="esr" data-theme={theme} role="status">
          Opening the report…
        </p>
      </main>
    )
  }

  return (
    <main className="esr-app-empty">
      <DropZone
        theme={theme}
        onReport={(next) => {
          setError(null)
          setReport(next)
        }}
      >
        {error ? (
          <p className="esr-error" role="alert">
            {error}
          </p>
        ) : null}
      </DropZone>
    </main>
  )
}
