import { groupFindings, isExampleFile, KIND_LABELS } from "../derive"
import type { ReportStats } from "../derive"
import type { VariableFilter } from "../filters"
import { appName, plural, setupCommand } from "../format"
import { SEVERITIES } from "../report"
import type { EnvFile, Report, Severity } from "../report"
import { appReads, GradeBadge } from "./apps-section"
import { LossList } from "./losses"
import { ScoreGauge } from "./score-gauge"
import {
  Badge,
  CommandBlock,
  EmptyState,
  RichText,
  SectionHeading,
  SeverityBadge,
} from "./ui"

/** Action groups shown under "Fix first". */
const TOP_GROUPS = 3

function Stat({
  label,
  value,
  hint,
  tone,
  onClick,
}: {
  label: string
  value: number
  hint?: string
  tone?: "warn" | "danger"
  onClick: () => void
}) {
  return (
    <button
      type="button"
      className="esr-stat"
      data-tone={tone}
      onClick={onClick}
    >
      <span className="esr-stat-label">{label}</span>
      <strong className="esr-stat-value">{value}</strong>
      {hint ? <span className="esr-stat-hint">{hint}</span> : null}
    </button>
  )
}

function SeverityChips({
  stats,
  onSelect,
}: {
  stats: ReportStats
  onSelect: (severity: Severity) => void
}) {
  const present = SEVERITIES.filter((severity) => stats.findings[severity] > 0)
  if (present.length === 0) {
    return <p className="esr-muted">No findings. Nice work.</p>
  }
  return (
    <div className="esr-chips" role="group" aria-label="Findings by severity">
      {present.map((severity) => (
        <button
          key={severity}
          type="button"
          className="esr-chip"
          onClick={() => onSelect(severity)}
        >
          <span className="esr-dot" data-tone={severity} />
          {stats.findings[severity]} {severity}
        </button>
      ))}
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
  onOpenVariables,
  onOpenFiles,
  onOpenApps,
  onShowFindings,
}: {
  report: Report
  stats: ReportStats
  onOpenFindings: (severity?: Severity) => void
  onOpenVariables: (filter?: VariableFilter) => void
  onOpenFiles: () => void
  onOpenApps: () => void
  onShowFindings: (ids: readonly string[]) => void
}) {
  const groups = groupFindings(report.findings)
  const notSetUp = report.setup === "not-set-up"
  const { losses } = report.score
  const apps = report.apps ?? []
  const loads = apps.length === 1 ? (apps[0]!.envFiles ?? []) : []
  const viewAll =
    report.findings.length > 0 ? (
      <button
        type="button"
        className="esr-button"
        onClick={() => onOpenFindings()}
      >
        View all {plural(report.findings.length, "finding")}
      </button>
    ) : null

  return (
    <div className="esr-overview">
      <section className="esr-card esr-score-card">
        <ScoreGauge score={report.score} />
        <div className="esr-score-meta">
          <h2>Health score</h2>
          <SeverityChips stats={stats} onSelect={onOpenFindings} />
        </div>
      </section>

      {notSetUp ? (
        <section className="esr-card esr-span">
          <SectionHeading
            title="Not set up yet"
            description="The code reads variables, but no env file with values exists. This command asks for each one:"
          />
          <CommandBlock command={setupCommand()} />
        </section>
      ) : losses ? (
        <section className="esr-card esr-span">
          <SectionHeading title="Where the points went" actions={viewAll} />
          <LossList losses={losses} onShowFindings={onShowFindings} />
        </section>
      ) : (
        <section className="esr-card esr-span">
          <SectionHeading title="Fix first" actions={viewAll} />
          {groups.length > 0 ? (
            <ol className="esr-top-actions">
              {groups.slice(0, TOP_GROUPS).map((group) => (
                <li key={group.id}>
                  <div className="esr-finding-head">
                    <SeverityBadge severity={group.severity} />
                    <h3>
                      {group.findings.length === 1
                        ? group.findings[0]!.title
                        : `${KIND_LABELS[group.kind]} (${group.findings.length})`}
                    </h3>
                  </div>
                  <p>
                    <RichText text={group.action} />
                  </p>
                  {group.commands.map((command) => (
                    <CommandBlock key={command} command={command} />
                  ))}
                </li>
              ))}
            </ol>
          ) : (
            <EmptyState>Nothing to fix right now.</EmptyState>
          )}
        </section>
      )}

      {report.unreadable?.length ? (
        <section className="esr-card esr-span">
          <SectionHeading
            title="Files that could not be read"
            description="Variables that only these files read are missing from this report."
          />
          <ul className="esr-file-list">
            {report.unreadable.map(({ file, reason }) => (
              <li key={file}>
                <code>{file}</code>
                {reason ? <span className="esr-muted">{reason}</span> : null}
              </li>
            ))}
          </ul>
        </section>
      ) : null}

      {apps.length > 1 ? (
        <section className="esr-card esr-span">
          <SectionHeading
            title="Apps"
            actions={
              <button type="button" className="esr-button" onClick={onOpenApps}>
                Open apps
              </button>
            }
          />
          <ul className="esr-file-list">
            {apps.map((app) => (
              <li key={app.app}>
                <code>{appName(app.app)}</code>
                {app.score ? <GradeBadge score={app.score} /> : null}
                {app.setup === "not-set-up" ? (
                  <Badge tone="medium">not set up</Badge>
                ) : null}
                <span className="esr-muted">{appReads(app)}</span>
              </li>
            ))}
          </ul>
        </section>
      ) : null}

      <section className="esr-stats" aria-label="Counts">
        <Stat
          label="Variables"
          value={stats.variables}
          hint={plural(stats.usages, "code read")}
          onClick={() => onOpenVariables()}
        />
        <Stat
          label="Env files"
          value={stats.envFiles}
          hint={plural(stats.usageFiles, "source file")}
          onClick={onOpenFiles}
        />
        <Stat
          label="Secret-like"
          value={stats.secrets}
          hint={`${stats.publicVariables} public`}
          onClick={() => onOpenVariables("secret")}
        />
        {notSetUp ? null : (
          <Stat
            label="Missing"
            value={stats.missing}
            tone={stats.missing > 0 ? "warn" : undefined}
            hint="not defined or not in the example"
            onClick={() => onOpenVariables("missing")}
          />
        )}
        <Stat
          label="Unused"
          value={stats.unused}
          hint="defined but never read"
          onClick={() => onOpenVariables("unused")}
        />
        <Stat
          label="Exposed"
          value={stats.exposed}
          tone={stats.exposed > 0 ? "danger" : undefined}
          hint="secrets reaching clients"
          onClick={() => onOpenVariables("exposed")}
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
          description={
            loads.length > 0
              ? `Loaded in development, the first one wins: ${loads.join(", ")}`
              : "Every env file the report found."
          }
        />
        {report.envFiles.length > 0 ? (
          <ul className="esr-file-list">
            {report.envFiles.map((file) => (
              <li key={file.path}>
                <code>{file.path}</code>
                <Badge>{file.environment}</Badge>
                <span className="esr-muted">
                  {plural(file.variables, "variable")}
                </span>
                <GitStatus file={file} />
              </li>
            ))}
          </ul>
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
    </div>
  )
}
