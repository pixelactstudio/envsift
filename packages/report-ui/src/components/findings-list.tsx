import { useId, useState } from "react"
import type { RefObject } from "react"

import {
  countBySeverity,
  findingNames,
  groupFindings,
  KIND_LABELS,
} from "../derive"
import type { FindingGroup } from "../derive"
import { DEFAULT_FINDING_QUERY, filterFindings } from "../filters"
import type { FindingQuery } from "../filters"
import { location, plural } from "../format"
import { SEVERITY_LABELS } from "../markdown"
import { SEVERITIES } from "../report"
import type { App, Finding, Severity } from "../report"
import { SearchIcon } from "./icons"
import {
  AppSelect,
  CommandBlock,
  CopyButton,
  EmptyState,
  RichText,
  SeverityBadge,
} from "./ui"

/** Items a group shows before "Show all". */
const PREVIEW = 5

function VariableRef({
  name,
  onSelect,
}: {
  name: string
  onSelect?: (name: string) => void
}) {
  if (!onSelect) return <code>{name}</code>
  return (
    <button type="button" className="esr-link" onClick={() => onSelect(name)}>
      <code>{name}</code>
    </button>
  )
}

function FindingItem({
  finding,
  single,
  showDetail,
  onSelectVariable,
}: {
  finding: Finding
  /** The only finding of its group, whose title is the group heading. */
  single: boolean
  showDetail: boolean
  onSelectVariable?: (name: string) => void
}) {
  const where = location(finding.file, finding.line)
  const names = findingNames(finding)
  if (single && names.length === 0 && !where) return null
  return (
    <li>
      <p className="esr-finding-where">
        {names.length > 0 ? (
          names.map((name) => (
            <VariableRef key={name} name={name} onSelect={onSelectVariable} />
          ))
        ) : single ? null : (
          <span>{finding.title}</span>
        )}
        {where ? <code>{where}</code> : null}
      </p>
      {showDetail ? (
        <p className="esr-muted">
          <RichText text={finding.detail} />
        </p>
      ) : null}
    </li>
  )
}

function GroupCard({
  group,
  expanded,
  onSelectVariable,
}: {
  group: FindingGroup
  expanded?: boolean
  onSelectVariable?: (name: string) => void
}) {
  const [open, setOpen] = useState(false)
  const { findings, severity, kind } = group
  const single = findings.length === 1
  const detail = findings[0]!.detail
  const sharedDetail = findings.every((finding) => finding.detail === detail)
  const shown = expanded || open ? findings : findings.slice(0, PREVIEW)

  return (
    <li className="esr-finding" data-tone={severity}>
      <div className="esr-finding-head">
        <SeverityBadge severity={severity} />
        <h3>{single ? findings[0]!.title : KIND_LABELS[kind]}</h3>
        {single ? null : <span className="esr-count">{findings.length}</span>}
      </div>
      {sharedDetail ? (
        <p>
          <RichText text={detail} />
        </p>
      ) : null}
      <p>
        <strong>Fix:</strong> <RichText text={group.action} />
      </p>
      {group.commands.map((command) => (
        <CommandBlock key={command} command={command} />
      ))}
      {group.lines ? (
        <div>
          <CopyButton
            text={group.lines}
            label={`Copy ${plural(group.lines.split("\n").length, "line")} for the example file`}
          />
        </div>
      ) : null}
      <ul className="esr-finding-items">
        {shown.map((finding) => (
          <FindingItem
            key={finding.id}
            finding={finding}
            single={single}
            showDetail={!sharedDetail}
            onSelectVariable={onSelectVariable}
          />
        ))}
      </ul>
      {findings.length > PREVIEW && !expanded ? (
        <button
          type="button"
          className="esr-link esr-more"
          aria-expanded={open}
          onClick={() => setOpen(!open)}
        >
          {open ? "Show fewer" : `Show all ${findings.length}`}
        </button>
      ) : null}
    </li>
  )
}

