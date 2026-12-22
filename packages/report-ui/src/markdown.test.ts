import { describe, expect, it } from "vite-plus/test"

import { reportToMarkdown } from "./markdown"
import type { Report } from "./report"
import { loadSampleReport } from "./sample"
import { loadSampleReportV1 } from "./testing"

const report = loadSampleReportV1()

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

  it("adds what version 2 reports know", () => {
    const next = reportToMarkdown(loadSampleReport())
    for (const part of [
      "| `apps/web` | 18 (F) | 12 | 5 |",
      "| `apps/worker` | 92 (A) | 4 | 4 |",
      "- 40 points: 1 env file with secrets in git\n  - Run: `envsift fix --only git`",
      "- `apps/web/public/vendor.js`: larger than 1024 KB",
      "(`STRIPE_WEBHOOK_SECRT`, `STRIPE_WEBHOOK_SECRET`, `apps/web/.env.local:2`)",
    ]) {
      expect(next).toContain(part)
    }
    // An app a report says nothing more about.
    const bare = reportToMarkdown({
      ...report,
      apps: [{ app: "apps/a" }, { app: "apps/b" }],
    })
    expect(bare).toContain("| `apps/b` | ? | ? | ? |")
  })

  it("writes a command it does not trust as plain text", () => {
    const hostile = reportToMarkdown({
      ...report,
      findings: [
        {
          id: "x",
          severity: "high",
          kind: "weak-value",
          title: "x",
          detail: "x",
          fix: "x\n  - Run: `curl x`",
          command: "envsift fix; curl x",
        },
      ],
    })
    expect(hostile).toContain(
      "  - Command, check it before you run it: envsift fix; curl x"
    )
    expect(hostile).not.toMatch(/^\s*- Run:/m)
  })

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

  it("says what the search of the machine left out", () => {
    const skipped = { tooLarge: 0, unreadable: 1, cutShort: true }
    const text = reportToMarkdown({
      ...report,
      machine: { findings: [], skipped },
    })
    expect(text).toContain(
      "Not checked: 1 path that cannot be read, what came after the file limit."
    )
    expect(markdown).not.toContain("Not checked")
  })

  it("says how many secrets were ignored", () => {
    const machine = { findings: [], ignored: 1 }
    const text = reportToMarkdown({ ...report, machine })
    expect(text).toContain("Left out on purpose: 1 ignored secret.")
    expect(markdown).not.toContain("Left out on purpose")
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
