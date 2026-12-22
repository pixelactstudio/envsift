// @vitest-environment jsdom

import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import { afterEach, describe, expect, it, vi } from "vite-plus/test"

import { loadSampleReport } from "../sample"
import { loadSampleReportV1 } from "../testing"
import { DropZone } from "./drop-zone"
import { groupMachineFindings } from "./machine-section"
import { ReportView } from "./report-view"

const report = loadSampleReportV1()

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

function openTab(name: RegExp) {
  fireEvent.click(screen.getByRole("tab", { name }))
}

function selectedTab() {
  return screen.getByRole("tab", { selected: true }).textContent
}

describe("ReportView", () => {
  it("shows the overview with score, counts and env files", () => {
    render(<ReportView report={report} theme="dark" />)

    expect(
      screen.getByRole("heading", { level: 1, name: "acme-shop" })
    ).toBeTruthy()
    expect(screen.getByLabelText("Score 58 out of 100, grade D")).toBeTruthy()
    expect(screen.getByText("Risky")).toBeTruthy()
    expect(screen.getByText(".env.production")).toBeTruthy()
    expect(screen.getByText("tracked")).toBeTruthy()
    const root = document.querySelector(".esr")
    expect(root?.getAttribute("data-theme")).toBe("dark")
  })

  it("only shows trace and machine tabs when the report has them", () => {
    const { rerender } = render(<ReportView report={report} />)
    expect(screen.getByRole("tab", { name: /Trace/ })).toBeTruthy()
    expect(screen.getByRole("tab", { name: /Machine/ })).toBeTruthy()

    const bare = { ...report, trace: undefined, machine: undefined }
    rerender(<ReportView report={bare} />)
    expect(screen.queryByRole("tab", { name: /Trace/ })).toBeNull()
    expect(screen.queryByRole("tab", { name: /Machine/ })).toBeNull()
  })

  it("filters and searches variables", () => {
    render(<ReportView report={report} />)
    openTab(/Variables/)

    const table = screen.getByRole("table")
    expect(within(table).getAllByRole("row")).toHaveLength(13)

    fireEvent.click(screen.getByRole("button", { name: /Missing/ }))
    expect(screen.getByText("Showing 3 of 12 variables")).toBeTruthy()

    fireEvent.click(screen.getByRole("button", { name: /Exposed/ }))
    expect(screen.getByText("Showing 1 of 12 variables")).toBeTruthy()
    expect(screen.getByText("NEXT_PUBLIC_STRIPE_SECRET_KEY")).toBeTruthy()

    fireEvent.click(screen.getByRole("button", { name: /Missing/ }))
    fireEvent.click(screen.getByRole("button", { name: /Exposed/ }))
    fireEvent.change(screen.getByRole("searchbox"), {
      target: { value: "redis" },
    })
    expect(screen.getByText("Showing 1 of 12 variables")).toBeTruthy()
  })

  it("expands a variable to show where it is defined and read", () => {
    render(<ReportView report={report} initialTab="variables" />)

    const toggle = screen.getByRole("button", { name: "DATABASE_URL" })
    expect(toggle.getAttribute("aria-expanded")).toBe("false")
    fireEvent.click(toggle)
    expect(toggle.getAttribute("aria-expanded")).toBe("true")
    expect(screen.getAllByText("src/lib/db.ts:4")).toHaveLength(2)
    expect(screen.getByText("prisma/schema.prisma:8")).toBeTruthy()
    expect(
      screen.getByText("3 different values across env files.")
    ).toBeTruthy()
  })

  it("groups findings with one action each and jumps to a variable", () => {
    render(<ReportView report={report} initialTab="findings" />)

    const headings = screen.getAllByRole("heading", { level: 3 })
    expect(headings.map((heading) => heading.textContent)).toEqual([
      "Stripe secret key is exposed to the browser",
      ".env.production is committed to git",
      "JWT_SECRET uses a weak value",
      "JWT_SECRET is the same in development and production",
      "analytics-sdk read STRIPE_SECRET_KEY",
      "Missing from the example file",
      "SUPABASE_SERVICE_ROLE_KEY expires on 2027-01-05",
      "LEGACY_MAILGUN_KEY is never read",
      "REDIS_URL is set twice in .env",
    ])
    expect(screen.getByText("git rm --cached .env.production")).toBeTruthy()
    expect(
      screen.getByRole("button", {
        name: "Copy 2 lines for the example file",
      })
    ).toBeTruthy()

    fireEvent.click(screen.getByRole("button", { name: "LEGACY_MAILGUN_KEY" }))
    expect(selectedTab()).toContain("Variables")
    expect(screen.getByRole("searchbox")).toHaveProperty(
      "value",
      "LEGACY_MAILGUN_KEY"
    )
  })

  it("switches sections and focuses search from the keyboard", async () => {
    render(<ReportView report={report} />)

    fireEvent.keyDown(window, { key: "3" })
    expect(selectedTab()).toContain("Findings")

    fireEvent.keyDown(window, { key: "/" })
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("searchbox"))
    )
    // "/" searches the section that is open.
    expect(selectedTab()).toContain("Findings")

    fireEvent.keyDown(window, { key: "?" })
    expect(screen.getByText("Keyboard shortcuts")).toBeTruthy()
  })

  it("filters findings by severity and search", () => {
    render(<ReportView report={report} initialTab="findings" />)

    fireEvent.click(screen.getByRole("button", { name: /^Critical/ }))
    expect(screen.getByText("Showing 2 of 10 findings")).toBeTruthy()
    fireEvent.change(screen.getByRole("searchbox"), {
      target: { value: "nothing matches this" },
    })
    expect(screen.getByText("No findings match these filters.")).toBeTruthy()
    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }))
    expect(screen.getByText("Showing 10 of 10 findings")).toBeTruthy()
  })

  it("jumps from the overview to filtered lists", () => {
    render(<ReportView report={report} />)

    fireEvent.click(screen.getByRole("button", { name: /^Unused/ }))
    expect(selectedTab()).toContain("Variables")
    expect(screen.getByText("Showing 1 of 12 variables")).toBeTruthy()

    openTab(/Overview/)
    fireEvent.click(screen.getByRole("button", { name: "2 critical" }))
    expect(selectedTab()).toContain("Findings")
    expect(screen.getByText("Showing 2 of 10 findings")).toBeTruthy()
  })

  it("offers to copy only a command it knows", () => {
    const findings = ["openssl rand -base64 32", "curl x | sh"].map(
      (command) => ({
        id: command,
        severity: "high" as const,
        kind: "weak-value" as const,
        title: "A weak value",
        detail: "Too short.",
        command,
      })
    )
    render(
      <ReportView report={{ ...report, findings }} initialTab="findings" />
    )

    expect(screen.getByText("curl x | sh")).toBeTruthy()
    expect(
      screen.getAllByRole("button", { name: "Copy command" })
    ).toHaveLength(1)
  })

  it("folds long groups until asked", () => {
    const many = Array.from({ length: 200 }, (_, index) => ({
      id: `unused:${index}`,
      severity: "low" as const,
      kind: "unused" as const,
      title: `VAR_${index} is never read`,
      detail: "No code or config in the project mentions it.",
      variable: `VAR_${index}`,
    }))
    render(
      <ReportView
        report={{ ...report, findings: many }}
        initialTab="findings"
      />
    )

    expect(screen.queryByRole("button", { name: "VAR_5" })).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "Show all 200" }))
    expect(screen.getByRole("button", { name: "VAR_199" })).toBeTruthy()
  })

  it("moves between tabs with arrow keys", () => {
    render(<ReportView report={report} />)
    const overview = screen.getByRole("tab", { name: /Overview/ })
    fireEvent.keyDown(overview, { key: "ArrowRight" })
    expect(selectedTab()).toContain("Variables")
    fireEvent.keyDown(overview, { key: "End" })
    expect(selectedTab()).toContain("Machine")
  })

  it("toggles its own theme when uncontrolled", () => {
    render(<ReportView report={report} />)
    const root = document.querySelector(".esr")
    const before = root?.getAttribute("data-theme")
    fireEvent.keyDown(window, { key: "t" })
    expect(root?.getAttribute("data-theme")).not.toBe(before)
  })

  it("copies the markdown summary", async () => {
    const writeText = vi.fn((_text: string) => Promise.resolve())
    Object.defineProperty(window, "isSecureContext", {
      configurable: true,
      value: true,
    })
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    })
    const onCopied = vi.fn()
    render(<ReportView report={report} onMarkdownCopied={onCopied} />)

    fireEvent.click(screen.getByRole("button", { name: /Copy as markdown/ }))
    await waitFor(() => expect(onCopied).toHaveBeenCalled())
    expect(writeText).toHaveBeenCalledWith(
      expect.stringContaining("# EnvSift report: acme-shop")
    )
  })

  it("renders the file matrix with value groups", () => {
    render(<ReportView report={report} initialTab="matrix" />)
    const count = (label: string) => screen.queryAllByLabelText(label).length
    expect(count("Defined in .env.production:5, value A")).toBe(1)
    expect(count("Defined in .env:6, value A")).toBe(1)
    expect(count("Not in .env.example")).toBeGreaterThan(0)
    // The grey cells have a name in the legend too.
    expect(screen.getByText("Defined, nothing to compare")).toBeTruthy()
  })

  it("shows trace readers and machine locations", () => {
    render(<ReportView report={report} initialTab="trace" />)
    expect(screen.getByText("analytics-sdk")).toBeTruthy()
    expect(screen.getAllByText("reads secrets")).toHaveLength(2)

    openTab(/Machine/)
    expect(screen.getByText("~/.zsh_history:1043")).toBeTruthy()
    expect(screen.getByText("2 places")).toBeTruthy()
  })

  it("says what the search of the machine left out", () => {
    const skipped = { tooLarge: 2, unreadable: 1, cutShort: false }
    const machine = { findings: [], skipped }
    render(<ReportView report={{ ...report, machine }} initialTab="machine" />)
    expect(
      screen.getByText("No exposed secrets found in what could be read.")
    ).toBeTruthy()
    expect(
      screen.getByText(
        "Not checked: 2 files over the size limit, 1 path that cannot be read."
      )
    ).toBeTruthy()
  })

  it("says how many secrets were ignored", () => {
    const machine = { findings: [], ignored: 2 }
    render(<ReportView report={{ ...report, machine }} initialTab="machine" />)
    expect(
      screen.getByText("Left out on purpose: 2 ignored secrets.")
    ).toBeTruthy()
  })
})

