import { isExampleFile, sortFindings } from "../derive"
import type { ReportStats } from "../derive"
import { plural } from "../format"
import { SEVERITIES } from "../report"
import type { EnvFile, Report } from "../report"
import { ScoreGauge } from "./score-gauge"
import { Badge, EmptyState, SectionHeading, SeverityBadge } from "./ui"

function Stat({
  label,
  value,
  hint,
  tone,
}: {
  label: string
  value: number
  hint?: string
  tone?: "warn" | "danger"
}) {
  return (
    <div className="esr-stat" data-tone={tone}>
      <span className="esr-stat-label">{label}</span>
      <strong className="esr-stat-value">{value}</strong>
      {hint ? <span className="esr-stat-hint">{hint}</span> : null}
    </div>
  )
}

function SeverityBar({ stats }: { stats: ReportStats }) {
  const present = SEVERITIES.filter((severity) => stats.findings[severity] > 0)
  if (present.length === 0) {
    return <p className="esr-muted">No findings. Nice work.</p>
  }
  return (
    <div>
      <div
        className="esr-severity-bar"
        role="img"
        aria-label="Findings by severity"
      >
        {present.map((severity) => (
          <span
            key={severity}
            data-tone={severity}
            style={{ flexGrow: stats.findings[severity] }}
            title={`${stats.findings[severity]} ${severity}`}
          />
        ))}
      </div>
      <ul className="esr-legend">
        {SEVERITIES.map((severity) => (
          <li key={severity}>
            <span className="esr-dot" data-tone={severity} />
            {stats.findings[severity]} {severity}
          </li>
        ))}
      </ul>
    </div>
  )
}

function GitStatus({ file }: { file: EnvFile }) {
  if (isExampleFile(file)) return null
  if (file.tracked) {
    return (
      <Badge tone="critical" title="Committed to git">
        tracked
      </Badge>
    )
  }
  if (file.gitignored) {
    return (
      <Badge tone="low" title="Ignored by git">
        gitignored
      </Badge>
    )
  }
  return (
    <Badge tone="medium" title="Not covered by .gitignore">
      not ignored
    </Badge>
  )
}

function BadgeList({ items, tone }: { items: string[]; tone?: "accent" }) {
  if (items.length === 0) {
    return <span className="esr-muted">None detected</span>
  }
  return (
    <>
      {items.map((item) => (
        <Badge key={item} tone={tone}>
          {item}
        </Badge>
      ))}
    </>
  )
}

export function Overview({
  report,
  stats,
  onOpenFindings,
}: {
  report: Report
  stats: ReportStats
  onOpenFindings: () => void
}) {
  const topFindings = sortFindings(report.findings).slice(0, 5)

  return (
    <div className="esr-overview">
      <section className="esr-card esr-score-card">
        <ScoreGauge score={report.score} />
        <div className="esr-score-meta">
          <h2>Health score</h2>
          <SeverityBar stats={stats} />
        </div>
      </section>

      <section className="esr-stats" aria-label="Counts">
        <Stat
          label="Variables"
          value={stats.variables}
          hint={plural(stats.usages, "code read")}
        />
        <Stat
          label="Env files"
          value={stats.envFiles}
          hint={plural(stats.usageFiles, "source file")}
        />
        <Stat
          label="Secret-like"
          value={stats.secrets}
          hint={`${stats.publicVariables} public`}
        />
        <Stat
          label="Missing"
          value={stats.missing}
          tone={stats.missing > 0 ? "warn" : undefined}
          hint="read but not defined"
        />
        <Stat
          label="Unused"
          value={stats.unused}
          hint="defined but never read"
        />
        <Stat
          label="Exposed"
          value={stats.exposed}
          tone={stats.exposed > 0 ? "danger" : undefined}
          hint="secrets reaching clients"
        />
      </section>

      <section className="esr-card">
        <SectionHeading title="Project" />
        <dl className="esr-facts">
          <dt>Frameworks</dt>
          <dd>
            <BadgeList items={report.project.frameworks} tone="accent" />
          </dd>
          <dt>Package managers</dt>
          <dd>
            <BadgeList items={report.project.packageManagers} />
          </dd>
          <dt>Providers</dt>
          <dd>
            <BadgeList items={stats.providers} />
          </dd>
        </dl>
      </section>

      <section className="esr-card">
        <SectionHeading
          title="Env files"
          description="In load order. Earlier files win unless the shell sets the variable."
        />
        {report.envFiles.length > 0 ? (
          <ol className="esr-file-list">
            {report.envFiles.map((file, index) => (
              <li key={file.path}>
                <span className="esr-order">{index + 1}</span>
                <code>{file.path}</code>
                <Badge>{file.environment}</Badge>
                <span className="esr-muted">
                  {plural(file.variables, "variable")}
                </span>
                <GitStatus file={file} />
              </li>
            ))}
          </ol>
        ) : (
          <EmptyState>No env files found.</EmptyState>
        )}
      </section>

      {report.team ? (
        <section className="esr-card">
          <SectionHeading title="Team environments" />
          <ul className="esr-file-list">
            {report.team.environments.map((environment) => (
              <li key={environment.name}>
                <code>{environment.name}</code>
                <span className="esr-muted">
                  {plural(environment.variables, "variable")}
                </span>
                <span className="esr-muted">
                  {environment.members.join(", ")}
                </span>
              </li>
            ))}
          </ul>
        </section>
      ) : null}

      <section className="esr-card esr-span">
        <SectionHeading
          title="Top findings"
          actions={
            report.findings.length > 0 ? (
              <button
                type="button"
                className="esr-button"
                onClick={onOpenFindings}
              >
                View all {report.findings.length}
              </button>
            ) : null
          }
        />
        {topFindings.length > 0 ? (
          <ul className="esr-top-findings">
            {topFindings.map((finding) => (
              <li key={finding.id}>
                <SeverityBadge severity={finding.severity} />
                <span>{finding.title}</span>
                {finding.variable ? <code>{finding.variable}</code> : null}
              </li>
            ))}
          </ul>
        ) : (
          <EmptyState>Nothing to fix right now.</EmptyState>
        )}
      </section>
    </div>
  )
}
