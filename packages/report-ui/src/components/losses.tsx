import { plural } from "../format"
import type { Loss } from "../report"
import { CommandBlock, EmptyState, RichText, SeverityBadge } from "./ui"

/** Every point the score lost, with the command or the findings that fix it. */
export function LossList({
  losses,
  onShowFindings,
}: {
  losses: readonly Loss[]
  onShowFindings: (ids: readonly string[]) => void
}) {
  if (losses.length === 0) return <EmptyState>No points lost.</EmptyState>
  return (
    <ol className="esr-top-actions">
      {losses.map((loss, index) => {
        const { findings = [] } = loss
        const action = loss.command ? "Show findings" : "See how to fix"
        return (
          <li key={index}>
            <div className="esr-finding-head">
              {loss.severity ? (
                <SeverityBadge severity={loss.severity} />
              ) : null}
              <h3>
                <RichText text={loss.title} />
              </h3>
              <span className="esr-points">
                {plural(loss.points, "point")}
              </span>
            </div>
            {loss.command ? <CommandBlock command={loss.command} /> : null}
            {findings.length > 0 ? (
              <button
                type="button"
                className="esr-link esr-more esr-no-print"
                aria-label={`${action}: ${loss.title}`}
                onClick={() => onShowFindings(findings)}
              >
                {action}
              </button>
            ) : null}
          </li>
        )
      })}
    </ol>
  )
}