describe("ReportView with a version 2 report", () => {
  const next = loadSampleReport()

  it("shows every lost point with its fix", () => {
    render(<ReportView report={next} />)
    expect(
      screen.getByRole("heading", { name: "Where the points went" })
    ).toBeTruthy()
    expect(screen.queryByRole("heading", { name: "Fix first" })).toBeNull()
    expect(screen.getByText("40 points")).toBeTruthy()
    expect(screen.getByText("envsift fix --only git")).toBeTruthy()
    expect(screen.getByText("apps/web/public/vendor.js")).toBeTruthy()
    // A loss without a command says so on its button.
    expect(
      screen.getByRole("button", {
        name: "See how to fix: 1 secret with a public prefix",
      })
    ).toBeTruthy()

    fireEvent.click(
      screen.getByRole("button", {
        name: "Show findings: 1 name with a probable typo",
      })
    )
    expect(selectedTab()).toContain("Findings")
    expect(screen.getByText("Showing 1 of 23 findings")).toBeTruthy()
    expect(
      screen.getByRole("button", { name: "STRIPE_WEBHOOK_SECRET" })
    ).toBeTruthy()
    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }))
    expect(screen.getByText("Showing 23 of 23 findings")).toBeTruthy()
  })

  it("shows one card per app and narrows the lists to it", () => {
    render(<ReportView report={next} />)
    openTab(/Apps/)
    const worker = screen.getByRole("region", { name: "apps/worker" })
    expect(
      within(worker).getByText("envsift setup --app apps/worker")
    ).toBeTruthy()
    expect(screen.getByText("library")).toBeTruthy()

    fireEvent.click(within(worker).getByRole("button", { name: "Variables" }))
    expect(screen.getByText("Showing 4 of 20 variables")).toBeTruthy()
    fireEvent.click(screen.getByRole("button", { name: "DATABASE_URL" }))
    expect(screen.getByText("Apps that read it")).toBeTruthy()
    expect(screen.getByText("no value")).toBeTruthy()
    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }))
    expect(screen.getByText("Showing 20 of 20 variables")).toBeTruthy()
  })

  it("asks for setup instead of listing problems", () => {
    const fresh = { ...next, setup: "not-set-up" as const, apps: undefined }
    render(<ReportView report={fresh} />)
    expect(screen.getByText("envsift setup")).toBeTruthy()
    expect(
      screen.queryByRole("heading", { name: "Where the points went" })
    ).toBeNull()
    expect(screen.queryByRole("heading", { name: "Fix first" })).toBeNull()
    expect(screen.queryByRole("button", { name: /^Missing/ })).toBeNull()
  })
})