/** Findings grouped by severity and kind, one action per group. */
export function FindingsList({
  findings,
  onSelectVariable,
  expanded,
  emptyMessage = "No findings. This project looks clean.",
}: {
  findings: readonly Finding[]
  onSelectVariable?: (name: string) => void
  /** Show every item, e.g. when printing. */
  expanded?: boolean
  emptyMessage?: string
}) {
  const groups = groupFindings(findings)
  if (groups.length === 0) return <EmptyState>{emptyMessage}</EmptyState>
  return (
    <ul className="esr-findings">
      {groups.map((group) => (
        <GroupCard
          key={group.id}
          group={group}
          expanded={expanded}
          onSelectVariable={onSelectVariable}
        />
      ))}
    </ul>
  )
}

/** The findings tab: search and severity filters over the grouped list. */
export function FindingsPanel({
  findings,
  apps,
  query,
  onQueryChange,
  searchRef,
  expanded,
  onSelectVariable,
}: {
  findings: readonly Finding[]
  /** Given when there are several, to narrow the list to one. */
  apps?: readonly App[]
  query: FindingQuery
  onQueryChange: (query: FindingQuery) => void
  searchRef?: RefObject<HTMLInputElement | null>
  expanded?: boolean
  onSelectVariable?: (name: string) => void
}) {
  const searchId = useId()
  const counts = countBySeverity(
    filterFindings(findings, { ...DEFAULT_FINDING_QUERY, app: query.app })
  )
  const shown = filterFindings(findings, query)
  const filtering =
    query.search !== "" ||
    query.severities.length > 0 ||
    query.app !== undefined ||
    query.ids !== undefined

  function toggle(severity: Severity) {
    const severities = query.severities.includes(severity)
      ? query.severities.filter((active) => active !== severity)
      : [...query.severities, severity]
    onQueryChange({ ...query, severities })
  }

  return (
    <div className="esr-stack">
      <h2 className="esr-sr-only">Findings</h2>
      {findings.length > 0 ? (
        <>
          <div className="esr-toolbar esr-no-print">
            <label className="esr-search" htmlFor={searchId}>
              <SearchIcon />
              <span className="esr-sr-only">Search findings</span>
              <input
                ref={searchRef}
                id={searchId}
                type="search"
                placeholder="Search names, files, problems"
                value={query.search}
                onChange={(event) =>
                  onQueryChange({ ...query, search: event.target.value })
                }
                autoComplete="off"
                spellCheck={false}
              />
              <kbd aria-hidden="true">/</kbd>
            </label>
            <div className="esr-chips" role="group" aria-label="Severity">
              {SEVERITIES.filter((severity) => counts[severity] > 0).map(
                (severity) => (
                  <button
                    key={severity}
                    type="button"
                    className="esr-chip"
                    aria-pressed={query.severities.includes(severity)}
                    onClick={() => toggle(severity)}
                  >
                    <span className="esr-dot" data-tone={severity} />
                    {SEVERITY_LABELS[severity]}
                    <span className="esr-chip-count">{counts[severity]}</span>
                  </button>
                )
              )}
            </div>
            {apps ? (
              <AppSelect
                apps={apps}
                value={query.app}
                onChange={(app) => onQueryChange({ ...query, app })}
              />
            ) : null}
          </div>
          <p className="esr-muted esr-result-count" aria-live="polite">
            Showing {shown.length} of {plural(findings.length, "finding")}
            {filtering ? (
              <button
                type="button"
                className="esr-link esr-no-print"
                onClick={() => onQueryChange(DEFAULT_FINDING_QUERY)}
              >
                Clear filters
              </button>
            ) : null}
          </p>
        </>
      ) : null}
      <FindingsList
        findings={shown}
        expanded={expanded}
        onSelectVariable={onSelectVariable}
        emptyMessage={
          filtering ? "No findings match these filters." : undefined
        }
      />
    </div>
  )
}
