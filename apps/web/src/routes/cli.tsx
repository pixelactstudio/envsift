import { useState } from "react"
import { createFileRoute, Link } from "@tanstack/react-router"
import { CheckIcon, ClipboardIcon, TerminalIcon } from "lucide-react"

import { Button } from "@/components/ui/button"
import {
  CLI_GROUPS,
  commandAnchor,
  commandsInGroup,
  EXIT_CODES,
  GLOBAL_FLAGS,
  INSTALL_METHODS,
} from "@/data/cli-commands"
import type { CliCommand, InstallMethod } from "@/data/cli-commands"
import { useAnalytics } from "@/lib/analytics"
import { copyText } from "@/lib/clipboard"
import { seoHead } from "@/lib/seo"

export const Route = createFileRoute("/cli")({
  head: () =>
    seoHead(
      "EnvSift CLI: Install and Command Reference",
      "Install the envsift CLI with curl, PowerShell, npm or Cargo. Scan env usage, explain variables, share encrypted env files and block leaked secrets.",
      "/cli",
      { kind: "page" }
    ),
  component: CliPage,
})

function InstallRow({ method }: { method: InstallMethod }) {
  const track = useAnalytics()
  const [status, setStatus] = useState<"idle" | "copied" | "failed">("idle")

  async function copy() {
    try {
      await copyText(method.command)
      setStatus("copied")
      track("install command copied", { method: method.id })
    } catch {
      setStatus("failed")
    }
  }

  return (
    <li className="mb-4 flex flex-wrap items-center gap-3 border bg-muted/30 p-3">
      <span className="text-xs font-medium">{method.label}</span>
      <code className="min-w-0 flex-1 basis-full font-mono text-xs [overflow-wrap:anywhere] sm:basis-0">
        {method.command}
      </code>
      <Button
        type="button"
        variant="outline"
        size="sm"
        onClick={copy}
        aria-label={`Copy the ${method.label} install command`}
      >
        {status === "copied" ? (
          <CheckIcon data-icon="inline-start" />
        ) : (
          <ClipboardIcon data-icon="inline-start" />
        )}
        {{ idle: "Copy", copied: "Copied", failed: "Copy failed" }[status]}
      </Button>
    </li>
  )
}

function CommandCard({ command }: { command: CliCommand }) {
  return (
    <article
      id={commandAnchor(command)}
      className="min-w-0 scroll-mt-20 border bg-card p-5"
    >
      <h3 className="font-mono font-medium">envsift {command.name}</h3>
      <p className="mt-2 text-sm/relaxed text-muted-foreground">
        {command.summary}
      </p>
      <pre className="mt-3 border bg-muted p-3 text-xs [overflow-wrap:anywhere] whitespace-pre-wrap">
        <code>{command.usage}</code>
      </pre>
      <p className="mt-3 text-xs text-muted-foreground">Example</p>
      <pre className="mt-3 border bg-muted p-3 text-xs [overflow-wrap:anywhere] whitespace-pre-wrap">
        <code>$ {command.example}</code>
      </pre>
    </article>
  )
}

function CliPage() {
  return (
    <main className="mx-auto min-h-[calc(100svh-3.5rem)] w-full max-w-5xl px-4 py-10 sm:px-6 lg:px-8 lg:py-16">
      <TerminalIcon className="size-8 text-primary" />
      <p className="mt-4 text-xs font-semibold tracking-[0.18em] text-primary uppercase">
        Command line
      </p>
      <h1 className="mt-3 max-w-3xl text-3xl font-semibold tracking-tight sm:text-5xl">
        The envsift CLI
      </h1>
      <p className="mt-4 max-w-3xl text-base/relaxed text-muted-foreground">
        One binary to scan, explain, report, share and protect your env files.
        It runs on your machine and never uploads values.
      </p>

      <nav
        aria-label="On this page"
        className="mt-8 flex flex-wrap gap-x-4 gap-y-2 text-sm underline-offset-3"
      >
        <a href="#install" className="underline">
          Install
        </a>
        <a href="#global-flags" className="underline">
          Flags and exit codes
        </a>
        {CLI_GROUPS.map((group) => (
          <a key={group.id} href={`#group-${group.id}`} className="underline">
            {group.title}
          </a>
        ))}
      </nav>

      <div className="mt-12 space-y-8">
        <section id="install" className="scroll-mt-20">
          <h2 className="text-xl font-semibold">Install</h2>
          <ul className="mt-4">
            {INSTALL_METHODS.map((method) => (
              <InstallRow key={method.id} method={method} />
            ))}
          </ul>
        </section>

        <section id="telemetry" className="scroll-mt-20">
          <h2 className="text-xl font-semibold">Telemetry</h2>
          <p className="mt-3 text-sm/relaxed text-muted-foreground">
            envsift sends anonymous usage events: the command name, success or
            failure, a duration bucket, version, OS and whether it runs in CI.
            Never values, variable names, file names or paths. The first run
            prints a notice.
          </p>
          <p className="mt-3 text-sm/relaxed text-muted-foreground">
            Turn it off with envsift telemetry disable, or set
            ENVSIFT_TELEMETRY=0 or DO_NOT_TRACK=1.
          </p>
        </section>

        <section id="global-flags" className="scroll-mt-20">
          <h2 className="text-xl font-semibold">Global flags</h2>
          <p className="mt-2 text-sm/relaxed text-muted-foreground">
            Every command accepts these flags.
          </p>
          <ul className="mt-3 grid gap-2 text-sm/relaxed text-muted-foreground">
            {GLOBAL_FLAGS.map((item) => (
              <li key={item.flag}>
                <code className="text-foreground">{item.flag}</code>{" "}
                {item.summary}
              </li>
            ))}
          </ul>
          <h3 className="mt-6 font-semibold">Exit codes</h3>
          <ul className="mt-3 grid gap-2 text-sm/relaxed text-muted-foreground">
            {EXIT_CODES.map((item) => (
              <li key={item.code}>
                <code className="text-foreground">{item.code}</code>{" "}
                {item.summary}
              </li>
            ))}
          </ul>
        </section>

        {CLI_GROUPS.map((group) => (
          <section
            key={group.id}
            id={`group-${group.id}`}
            className="scroll-mt-20"
          >
            <h2 className="text-xl font-semibold">{group.title}</h2>
            <p className="mt-2 text-sm/relaxed text-muted-foreground">
              {group.description}
            </p>
            <div className="mt-4 grid gap-3 lg:grid-cols-2">
              {commandsInGroup(group.id).map((command) => (
                <CommandCard key={command.name} command={command} />
              ))}
            </div>
          </section>
        ))}

        <section>
          <h2 className="text-xl font-semibold">
            Open a report in the browser
          </h2>
          <p className="mt-3 text-sm/relaxed text-muted-foreground">
            envsift report serves its viewer locally. You can also open a saved
            report JSON on the{" "}
            <Link
              to="/report"
              className="underline underline-offset-3 hover:text-foreground"
              data-ph-capture
              data-ph-capture-attribute-action="navigate"
              data-ph-capture-attribute-destination="report"
              data-ph-capture-attribute-location="cli_page"
            >
              report viewer
            </Link>
            .
          </p>
        </section>
      </div>
    </main>
  )
}
