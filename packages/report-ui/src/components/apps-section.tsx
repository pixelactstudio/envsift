import { appName, plural, setupCommand } from "../format"
import type { App, Score } from "../report"
import { LossList } from "./losses"
import { Badge, CommandBlock } from "./ui"

const GRADE_TONES = {
  A: "accent",
  B: "accent",
  C: "medium",
  D: "high",
  F: "critical",
} as const

export function GradeBadge({ score }: { score: Score }) {
  return (
    <Badge tone={GRADE_TONES[score.grade]}>
      {`${score.grade} · ${Math.round(score.value)}`}
    </Badge>
  )
}

export function appReads(app: App) {
  if (app.variables === undefined) return undefined
  const reads = plural(app.variables, "variable")
  return app.withoutValue
    ? `${reads}, ${app.withoutValue} without a value`
    : reads
}

function AppCard({
  app,
  onOpenVariables,
  onOpenFindings,
  onShowFindings,
}: {
  app: App
  onOpenVariables: (app: string) => void
  onOpenFindings: (app: string) => void
  onShowFindings: (ids: readonly string[]) => void
}) {
  const reads = appReads(app)
  return (
    <section className="esr-card esr-app" aria-label={appName(app.app)}>
      <div className="esr-finding-head">
        <h3>
          <code>{appName(app.app)}</code>
        </h3>
        {app.name ? <span className="esr-muted">{app.name}</span> : null}
        {app.framework ? <Badge tone="accent">{app.framework}</Badge> : null}
        {app.isApp === false ? (
          <Badge title="A package that no app uses">library</Badge>
        ) : null}
        {app.score ? <GradeBadge score={app.score} /> : null}
      </div>
      <dl className="esr-facts">
        {reads ? (
          <>
            <dt>Code reads</dt>
            <dd>{reads}</dd>
          </>
        ) : null}
        {app.envFiles ? (
          <>
            <dt>Loads, first wins</dt>
            <dd className="esr-files">
              {app.envFiles.length > 0 ? (
                app.envFiles.map((path) => <code key={path}>{path}</code>)
              ) : (
                <span className="esr-muted">no env file</span>
              )}
            </dd>
          </>
        ) : null}
        {app.example ? (
          <>
            <dt>Template</dt>
            <dd className="esr-files">
              <code>{app.example}</code>
            </dd>
          </>
        ) : null}
      </dl>
      {app.setup === "not-set-up" ? (
        <>
          <p>No env file with values yet. This command asks for each one:</p>
          <CommandBlock command={setupCommand(app.app)} />
        </>
      ) : app.score?.losses ? (
        <LossList losses={app.score.losses} onShowFindings={onShowFindings} />
      ) : null}
      <div className="esr-actions esr-no-print">
        <button
          type="button"
          className="esr-button"
          onClick={() => onOpenVariables(app.app)}
        >
          Variables
        </button>
        <button
          type="button"
          className="esr-button"
          onClick={() => onOpenFindings(app.app)}
        >
          Findings
        </button>
      </div>
    </section>
  )
}

/** One card per app of a repository with several. */
export function AppsSection({
  apps,
  ...actions
}: {
  apps: readonly App[]
  onOpenVariables: (app: string) => void
  onOpenFindings: (app: string) => void
  onShowFindings: (ids: readonly string[]) => void
}) {
  return (
    <div className="esr-stack">
      <h2 className="esr-sr-only">Apps</h2>
      {apps.map((app) => (
        <AppCard key={app.app} app={app} {...actions} />
      ))}
    </div>
  )
}
