import { Fragment, useDeferredValue, useId, useMemo, useState } from "react"
import type { KeyboardEvent, RefObject } from "react"

import type { VariableSummary } from "../derive"
import {
  countByFilter,
  DEFAULT_QUERY,
  filterVariables,
  VARIABLE_FILTERS,
} from "../filters"
import type { VariableFilter, VariableQuery, VariableSort } from "../filters"
import { appName, location, plural } from "../format"
import type { App, EnvFile, PerFileEntry } from "../report"
import { ChevronIcon, SearchIcon } from "./icons"
import { AppSelect, Badge, EmptyState, SeverityBadge } from "./ui"

const SORT_LABELS: Record<VariableSort, string> = {
  severity: "Severity",
  name: "Name",
  usages: "Most read",
  files: "Most files",
}

const FLAG_TONES: Record<VariableFilter, "critical" | "high" | "medium"> = {
  exposed: "critical",
  missing: "high",
  unused: "medium",
  secret: "medium",
  client: "medium",
}

function VariableBadges({ summary }: { summary: VariableSummary }) {
  const { flags, variable } = summary
  return (
    <span className="esr-badges">
      {flags.exposed ? <Badge tone="critical">exposed</Badge> : null}
      {flags.missing ? <Badge tone="high">missing</Badge> : null}
      {flags.unused ? <Badge tone="medium">unused</Badge> : null}
      {variable.secretLike ? <Badge tone="info">secret</Badge> : null}
      {variable.public ? <Badge tone="low">public</Badge> : null}
      {variable.optional && variable.status === "missing" ? (
        <Badge title="The code can do without it">not set, optional</Badge>
      ) : null}
      {variable.status === "automatic" ? (
        <Badge title="The system, a platform or a tool sets it">
          automatic
        </Badge>
      ) : null}
      {summary.providers.map((provider) => (
        <Badge key={provider} tone="accent">
          {provider}
        </Badge>
      ))}
      {summary.mode ? (
        <Badge tone={summary.mode === "live" ? "high" : "neutral"}>
          {summary.mode}
        </Badge>
      ) : null}
    </span>
  )
}

function describeEntry(entry: PerFileEntry | undefined) {
  if (!entry?.present) return "not defined"
  const shape = entry.shape
  if (!shape) return "defined"
  const parts = [shape.kind, `${shape.length} chars`]
  if (shape.mode) parts.push(shape.mode)
  if (shape.host) parts.push(shape.host)
  if (shape.expiresAt) parts.push(`expires ${shape.expiresAt.slice(0, 10)}`)
  return parts.join(", ")
}

function VariableDetail({
  summary,
  envFiles,
  showApps,
}: {
  summary: VariableSummary
  envFiles: readonly EnvFile[]
  /** Whether to name the app of each reader. */
  showApps: boolean
}) {
  const { variable } = summary
  return (
    <div className="esr-detail">
      <div>
        <h4>Env files</h4>
        <ul className="esr-detail-list">
          {envFiles.map((file) => {
            const entry = variable.perFile[file.path]
            return (
              <li
                key={file.path}
                data-present={entry?.present ? "" : undefined}
              >
                <code>{location(file.path, entry?.line)}</code>
                <span className="esr-muted">{describeEntry(entry)}</span>
                {entry?.fingerprint ? (
                  <code className="esr-fingerprint" title="Salted fingerprint">
                    {entry.fingerprint.slice(0, 8)}
                  </code>
                ) : null}
              </li>
            )
          })}
        </ul>
        {summary.distinctValues > 1 ? (
          <p className="esr-muted">
            {summary.distinctValues} different values across env files.
          </p>
        ) : null}
      </div>
      {variable.apps?.length ? (
        <div>
          <h4>{showApps ? "Apps that read it" : "Value comes from"}</h4>
          <ul className="esr-detail-list">
            {variable.apps.map((reader) => (
              <li
                key={reader.app}
                data-present={reader.source ? "" : undefined}
              >
                {showApps ? <code>{appName(reader.app)}</code> : null}
                {reader.source ? (
                  <code>
                    {location(reader.source.file, reader.source.line)}
                  </code>
                ) : reader.source === null ? (
                  <span className="esr-muted">
                    {variable.status === "automatic"
                      ? "set for you"
                      : "no value"}
                  </span>
                ) : null}
                {reader.direct === false ? (
                  <Badge>through a package</Badge>
                ) : null}
              </li>
            ))}
          </ul>
        </div>
      ) : null}
      <div>
        <h4>Read in</h4>
        {variable.usages.length > 0 ? (
          <ul className="esr-detail-list">
            {variable.usages.map((usage) => (
              <li key={`${usage.file}:${usage.line}`}>
                <code>{location(usage.file, usage.line)}</code>
                <Badge tone={usage.context === "client" ? "high" : "neutral"}>
                  {usage.context}
                </Badge>
                <span className="esr-muted">{usage.language}</span>
              </li>
            ))}
          </ul>
        ) : (
          <p className="esr-muted">Not read anywhere in the scanned code.</p>
        )}
      </div>
      {summary.findings.length > 0 ? (
        <div className="esr-span">
          <h4>Findings</h4>
          <ul className="esr-detail-list">
            {summary.findings.map((finding) => (
              <li key={finding.id}>
                <SeverityBadge severity={finding.severity} />
                <span>{finding.title}</span>
                {finding.fix ? (
                  <span className="esr-muted">{finding.fix}</span>
                ) : null}
              </li>
            ))}
          </ul>
        </div>
      ) : null}
    </div>
  )
}