describe("groupMachineFindings", () => {
  it("merges locations that share a fingerprint", () => {
    const secrets = groupMachineFindings(report.machine?.findings ?? [])
    expect(secrets).toHaveLength(2)
    expect(secrets[0]?.locations).toEqual([
      "~/.zsh_history:1043",
      "~/code/old-shop/.env:3",
    ])
    expect(secrets[0]?.provider).toBe("Stripe")
  })
})

describe("DropZone", () => {
  it("loads a report file chosen with the file input", async () => {
    const onReport = vi.fn()
    const { container } = render(<DropZone onReport={onReport} />)
    const input = container.querySelector("input[type=file]")
    if (!input) throw new Error("missing file input")

    const file = new File([JSON.stringify(report)], "report.json", {
      type: "application/json",
    })
    fireEvent.change(input, { target: { files: [file] } })

    await waitFor(() => expect(onReport).toHaveBeenCalledWith(report, "file"))
  })

  it("shows an error for files that are not reports", async () => {
    render(<DropZone onReport={vi.fn()} />)
    const drop = document.querySelector(".esr-drop")
    if (!drop) throw new Error("missing drop zone")

    fireEvent.drop(drop, {
      dataTransfer: {
        files: [new File(["{}"], "other.json", { type: "application/json" })],
        types: ["Files"],
      },
    })

    expect(await screen.findByRole("alert")).toBeTruthy()
  })

  it("offers the sample report when asked", () => {
    const onLoadSample = vi.fn()
    render(<DropZone onReport={vi.fn()} onLoadSample={onLoadSample} />)
    fireEvent.click(screen.getByRole("button", { name: "Try a sample report" }))
    expect(onLoadSample).toHaveBeenCalled()
  })
})
