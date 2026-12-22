import { useEffect, useId, useMemo, useRef, useState } from "react"
import type { KeyboardEvent as ReactKeyboardEvent } from "react"

import { reportStats, summarizeVariables } from "../derive"
import { DEFAULT_FINDING_QUERY, DEFAULT_QUERY } from "../filters"
import type { FindingQuery, VariableFilter, VariableQuery } from "../filters"
import { formatDate, plural } from "../format"
import { reportToMarkdown } from "../markdown"
import type { Report, Severity } from "../report"
import { AppsSection } from "./apps-section"
import { FileMatrix } from "./file-matrix"
import { FindingsPanel } from "./findings-list"
import { KeyboardIcon, MoonIcon, PrintIcon, ShieldIcon, SunIcon } from "./icons"
import { MachineSection } from "./machine-section"
import { Overview } from "./overview"
import { TraceSection } from "./trace-section"
import { CopyButton } from "./ui"
import { VariablesTable } from "./variables-table"

export type ReportTab =
  | "overview"
  | "apps"
  | "variables"
  | "findings"
  | "matrix"
  | "trace"
  | "machine"

export type ReportTheme = "light" | "dark"

export type ReportViewProps = {
  report: Report
  /** Controlled theme. Leave unset to let the viewer manage it. */
  theme?: ReportTheme
  onThemeChange?: (theme: ReportTheme) => void
  /** Called after the markdown summary was copied. */
  onMarkdownCopied?: () => void
  /** Shows a button that unloads the report, e.g. to load another one. */
  onClose?: () => void
  closeLabel?: string
  initialTab?: ReportTab
}

export const TAB_LABELS: Record<ReportTab, string> = {
  overview: "Overview",
  apps: "Apps",
  variables: "Variables",
  findings: "Findings",
  matrix: "Files",
  trace: "Trace",
  machine: "Machine",
}

/** Sections with a search field, which "/" focuses. */
const SEARCHABLE: readonly ReportTab[] = ["variables", "findings", "matrix"]

const SHORTCUTS = [
  ["/", "Search"],
  ["Up, Down", "Move between variables"],
  ["Enter", "Expand a variable"],
  ["t", "Toggle theme"],
  ["?", "Show or hide shortcuts"],
] as const

export function preferredTheme(): ReportTheme {
  if (typeof window === "undefined") return "light"
  if (typeof window.matchMedia !== "function") return "light"
  return window.matchMedia("(prefers-color-scheme: dark)").matches
    ? "dark"
    : "light"
}

function isTyping(target: EventTarget | null) {
  if (!(target instanceof HTMLElement)) return false
  return (
    target.isContentEditable ||
    target instanceof HTMLInputElement ||
    target instanceof HTMLTextAreaElement ||
    target instanceof HTMLSelectElement
  )
}

export function availableTabs(report: Report): ReportTab[] {
  const tabs: ReportTab[] = ["overview", "variables", "findings", "matrix"]
  if ((report.apps?.length ?? 0) > 1) tabs.splice(1, 0, "apps")
  if (report.trace) tabs.push("trace")
  if (report.machine) tabs.push("machine")
  return tabs
}

