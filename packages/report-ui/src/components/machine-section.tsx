import { leftOnPurpose, notChecked } from "../derive"
import { plural } from "../format"
import { SEVERITIES } from "../report"
import type { Machine, MachineFinding, Severity } from "../report"
import { Badge, EmptyState, SectionHeading, SeverityBadge } from "./ui"

export type MachineSecret = {
  fingerprint: string
  kind: string
  provider?: string
  severity: string
  locations: string[]
}

function rank(severity: string) {
  const index = SEVERITIES.indexOf(severity as Severity)
  return index === -1 ? SEVERITIES.length : index
}

/** Groups machine findings by fingerprint: one secret, many places. */
export function groupMachineFindings(
  findings: readonly MachineFinding[]
): MachineSecret[] {
  const groups = new Map<string, MachineSecret>()
  for (const finding of findings) {
    const group = groups.get(finding.fingerprint)
    if (group) {
      if (!group.locations.includes(finding.location)) {
        group.locations.push(finding.location)
      }
      if (rank(finding.severity) < rank(group.severity)) {
        group.severity = finding.severity
      }
      continue
    }
    const secret: MachineSecret = {
      fingerprint: finding.fingerprint,
      kind: finding.kind,
      severity: finding.severity,
      locations: [finding.location],
    }
    if (finding.provider) secret.provider = finding.provider
    groups.set(finding.fingerprint, secret)
  }
  return [...groups.values()].sort(
    (left, right) =>
      rank(left.severity) - rank(right.severity) ||
      right.locations.length - left.locations.length
  )
}

function isSeverity(value: string): value is Severity {
  return SEVERITIES.includes(value as Severity)
}

export function MachineSection({ machine }: { machine: Machine }) {
  const secrets = groupMachineFindings(machine.findings)
  const left = notChecked(machine)
  const ignored = leftOnPurpose(machine)
  return (
    <section className="esr-card">
      <SectionHeading
        title="Secrets on this machine"
        description="Found outside the project, for example in shell history or tool configs. Locations only, never values."
      />
      {secrets.length > 0 ? (
        <ul className="esr-machine">
          {secrets.map((secret) => (
            <li key={secret.fingerprint}>
              <div className="esr-reader-head">
                {isSeverity(secret.severity) ? (
                  <SeverityBadge severity={secret.severity} />
                ) : (
                  <Badge>{secret.severity}</Badge>
                )}
                <strong>{secret.provider ?? secret.kind}</strong>
                {secret.provider ? (
                  <span className="esr-muted">{secret.kind}</span>
                ) : null}
                <span className="esr-muted">
                  {plural(secret.locations.length, "place")}
                </span>
              </div>
              <ul className="esr-detail-list">
                {secret.locations.map((location) => (
                  <li key={location}>
                    <code>{location}</code>
                  </li>
                ))}
              </ul>
            </li>
          ))}
        </ul>
      ) : (
        <EmptyState>
          {left
            ? "No exposed secrets found in what could be read."
            : "No exposed secrets found on this machine."}
        </EmptyState>
      )}
      {left ? <p className="esr-muted">{left}</p> : null}
      {ignored ? <p className="esr-muted">{ignored}</p> : null}
    </section>
  )
}
