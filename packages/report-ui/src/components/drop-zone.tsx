import { useId, useState } from "react"
import type { ChangeEvent, DragEvent, ReactNode } from "react"

import { parseReportText } from "../parse"
import type { Report } from "../report"
import type { ReportTheme } from "./report-view"
import { ShieldIcon, UploadIcon } from "./icons"

export type ReportSource = "file" | "drop"

const MAX_REPORT_BYTES = 25 * 1024 * 1024

export async function readReportFile(file: File) {
  if (file.size > MAX_REPORT_BYTES) {
    return { ok: false as const, error: "This file is larger than 25 MB." }
  }
  return parseReportText(await file.text())
}

export function DropZone({
  onReport,
  onError,
  onLoadSample,
  theme,
  title = "Open an EnvSift report",
  children,
}: {
  onReport: (report: Report, source: ReportSource) => void
  onError?: (error: string) => void
  onLoadSample?: () => void
  theme?: ReportTheme
  title?: string
  children?: ReactNode
}) {
  const inputId = useId()
  const [dragging, setDragging] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  async function load(file: File | undefined, source: ReportSource) {
    if (!file) return
    setBusy(true)
    const result = await readReportFile(file)
    setBusy(false)
    if (result.ok) {
      setError(null)
      onReport(result.report, source)
    } else {
      setError(result.error)
      onError?.(result.error)
    }
  }

  function onDrop(event: DragEvent<HTMLDivElement>) {
    event.preventDefault()
    setDragging(false)
    void load(event.dataTransfer.files[0], "drop")
  }

  function onChange(event: ChangeEvent<HTMLInputElement>) {
    void load(event.target.files?.[0], "file")
    event.target.value = ""
  }

  return (
    <div className="esr esr-drop-root" data-theme={theme}>
      <div
        className="esr-drop"
        data-dragging={dragging ? "" : undefined}
        onDragOver={(event) => {
          event.preventDefault()
          setDragging(true)
        }}
        onDragLeave={() => setDragging(false)}
        onDrop={onDrop}
      >
        <UploadIcon className="esr-drop-icon" width="28" height="28" />
        <h2>{title}</h2>
        <p className="esr-muted">
          Drop a report JSON file here. It stays in this tab.
        </p>
        <div className="esr-actions">
          <label className="esr-button esr-button-primary" htmlFor={inputId}>
            {busy ? "Reading..." : "Choose report file"}
          </label>
          <input
            id={inputId}
            className="esr-sr-only"
            type="file"
            accept=".json,application/json"
            onChange={onChange}
          />
          {onLoadSample ? (
            <button
              type="button"
              className="esr-button"
              onClick={onLoadSample}
            >
              Try a sample report
            </button>
          ) : null}
        </div>
        {error ? (
          <p className="esr-error" role="alert">
            {error}
          </p>
        ) : null}
        <p className="esr-hint">
          <ShieldIcon />
          Create one with <code>envsift report --json-file report.json</code>
        </p>
        {children}
      </div>
    </div>
  )
}