export function ReportView({
  report,
  theme: controlledTheme,
  onThemeChange,
  onMarkdownCopied,
  onClose,
  closeLabel = "Load another report",
  initialTab = "overview",
}: ReportViewProps) {
  const tabs = useMemo(() => availableTabs(report), [report])
  const [tab, setTab] = useState<ReportTab>(initialTab)
  const [localTheme, setLocalTheme] = useState<ReportTheme>(preferredTheme)
  const [query, setQuery] = useState<VariableQuery>(DEFAULT_QUERY)
  const [findingQuery, setFindingQuery] = useState<FindingQuery>(
    DEFAULT_FINDING_QUERY
  )
  const [showHelp, setShowHelp] = useState(false)
  const [printing, setPrinting] = useState(false)
  const [focusSearch, setFocusSearch] = useState(false)
  const searchRef = useRef<HTMLInputElement | null>(null)
  const baseId = useId()

  const theme = controlledTheme ?? localTheme
  const summaries = useMemo(() => summarizeVariables(report), [report])
  const stats = useMemo(
    () => reportStats(report, summaries),
    [report, summaries]
  )
  const markdown = useMemo(() => reportToMarkdown(report), [report])
  const activeTab = tabs.includes(tab) ? tab : "overview"
  // With one app there is nothing to tell apart.
  const apps = tabs.includes("apps") ? report.apps : undefined
  const summary = [
    `Generated ${formatDate(report.generatedAt)} by envsift ${report.tool.version}.`,
    `${plural(stats.variables, "variable")}, ${plural(report.findings.length, "finding")}.`,
  ].join(" ")

  function toggleTheme() {
    const next = theme === "dark" ? "light" : "dark"
    if (controlledTheme === undefined) setLocalTheme(next)
    onThemeChange?.(next)
  }

  const toggleThemeRef = useRef(toggleTheme)
  useEffect(() => {
    toggleThemeRef.current = toggleTheme
  })

  // Jumping from a control that disappears keeps keyboard focus on the tabs.
  function openTab(next: ReportTab) {
    setTab(next)
    document.getElementById(`${baseId}-tab-${next}`)?.focus()
  }

  function openVariable(name: string) {
    setQuery({ ...DEFAULT_QUERY, search: name })
    openTab("variables")
  }

  function openVariables(filter?: VariableFilter, app?: string) {
    setQuery({ ...DEFAULT_QUERY, filters: filter ? [filter] : [], app })
    openTab("variables")
  }

  function openFindings(severity?: Severity, app?: string) {
    const severities = severity ? [severity] : []
    setFindingQuery({ search: "", severities, app })
    openTab("findings")
  }

  function showFindings(ids: readonly string[]) {
    setFindingQuery({ ...DEFAULT_FINDING_QUERY, ids })
    openTab("findings")
  }

  useEffect(() => {
    if (!focusSearch || !SEARCHABLE.includes(activeTab)) return
    searchRef.current?.focus()
    searchRef.current?.select()
    setFocusSearch(false)
  }, [focusSearch, activeTab])

  useEffect(() => {
    const before = () => setPrinting(true)
    const after = () => setPrinting(false)
    window.addEventListener("beforeprint", before)
    window.addEventListener("afterprint", after)
    return () => {
      window.removeEventListener("beforeprint", before)
      window.removeEventListener("afterprint", after)
    }
  }, [])

  useEffect(() => {
    function onKeyDown(event: KeyboardEvent) {
      if (event.defaultPrevented || event.metaKey || event.ctrlKey) return
      if (event.altKey || isTyping(event.target)) return
      if (event.key === "/") {
        event.preventDefault()
        setTab((current) =>
          SEARCHABLE.includes(current) ? current : "variables"
        )
        setFocusSearch(true)
      } else if (event.key === "?") {
        setShowHelp((open) => !open)
      } else if (event.key === "Escape") {
        setShowHelp(false)
      } else if (event.key === "t") {
        toggleThemeRef.current()
      } else if (/^[1-9]$/.test(event.key)) {
        const next = tabs[Number(event.key) - 1]
        if (next) setTab(next)
      }
    }
    window.addEventListener("keydown", onKeyDown)
    return () => window.removeEventListener("keydown", onKeyDown)
  }, [tabs])

  function onTabKeyDown(event: ReactKeyboardEvent<HTMLButtonElement>) {
    const index = tabs.indexOf(activeTab)
    const last = tabs.length - 1
    const targets: Partial<Record<string, number>> = {
      ArrowRight: index === last ? 0 : index + 1,
      ArrowLeft: index === 0 ? last : index - 1,
      Home: 0,
      End: last,
    }
    const target = targets[event.key]
    const next = target === undefined ? undefined : tabs[target]
    if (!next) return
    event.preventDefault()
    setTab(next)
    document.getElementById(`${baseId}-tab-${next}`)?.focus()
  }

  function panel(id: ReportTab) {
    switch (id) {
      case "overview":
        return (
          <Overview
            report={report}
            stats={stats}
            onOpenFindings={openFindings}
            onOpenVariables={openVariables}
            onOpenFiles={() => openTab("matrix")}
            onOpenApps={() => openTab("apps")}
            onShowFindings={showFindings}
          />
        )
      case "apps":
        return apps ? (
          <AppsSection
            apps={apps}
            onOpenVariables={(app) => openVariables(undefined, app)}
            onOpenFindings={(app) => openFindings(undefined, app)}
            onShowFindings={showFindings}
          />
        ) : null
      case "variables":
        return (
          <VariablesTable
            summaries={summaries}
            envFiles={report.envFiles}
            apps={apps}
            query={query}
            onQueryChange={setQuery}
            searchRef={searchRef}
          />
        )
      case "findings":
        return (
          <FindingsPanel
            findings={report.findings}
            apps={apps}
            query={findingQuery}
            onQueryChange={setFindingQuery}
            searchRef={searchRef}
            expanded={printing}
            onSelectVariable={openVariable}
          />
        )
      case "matrix":
        return (
          <FileMatrix
            summaries={summaries}
            envFiles={report.envFiles}
            searchRef={searchRef}
          />
        )
      case "trace":
        return report.trace ? (
          <TraceSection report={report} trace={report.trace} />
        ) : null
      case "machine":
        return report.machine ? (
          <MachineSection machine={report.machine} />
        ) : null
    }
  }

  const visibleTabs = printing ? tabs : [activeTab]
  const nextTheme = theme === "dark" ? "light" : "dark"

  return (
    <div className="esr" data-theme={theme}>
      <header className="esr-header">
        <div className="esr-title">
          <p className="esr-eyebrow">EnvSift report</p>
          <h1>{report.project.name}</h1>
          <p className="esr-muted">{summary}</p>
        </div>
        <div className="esr-actions esr-no-print">
          <CopyButton
            text={markdown}
            label="Copy as markdown"
            onCopied={onMarkdownCopied}
          />
          <button
            type="button"
            className="esr-icon-button"
            onClick={() => window.print()}
            aria-label="Print report"
            title="Print report"
          >
            <PrintIcon />
          </button>
          <button
            type="button"
            className="esr-icon-button esr-shortcuts-button"
            onClick={() => setShowHelp((open) => !open)}
            aria-label="Keyboard shortcuts"
            aria-expanded={showHelp}
            title="Keyboard shortcuts (?)"
          >
            <KeyboardIcon />
          </button>
          {controlledTheme === undefined || onThemeChange ? (
            <button
              type="button"
              className="esr-icon-button"
              onClick={toggleTheme}
              aria-label={`Switch to ${nextTheme} theme`}
              title="Toggle theme (t)"
            >
              {theme === "dark" ? <SunIcon /> : <MoonIcon />}
            </button>
          ) : null}
          {onClose ? (
            <button type="button" className="esr-button" onClick={onClose}>
              {closeLabel}
            </button>
          ) : null}
        </div>
      </header>

      {showHelp ? (
        <div className="esr-help esr-no-print" role="note">
          <h2>Keyboard shortcuts</h2>
          <dl>
            {[[`1 to ${tabs.length}`, "Switch section"], ...SHORTCUTS].map(
              ([keys, action]) => (
                <div key={keys}>
                  <dt>
                    <kbd>{keys}</kbd>
                  </dt>
                  <dd>{action}</dd>
                </div>
              )
            )}
          </dl>
        </div>
      ) : null}

      <nav
        className="esr-tabs esr-no-print"
        role="tablist"
        aria-label="Report sections"
      >
        {tabs.map((id, index) => (
          <button
            key={id}
            id={`${baseId}-tab-${id}`}
            type="button"
            role="tab"
            aria-selected={id === activeTab}
            aria-controls={`${baseId}-panel-${id}`}
            tabIndex={id === activeTab ? 0 : -1}
            onClick={() => setTab(id)}
            onKeyDown={onTabKeyDown}
          >
            {TAB_LABELS[id]}
            {id === "findings" && report.findings.length > 0 ? (
              <span className="esr-count">{report.findings.length}</span>
            ) : null}
            <kbd aria-hidden="true">{index + 1}</kbd>
          </button>
        ))}
      </nav>

      {visibleTabs.map((id) => (
        <section
          key={id}
          id={`${baseId}-panel-${id}`}
          className="esr-panel"
          role="tabpanel"
          aria-labelledby={`${baseId}-tab-${id}`}
        >
          {printing ? (
            <h2 className="esr-print-title">{TAB_LABELS[id]}</h2>
          ) : null}
          {panel(id)}
        </section>
      ))}

      <footer className="esr-footer">
        <ShieldIcon />
        <span>Names, shapes and salted fingerprints only. Never values.</span>
      </footer>
    </div>
  )
}
