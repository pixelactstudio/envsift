import { describe, expect, it } from "vite-plus/test"

import { reportToMarkdown } from "./markdown"
import type { Report } from "./report"
import { loadSampleReport } from "./sample"

const report = loadSampleReport()

function emptyReport(): Report {
  return {
    ...report,
    envFiles: [],
    variables: [],
    findings: [],
    score: { value: 100, grade: "A" },
  }
}

describe("reportToMarkdown", () => {
  const markdown = reportToMarkdown(report)

  it("starts with the project, score and counts", () => {
    expect(markdown.startsWith("# EnvSift report: acme-shop\n")).toBe(true)
    expect(markdown).toContain("Score **58/100 (D)**")
    expect(markdown).toContain(
      "- Findings: 2 critical, 3 high, 3 medium, 1 low, 1 info"
    )
    expect(markdown).toContain("- Frameworks: next, docker-compose")
  })

  it("groups findings by severity with fixes and commands", () => {
    const critical = markdown.indexOf("### Critical (2)")
    const info = markdown.indexOf("### Info (1)")
    expect(critical).toBeGreaterThan(0)
    expect(info).toBeGreaterThan(critical)
    expect(markdown).toContain("  - Run: `git rm --cached .env.production`")
    expect(markdown).toContain(
      "(`NEXT_PUBLIC_STRIPE_SECRET_KEY`, `src/components/checkout-button.tsx:5`)"
    )
  })

  it("lists variables to review in a table", () => {
    expect(markdown).toContain("| Variable | Flags | Defined in | Read in |")
    expect(markdown).toContain(
      "| `NEXT_PUBLIC_STRIPE_SECRET_KEY` | missing, secret, exposed, client-side |"
    )
    expect(markdown).toContain("| `LEGACY_MAILGUN_KEY` | unused, secret |")
  })

  it("lists machine locations without fingerprints", () => {
    expect(markdown).toContain("## This machine")
    expect(markdown).toContain(
      "- `~/.zsh_history:1043`: Stripe live secret key"
    )
  })

  it("never includes fingerprints", () => {
    for (const variable of report.variables) {
      for (const entry of Object.values(variable.perFile)) {
        if (entry.fingerprint) {
          expect(markdown).not.toContain(entry.fingerprint)
        }
      }
    }
    for (const finding of report.machine?.findings ?? []) {
      expect(markdown).not.toContain(finding.fingerprint)
    }
  })

  it("handles an empty report", () => {
    const empty = reportToMarkdown(emptyReport())
    expect(empty).toContain("- Findings: none")
    expect(empty).toContain("- Env files: none")
    expect(empty).not.toContain("## Findings")
    expect(empty).not.toContain("## Variables to review")
  })

  it("escapes table cells", () => {
    const tricky: Report = {
      ...emptyReport(),
      variables: [
        {
          name: "A|B",
          perFile: {},
          usages: [
            { file: "x|y.ts", line: 1, language: "ts", context: "server" },
          ],
          public: false,
          secretLike: false,
        },
      ],
    }
    expect(reportToMarkdown(tricky)).toContain("`x\\|y.ts:1`")
  })
})
