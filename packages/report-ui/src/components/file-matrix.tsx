import { useDeferredValue, useId, useState } from "react"
import type { RefObject } from "react"

import type { VariableSummary } from "../derive"
import { plural } from "../format"
import type { EnvFile, Variable } from "../report"
import { SearchIcon } from "./icons"
import { EmptyState } from "./ui"

const GROUP_LETTERS = "ABCDEFGH"

export type MatrixCell =
  | { state: "absent" }
  | { state: "present"; group?: number; line?: number }

/** One cell per env file. Equal fingerprints share a group (A, B, ...). */
export function matrixRow(
  variable: Variable,
  envFiles: readonly EnvFile[]
): MatrixCell[] {
  const groups = new Map<string, number>()
  return envFiles.map((file): MatrixCell => {
    const entry = variable.perFile[file.path]
    if (!entry?.present) return { state: "absent" }
    const cell: MatrixCell = { state: "present" }
    if (entry.line) cell.line = entry.line
    if (entry.fingerprint) {
      let group = groups.get(entry.fingerprint)
      if (group === undefined) {
        group = groups.size
        groups.set(entry.fingerprint, group)
      }
      cell.group = group
    }
    return cell
  })
}

function groupLetter(group: number) {
  return GROUP_LETTERS[group % GROUP_LETTERS.length] ?? "?"
}

function cellLabel(cell: MatrixCell, file: EnvFile) {
  if (cell.state === "absent") return `Not in ${file.path}`
  const where = cell.line ? `${file.path}:${cell.line}` : file.path
  if (cell.group === undefined) return `Defined in ${where}`
  return `Defined in ${where}, value ${groupLetter(cell.group)}`
}

function MatrixCellView({ cell, file }: { cell: MatrixCell; file: EnvFile }) {
  const label = cellLabel(cell, file)
  if (cell.state === "absent") {
    return (
      <span
        className="esr-cell-swatch"
        data-absent=""
        role="img"
        aria-label={label}
        title={label}
      />
    )
  }
  const group = cell.group === undefined ? undefined : cell.group % 8
  return (
    <span
      className="esr-cell-swatch"
      data-group={group ?? "x"}
      role="img"
      aria-label={label}
      title={label}
    >
      {group === undefined ? "" : groupLetter(group)}
    </span>
  )
}

/** Folder and file name on two lines, so long paths keep their name. */
function FilePath({ path }: { path: string }) {
  const slash = path.lastIndexOf("/")
  return (
    <>
      {slash >= 0 ? (
        <span className="esr-dir">{path.slice(0, slash + 1)}</span>
      ) : null}
      <code>{path.slice(slash + 1)}</code>
    </>
  )
}

export function FileMatrix({
  summaries,
  envFiles,
  searchRef,
}: {
  summaries: readonly VariableSummary[]
  envFiles: readonly EnvFile[]
  searchRef?: RefObject<HTMLInputElement | null>
}) {
  const [search, setSearch] = useState("")
  const [differing, setDiffering] = useState(false)
  const needle = useDeferredValue(search).trim().toLowerCase()
  const searchId = useId()

  if (envFiles.length === 0 || summaries.length === 0) {
    return <EmptyState>No env files to compare.</EmptyState>
  }
  const rows = summaries
    .filter(
      (summary) =>
        summary.variable.name.toLowerCase().includes(needle) &&
        (!differing || summary.distinctValues > 1)
    )
    .sort((left, right) =>
      left.variable.name.localeCompare(right.variable.name)
    )

  return (
    <div className="esr-variables">
      <h2 className="esr-sr-only">Files</h2>
      <div className="esr-toolbar esr-no-print">
        <label className="esr-search" htmlFor={searchId}>
          <SearchIcon />
          <span className="esr-sr-only">Search variables</span>
          <input
            ref={searchRef}
            id={searchId}
            type="search"
            placeholder="Search names"
            value={search}
            onChange={(event) => setSearch(event.target.value)}
            autoComplete="off"
            spellCheck={false}
          />
          <kbd aria-hidden="true">/</kbd>
        </label>
        <label className="esr-check">
          <input
            type="checkbox"
            checked={differing}
            onChange={(event) => setDiffering(event.target.checked)}
          />
          Only different values
        </label>
      </div>
      <ul className="esr-legend">
        <li>
          <span className="esr-cell-swatch" data-group="0" />
          <span>Defined. Same letter, same value.</span>
        </li>
        <li>
          <span className="esr-cell-swatch" data-group="1" />
          <span>Defined with a different value</span>
        </li>
        <li>
          <span className="esr-cell-swatch" data-group="x" />
          <span>Defined, nothing to compare</span>
        </li>
        <li>
          <span className="esr-cell-swatch" data-absent="" />
          <span>Not defined</span>
        </li>
      </ul>
      <p className="esr-muted esr-result-count" aria-live="polite">
        Showing {rows.length} of {plural(summaries.length, "variable")}
      </p>
      <div
        className="esr-table-wrap"
        role="region"
        aria-label="Variables by env file"
        tabIndex={0}
      >
        <table className="esr-table esr-matrix">
          <thead>
            <tr>
              <th scope="col">Variable</th>
              {envFiles.map((file) => (
                <th key={file.path} scope="col" title={file.path}>
                  <FilePath path={file.path} />
                </th>
              ))}
              <th scope="col">Reads</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((summary) => {
              const cells = matrixRow(summary.variable, envFiles)
              return (
                <tr key={summary.variable.name}>
                  <th scope="row">
                    <code>{summary.variable.name}</code>
                  </th>
                  {envFiles.map((file, index) => (
                    <td key={file.path}>
                      <MatrixCellView
                        cell={cells[index] ?? { state: "absent" }}
                        file={file}
                      />
                    </td>
                  ))}
                  <td className="esr-num">{summary.variable.usages.length}</td>
                </tr>
              )
            })}
          </tbody>
        </table>
      </div>
    </div>
  )
}
