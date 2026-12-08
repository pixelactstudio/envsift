import { groupBySeverity } from "../derive"
import { location } from "../format"
import { SEVERITY_LABELS } from "../markdown"
import type { Finding } from "../report"
import { CopyButton, EmptyState, SeverityBadge } from "./ui"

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

function FindingCard({
  finding,
  onSelectVariable,
}: {
  finding: Finding
  onSelectVariable?: (name: string) => void
}) {
  const where = location(finding.file, finding.line)
  return (
    <li className="esr-finding" data-tone={finding.severity}>
      <div className="esr-finding-head">
        <SeverityBadge severity={finding.severity} />
        <h4>{finding.title}</h4>
        <span className="esr-finding-kind">{finding.kind}</span>
      </div>
      <p>{finding.detail}</p>
      {finding.variable || where ? (
        <p className="esr-finding-where">
          {finding.variable ? (
            <VariableRef name={finding.variable} onSelect={onSelectVariable} />
          ) : null}
          {where ? <code>{where}</code> : null}
        </p>
      ) : null}
      {finding.fix ? (
        <p className="esr-fix">
          <strong>Fix:</strong> {finding.fix}
        </p>
      ) : null}
      {finding.command ? (
        <div className="esr-command">
          <code>{finding.command}</code>
          <CopyButton text={finding.command} label="Copy command" compact />
        </div>
      ) : null}
    </li>
  )
}

export function FindingsList({
  findings,
  onSelectVariable,
  emptyMessage = "No findings. This project looks clean.",
}: {
  findings: readonly Finding[]
  onSelectVariable?: (name: string) => void
  emptyMessage?: string
}) {
  const groups = groupBySeverity(findings)
  if (groups.length === 0) return <EmptyState>{emptyMessage}</EmptyState>
  return (
    <div className="esr-findings">
      {groups.map((group) => (
        <section
          key={group.severity}
          className="esr-finding-group"
          aria-labelledby={`esr-severity-${group.severity}`}
        >
          <h3 id={`esr-severity-${group.severity}`} data-tone={group.severity}>
            {SEVERITY_LABELS[group.severity]}
            <span className="esr-count">{group.findings.length}</span>
          </h3>
          <ul>
            {group.findings.map((finding) => (
              <FindingCard
                key={finding.id}
                finding={finding}
                onSelectVariable={onSelectVariable}
              />
            ))}
          </ul>
        </section>
      ))}
    </div>
  )
}
