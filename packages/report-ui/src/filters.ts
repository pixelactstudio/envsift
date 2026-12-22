import { findingNames, KIND_LABELS, severityRank } from "./derive"
import type { VariableFlags, VariableSummary } from "./derive"
import type { Finding, Severity } from "./report"

export const VARIABLE_FILTERS = [
  { id: "missing", label: "Missing" },
  { id: "unused", label: "Unused" },
  { id: "secret", label: "Secret" },
  { id: "exposed", label: "Exposed" },
  { id: "client", label: "Client-side" },
] as const satisfies readonly { id: keyof VariableFlags; label: string }[]

export type VariableFilter = keyof VariableFlags

export type VariableSort = "name" | "severity" | "usages" | "files"

export type VariableQuery = {
  search: string
  /** All active filters must match. */
  filters: readonly VariableFilter[]
  sort: VariableSort
  /** Only what this app reads. */
  app?: string
}

export const DEFAULT_QUERY: VariableQuery = {
  search: "",
  filters: [],
  sort: "severity",
}

function matchesSearch(summary: VariableSummary, search: string) {
  const needle = search.trim().toLowerCase()
  if (!needle) return true
  const { variable } = summary
  if (variable.name.toLowerCase().includes(needle)) return true
  if (summary.providers.some((name) => name.toLowerCase().includes(needle))) {
    return true
  }
  if (summary.definedIn.some((path) => path.toLowerCase().includes(needle))) {
    return true
  }
  return variable.usages.some((usage) =>
    usage.file.toLowerCase().includes(needle)
  )
}

function compare(sort: VariableSort) {
  return (left: VariableSummary, right: VariableSummary) => {
    const byName = left.variable.name.localeCompare(right.variable.name)
    switch (sort) {
      case "name":
        return byName
      case "usages":
        return (
          right.variable.usages.length - left.variable.usages.length || byName
        )
      case "files":
        return right.definedIn.length - left.definedIn.length || byName
      case "severity": {
        const leftRank = left.worstSeverity
          ? severityRank(left.worstSeverity)
          : 99
        const rightRank = right.worstSeverity
          ? severityRank(right.worstSeverity)
          : 99
        return leftRank - rightRank || byName
      }
    }
  }
}

export function filterVariables(
  summaries: readonly VariableSummary[],
  query: VariableQuery
): VariableSummary[] {
  const { app } = query
  return summaries
    .filter(
      ({ variable }) =>
        app === undefined ||
        variable.apps?.some((reader) => reader.app === app)
    )
    .filter((summary) => matchesSearch(summary, query.search))
    .filter((summary) => query.filters.every((filter) => summary.flags[filter]))
    .sort(compare(query.sort))
}

export function countByFilter(summaries: readonly VariableSummary[]) {
  const counts: Record<VariableFilter, number> = {
    missing: 0,
    unused: 0,
    secret: 0,
    exposed: 0,
    client: 0,
  }
  for (const summary of summaries) {
    for (const filter of VARIABLE_FILTERS) {
      if (summary.flags[filter.id]) counts[filter.id] += 1
    }
  }
  return counts
}

export type FindingQuery = {
  search: string
  /** Any of these; empty shows every severity. */
  severities: readonly Severity[]
  /** Only what is about this app, or about all of them. */
  app?: string
  /** Only these, such as the findings behind lost points. */
  ids?: readonly string[]
}

export const DEFAULT_FINDING_QUERY: FindingQuery = {
  search: "",
  severities: [],
}

export function filterFindings(
  findings: readonly Finding[],
  { search, severities, app, ids }: FindingQuery
): Finding[] {
  const needle = search.trim().toLowerCase()
  return findings.filter((finding) => {
    if (severities.length > 0 && !severities.includes(finding.severity)) {
      return false
    }
    if (app !== undefined && finding.apps?.includes(app) === false) {
      return false
    }
    if (ids && !ids.includes(finding.id)) return false
    if (!needle) return true
    const { title, detail, file, kind } = finding
    const names = findingNames(finding)
    return [title, detail, file, KIND_LABELS[kind], ...names].some((text) =>
      text?.toLowerCase().includes(needle)
    )
  })
}
