import { readsByPackage } from "../derive"
import type { PackageReads } from "../derive"
import { plural } from "../format"
import type { Report, Trace } from "../report"
import { FindingsList } from "./findings-list"
import { Badge, EmptyState, SectionHeading } from "./ui"

function readerSummary(reader: PackageReads) {
  const reads = plural(reader.reads, "read")
  return `${reads}, ${plural(reader.variables.length, "variable")}`
}

export function TraceSection({
  report,
  trace,
}: {
  report: Report
  trace: Trace
}) {
  const readers = readsByPackage(report)
  const unexpected = report.findings.filter(
    (finding) => finding.kind === "trace-unexpected-read"
  )

  return (
    <div className="esr-stack">
      <section className="esr-card">
        <SectionHeading
          title="Loads"
          description="Env files the app actually loaded at runtime, in order."
        />
        {trace.loads.length > 0 ? (
          <div className="esr-table-wrap">
            <table className="esr-table">
              <thead>
                <tr>
                  <th scope="col">File</th>
                  <th scope="col">Loader</th>
                  <th scope="col">Variables</th>
                  <th scope="col">Overrides</th>
                </tr>
              </thead>
              <tbody>
                {trace.loads.map((load, index) => (
                  <tr key={`${load.file}-${load.loader}-${index}`}>
                    <th scope="row">
                      <code>{load.file}</code>
                    </th>
                    <td>{load.loader}</td>
                    <td className="esr-num">{load.variables}</td>
                    <td>
                      {load.overrides.length > 0 ? (
                        <span className="esr-files">
                          {load.overrides.map((name) => (
                            <code key={name}>{name}</code>
                          ))}
                        </span>
                      ) : (
                        <span className="esr-muted">none</span>
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : (
          <EmptyState>No env file loads were recorded.</EmptyState>
        )}
      </section>

      <section className="esr-card">
        <SectionHeading
          title="Reads by package"
          description="Who read which variables while the command ran."
        />
        {readers.length > 0 ? (
          <ul className="esr-readers">
            {readers.map((reader) => (
              <li key={reader.by}>
                <div className="esr-reader-head">
                  <code>{reader.by}</code>
                  <span className="esr-muted">{readerSummary(reader)}</span>
                  {reader.by !== "app" && reader.secrets.length > 0 ? (
                    <Badge tone="high">reads secrets</Badge>
                  ) : null}
                </div>
                <div className="esr-files">
                  {reader.variables.map((name) => (
                    <code
                      key={name}
                      data-secret={
                        reader.secrets.includes(name) ? "" : undefined
                      }
                    >
                      {name}
                    </code>
                  ))}
                </div>
              </li>
            ))}
          </ul>
        ) : (
          <EmptyState>No reads were recorded.</EmptyState>
        )}
      </section>

      <section className="esr-card">
        <SectionHeading
          title="Unexpected reads"
          description="Secrets read by code other than your app."
        />
        <FindingsList
          findings={unexpected}
          emptyMessage="No package read a secret it should not."
        />
      </section>
    </div>
  )
}
