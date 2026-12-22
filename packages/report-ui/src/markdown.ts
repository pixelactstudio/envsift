import { canCopy } from "./command"
import {
  findingNames,
  groupBySeverity,
  leftOnPurpose,
  notChecked,
  reportStats,
  summarizeVariables,
} from "./derive"
import type { VariableSummary } from "./derive"
import { VARIABLE_FILTERS } from "./filters"
import { appName, location, plural, setupCommand } from "./format"
import { SEVERITIES } from "./report"
import type { Finding, Report, Severity } from "./report"

export const SEVERITY_LABELS: Record<Severity, string> = {
  critical: "Critical",
  high: "High",
  medium: "Medium",
  low: "Low",
  info: "Info",
}

function cell(text: string) {
  return text.replaceAll("|", "\\|").replaceAll(/\s+/g, " ").trim()
}

function code(text: string) {
  return `\`${text.replaceAll("`", "'")}\``
}

/** Only a command that may be copied is offered to run; others are text. */
function commandLine(command: string) {
  if (canCopy(command)) return `  - Run: ${code(command)}`
  const text = command.replaceAll(/[\\`*_~$[\]<>|#]/g, "\\$&")
  return `  - Command, check it before you run it: ${text}`
}

function findingLines(finding: Finding) {
  const context = [
    ...findingNames(finding).map(code),
    finding.file ? code(location(finding.file, finding.line) ?? "") : undefined,
  ].filter(Boolean)
  const lines = [
    `- **${finding.title}**${context.length ? ` (${context.join(", ")})` : ""}: ${finding.detail}`,
  ]
  if (finding.fix) lines.push(`  - Fix: ${finding.fix}`)
  if (finding.command) lines.push(commandLine(finding.command))
  return lines
}

function flagLabels(summary: VariableSummary) {
  const active = VARIABLE_FILTERS.filter((filter) => summary.flags[filter.id])
  return active.map((filter) => filter.label.toLowerCase())
}

/** What version 2 reports add above the findings. */
function overviewLines(report: Report) {
  const lines: string[] = []
  if (report.setup === "not-set-up") {
    lines.push(
      "",
      `Not set up: no env file with values exists. Run ${code(setupCommand())}.`
    )
  }
  const apps = report.apps ?? []
  if (apps.length > 1) {
    lines.push(
      "",
      "## Apps",
      "",
      "| App | Score | Variables | Without a value |",
      "| --- | --- | --- | --- |"
    )
    for (const app of apps) {
      const score = app.score
        ? `${Math.round(app.score.value)} (${app.score.grade})`
        : "?"
      lines.push(
        `| ${cell(code(appName(app.app)))} | ${score} | ${app.variables ?? "?"} | ${app.withoutValue ?? "?"} |`
      )
    }
  }
  const losses = report.score.losses ?? []
  if (losses.length > 0) {
    lines.push("", "## Where the points went", "")
    for (const loss of losses) {
      lines.push(`- ${plural(loss.points, "point")}: ${loss.title}`)
      if (loss.command) lines.push(commandLine(loss.command))
    }
  }
  if (report.unreadable?.length) {
    lines.push("", "## Files that could not be read", "")
    for (const { file, reason } of report.unreadable) {
      lines.push(`- ${code(file)}${reason ? `: ${reason}` : ""}`)
    }
  }
  return lines
}

/** A short GitHub-flavored markdown summary. Names only, never values. */
export function reportToMarkdown(report: Report): string {
  const summaries = summarizeVariables(report)
  const stats = reportStats(report, summaries)
  const findingCounts: string[] = []
  for (const severity of SEVERITIES) {
    const total = stats.findings[severity]
    if (total > 0) findingCounts.push(`${total} ${severity}`)
  }
  const lines = [
    `# EnvSift report: ${report.project.name}`,
    "",
    `Score **${Math.round(report.score.value)}/100 (${report.score.grade})**, generated ${report.generatedAt} by envsift ${report.tool.version}.`,
    "",
    `- Frameworks: ${report.project.frameworks.join(", ") || "none detected"}`,
    `- Env files: ${report.envFiles.map((file) => code(file.path)).join(", ") || "none"}`,
    `- Variables: ${stats.variables} (${stats.secrets} secret-like, ${stats.publicVariables} public, ${stats.missing} missing, ${stats.unused} unused)`,
    `- Code references: ${plural(stats.usages, "read")} in ${plural(stats.usageFiles, "file")}`,
    `- Findings: ${findingCounts.join(", ") || "none"}`,
  ]
  lines.push(...overviewLines(report))

  const groups = groupBySeverity(report.findings)
  if (groups.length > 0) {
    lines.push("", "## Findings")
    for (const group of groups) {
      lines.push(
        "",
        `### ${SEVERITY_LABELS[group.severity]} (${group.findings.length})`,
        ""
      )
      for (const finding of group.findings) lines.push(...findingLines(finding))
    }
  }

  const attention = summaries.filter(
    (summary) =>
      summary.flags.missing || summary.flags.unused || summary.flags.exposed
  )
  if (attention.length > 0) {
    lines.push(
      "",
      "## Variables to review",
      "",
      "| Variable | Flags | Defined in | Read in |",
      "| --- | --- | --- | --- |"
    )
    for (const summary of attention) {
      const reads = summary.variable.usages
        .slice(0, 3)
        .map((usage) => code(`${usage.file}:${usage.line}`))
      const more = summary.variable.usages.length - reads.length
      if (more > 0) reads.push(`+${more} more`)
      lines.push(
        `| ${cell(code(summary.variable.name))} | ${cell(flagLabels(summary).join(", "))} | ${cell(summary.definedIn.map(code).join(", ") || "none")} | ${cell(reads.join(", ") || "none")} |`
      )
    }
  }

  const left = report.machine && notChecked(report.machine)
  if (left) lines.push("", `This machine was not searched completely. ${left}`)
  const ignored = report.machine && leftOnPurpose(report.machine)
  if (ignored) lines.push("", ignored)
  if (report.machine && report.machine.findings.length > 0) {
    lines.push(
      "",
      "## This machine",
      "",
      `${plural(report.machine.findings.length, "exposed secret")} found outside the project. Locations only:`,
      ""
    )
    for (const finding of report.machine.findings) {
      const provider = finding.provider ? ` (${finding.provider})` : ""
      lines.push(`- ${code(finding.location)}: ${finding.kind}${provider}`)
    }
  }

  lines.push("", "_Generated by EnvSift. This summary contains no values._")
  // Text from a report must not add lines of its own, such as a "Run:".
  const safe = lines.map((line) =>
    line.replaceAll(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]+/gu, " ")
  )
  return `${safe.join("\n")}\n`
}
