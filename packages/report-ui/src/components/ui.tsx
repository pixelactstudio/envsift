import { useEffect, useId, useRef, useState } from "react"
import type { ReactNode } from "react"

import { copyText } from "../clipboard"
import { canCopy } from "../command"
import { appName } from "../format"
import { SEVERITY_LABELS } from "../markdown"
import type { App, Severity } from "../report"
import { CheckIcon, CopyIcon } from "./icons"

export type Tone =
  | "neutral"
  | "accent"
  | "critical"
  | "high"
  | "medium"
  | "low"
  | "info"

export function Badge({
  tone = "neutral",
  title,
  children,
}: {
  tone?: Tone
  title?: string
  children: ReactNode
}) {
  return (
    <span className="esr-badge" data-tone={tone} title={title}>
      {children}
    </span>
  )
}

export function SeverityBadge({ severity }: { severity: Severity }) {
  return <Badge tone={severity}>{SEVERITY_LABELS[severity]}</Badge>
}

/** Renders the `backticked` parts of report text as code. */
export function RichText({ text }: { text: string }) {
  return (
    <>
      {text
        .split("`")
        .map((part, index) =>
          index % 2 === 1 ? <code key={index}>{part}</code> : part
        )}
    </>
  )
}

export function CommandBlock({ command }: { command: string }) {
  return (
    <div className="esr-command">
      <code>{command}</code>
      {canCopy(command) ? (
        <CopyButton text={command} label="Copy command" compact />
      ) : null}
    </div>
  )
}

export function CopyButton({
  text,
  label,
  onCopied,
  compact = false,
}: {
  text: string
  label: string
  onCopied?: () => void
  compact?: boolean
}) {
  const [state, setState] = useState<"idle" | "copied" | "failed">("idle")
  const timer = useRef<number | undefined>(undefined)

  useEffect(() => {
    const pending = timer
    return () => window.clearTimeout(pending.current)
  }, [])

  async function copy() {
    try {
      await copyText(text)
      setState("copied")
      onCopied?.()
    } catch {
      setState("failed")
    }
    window.clearTimeout(timer.current)
    timer.current = window.setTimeout(() => setState("idle"), 1800)
  }

  const status = { idle: label, copied: "Copied", failed: "Copy failed" }[state]

  return (
    <button
      type="button"
      className={compact ? "esr-icon-button" : "esr-button"}
      onClick={() => void copy()}
      aria-label={compact ? status : undefined}
      title={compact ? status : undefined}
    >
      {state === "copied" ? <CheckIcon /> : <CopyIcon />}
      {compact ? null : <span aria-live="polite">{status}</span>}
    </button>
  )
}

/** Narrows a list to one app of a repository with several. */
export function AppSelect({
  apps,
  value = "",
  onChange,
}: {
  apps: readonly App[]
  value?: string
  onChange: (app: string | undefined) => void
}) {
  const id = useId()
  return (
    <label className="esr-sort" htmlFor={id}>
      <span>App</span>
      <select
        id={id}
        value={value}
        onChange={(event) => onChange(event.target.value || undefined)}
      >
        <option value="">All apps</option>
        {apps.map(({ app }) => (
          <option key={app} value={app}>
            {appName(app)}
          </option>
        ))}
      </select>
    </label>
  )
}

export function EmptyState({ children }: { children: ReactNode }) {
  return <p className="esr-empty">{children}</p>
}

export function SectionHeading({
  title,
  description,
  actions,
}: {
  title: string
  description?: ReactNode
  actions?: ReactNode
}) {
  return (
    <div className="esr-section-heading">
      <div>
        <h2>{title}</h2>
        {description ? <p>{description}</p> : null}
      </div>
      {actions ? <div className="esr-actions">{actions}</div> : null}
    </div>
  )
}