function moveRowFocus(event: KeyboardEvent<HTMLButtonElement>) {
  if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return
  const table = event.currentTarget.closest("table")
  if (!table) return
  const buttons = [
    ...table.querySelectorAll<HTMLButtonElement>("button[data-row]"),
  ]
  const index = buttons.indexOf(event.currentTarget)
  const next = buttons[index + (event.key === "ArrowDown" ? 1 : -1)]
  if (next) {
    event.preventDefault()
    next.focus()
  }
}

export function VariablesTable({
  summaries,
  envFiles,
  apps,
  query,
  onQueryChange,
  searchRef,
}: {
  summaries: readonly VariableSummary[]
  envFiles: readonly EnvFile[]
  /** Given when there are several, to narrow the list to one. */
  apps?: readonly App[]
  query: VariableQuery
  onQueryChange: (query: VariableQuery) => void
  searchRef?: RefObject<HTMLInputElement | null>
}) {
  const [expanded, setExpanded] = useState<string | null>(null)
  const searchId = useId()
  const sortId = useId()
  const counts = useMemo(
    () =>
      countByFilter(
        filterVariables(summaries, { ...DEFAULT_QUERY, app: query.app })
      ),
    [summaries, query.app]
  )
  // Keeps typing responsive with hundreds of rows.
  const deferredQuery = useDeferredValue(query)
  const rows = useMemo(
    () => filterVariables(summaries, deferredQuery),
    [summaries, deferredQuery]
  )
  const filtering =
    query.search !== "" || query.filters.length > 0 || query.app !== undefined

  function toggleFilter(filter: VariableFilter) {
    const filters = query.filters.includes(filter)
      ? query.filters.filter((active) => active !== filter)
      : [...query.filters, filter]
    onQueryChange({ ...query, filters })
  }

  return (
    <div className="esr-variables">
      <h2 className="esr-sr-only">Variables</h2>
      <div className="esr-toolbar esr-no-print">
        <label className="esr-search" htmlFor={searchId}>
          <SearchIcon />
          <span className="esr-sr-only">Search variables</span>
          <input
            ref={searchRef}
            id={searchId}
            type="search"
            placeholder="Search names, files, providers"
            value={query.search}
            onChange={(event) =>
              onQueryChange({ ...query, search: event.target.value })
            }
            autoComplete="off"
            spellCheck={false}
          />
          <kbd aria-hidden="true">/</kbd>
        </label>
        <div className="esr-chips" role="group" aria-label="Filters">
          {VARIABLE_FILTERS.map((filter) => (
            <button
              key={filter.id}
              type="button"
              className="esr-chip"
              data-tone={FLAG_TONES[filter.id]}
              aria-pressed={query.filters.includes(filter.id)}
              onClick={() => toggleFilter(filter.id)}
            >
              {filter.label}
              <span className="esr-chip-count">{counts[filter.id]}</span>
            </button>
          ))}
        </div>
        {apps ? (
          <AppSelect
            apps={apps}
            value={query.app}
            onChange={(app) => onQueryChange({ ...query, app })}
          />
        ) : null}
        <label className="esr-sort" htmlFor={sortId}>
          <span>Sort</span>
          <select
            id={sortId}
            value={query.sort}
            onChange={(event) =>
              onQueryChange({
                ...query,
                sort: event.target.value as VariableSort,
              })
            }
          >
            {Object.entries(SORT_LABELS).map(([value, label]) => (
              <option key={value} value={value}>
                {label}
              </option>
            ))}
          </select>
        </label>
      </div>

      <p className="esr-muted esr-result-count" aria-live="polite">
        Showing {rows.length} of {plural(summaries.length, "variable")}
        {filtering ? (
          <button
            type="button"
            className="esr-link esr-no-print"
            onClick={() =>
              onQueryChange({ ...DEFAULT_QUERY, sort: query.sort })
            }
          >
            Clear filters
          </button>
        ) : null}
      </p>

      {rows.length === 0 ? (
        <EmptyState>
          {filtering
            ? "No variables match these filters."
            : "This report has no variables."}
        </EmptyState>
      ) : (
        <div
          className="esr-table-wrap"
          role="region"
          aria-label="Variable list"
          tabIndex={0}
        >
          <table className="esr-table esr-variables-table">
            <thead>
              <tr>
                <th scope="col">Variable</th>
                <th scope="col">Shape</th>
                <th scope="col">Defined in</th>
                <th scope="col">Read in</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((summary) => {
                const { variable } = summary
                const open = expanded === variable.name
                const detailId = `esr-detail-${variable.name}`
                const firstUsage = variable.usages[0]
                return (
                  <Fragment key={variable.name}>
                    <tr
                      className="esr-row"
                      data-open={open ? "" : undefined}
                      data-severity={summary.worstSeverity}
                    >
                      <th scope="row">
                        <button
                          type="button"
                          data-row=""
                          className="esr-row-button"
                          aria-expanded={open}
                          aria-controls={detailId}
                          onClick={() =>
                            setExpanded(open ? null : variable.name)
                          }
                          onKeyDown={moveRowFocus}
                        >
                          <ChevronIcon className="esr-chevron" />
                          <code>{variable.name}</code>
                        </button>
                        <VariableBadges summary={summary} />
                      </th>
                      <td data-label="Shape">
                        {summary.shape ? (
                          <code className="esr-shape">{summary.shape}</code>
                        ) : (
                          <span className="esr-muted">unknown</span>
                        )}
                      </td>
                      <td data-label="Defined in">
                        {summary.definedIn.length > 0 ? (
                          <span className="esr-files">
                            {summary.definedIn.map((path) => (
                              <code key={path}>{path}</code>
                            ))}
                          </span>
                        ) : (
                          <span className="esr-muted">
                            {variable.status === "automatic"
                              ? "set for you"
                              : "nowhere"}
                          </span>
                        )}
                      </td>
                      <td data-label="Read in">
                        {firstUsage ? (
                          <span className="esr-files">
                            <code>
                              {location(firstUsage.file, firstUsage.line)}
                            </code>
                            {variable.usages.length > 1 ? (
                              <span className="esr-muted">
                                +{variable.usages.length - 1} more
                              </span>
                            ) : null}
                          </span>
                        ) : (
                          <span className="esr-muted">never</span>
                        )}
                      </td>
                    </tr>
                    {open ? (
                      <tr className="esr-detail-row" id={detailId}>
                        <td colSpan={4}>
                          <VariableDetail
                            summary={summary}
                            envFiles={envFiles}
                            showApps={apps !== undefined}
                          />
                        </td>
                      </tr>
                    ) : null}
                  </Fragment>
                )
              })}
            </tbody>
          </table>
        </div>
      )}
    </div>
  )
}
