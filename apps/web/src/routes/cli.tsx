import { createFileRoute, Link } from "@tanstack/react-router"
import { TerminalIcon } from "lucide-react"

import { AppScreen } from "@/components/app-screen"
import { InstallRow } from "@/components/install-row"
import { APP_SCREENS } from "@/data/app-screens"
import {
  CLI_GROUPS,
  commandAnchor,
  commandsInGroup,
  EXIT_CODES,
  GLOBAL_FLAGS,
  INSTALL_METHODS,
} from "@/data/cli-commands"
import type { CliCommand } from "@/data/cli-commands"
import { seoHead } from "@/lib/seo"

export const Route = createFileRoute("/cli")({
  head: () =>
    seoHead(
      "EnvSift CLI: Install and Command Reference",
      "Install the envsift CLI with curl, PowerShell, npm or Cargo. Let AI agents use secrets without reading them, explain variables and share env files encrypted.",
      "/cli",
      { kind: "page" }
    ),
  component: CliPage,
})

const APP_KEYS = [
  { key: "1 to 5", does: "Home, Variables, Agents, Trace, Leaks" },
  { key: "↵", does: "open or fix what is selected" },
  { key: "/", does: "search" },
  { key: ":", does: "do or find anything" },
  { key: "a", does: "look at one app" },
  { key: "r", does: "show a value for eight seconds" },
  { key: "y t n", does: "answer an agent: once, for 15 minutes, no" },
  { key: "p", does: "pause every agent" },
  { key: "s", does: "on Trace, stop the command" },
  { key: "d", does: "on Leaks, where to rotate a secret" },
  { key: "?", does: "every key" },
  { key: "q", does: "quit" },
]

// A browser may end a line between the two hyphens of a flag.
function keepFlags(text: string) {
  const parts = text.split(/(\[?--[a-z][\w-]*\]?)/)
  return parts.map((part, index) =>
    index % 2 === 1 ? (
      <span key={index} className="whitespace-nowrap">
        {part}
      </span>
    ) : (
      part
    )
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
        {keepFlags(command.summary)}
      </p>
      <pre className="mt-3 border bg-muted p-3 text-xs [overflow-wrap:anywhere] whitespace-pre-wrap">
        <code>{keepFlags(command.usage)}</code>
      </pre>
      <p className="mt-3 text-xs text-muted-foreground">Example</p>
      <pre className="mt-3 border bg-muted p-3 text-xs [overflow-wrap:anywhere] whitespace-pre-wrap">
        <code>$ {keepFlags(command.example)}</code>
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
        One binary that lets AI agents use your secrets without reading them,
        and that scans, explains, reports on and shares your env files. It runs
        on your machine and never uploads values.
      </p>

      <nav
        aria-label="On this page"
        className="mt-8 flex flex-wrap gap-x-4 gap-y-2 text-sm underline-offset-3"
      >
        <a href="#install" className="underline">
          Install
        </a>
        <a href="#app" className="underline">
          Terminal app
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

        <section id="app" className="scroll-mt-20">
          <h2 className="text-xl font-semibold">Terminal app</h2>
          <p className="mt-3 text-sm/relaxed text-muted-foreground">
            Run <code className="text-foreground">envsift</code> with no
            command, or <code className="text-foreground">envsift ui</code>, in
            your project. It shows what needs attention, every variable, what AI
            agents run, which packages read your secrets and where secrets lie
            around. Only a person can open it.
          </p>
          <dl className="mt-3 grid gap-2 text-sm/relaxed sm:grid-cols-2">
            {APP_KEYS.map((item) => (
              <div key={item.key} className="flex gap-3">
                <dt className="w-14 shrink-0 font-mono">{item.key}</dt>
                <dd className="text-muted-foreground">{item.does}</dd>
              </div>
            ))}
          </dl>
          <div className="mt-6 grid gap-6 lg:grid-cols-2">
            {APP_SCREENS.map((screen) => (
              <figure key={screen.name} className="min-w-0">
                <AppScreen name={screen.name} alt={screen.alt} />
                <figcaption className="mt-2 text-xs text-muted-foreground">
                  {screen.caption}
                </figcaption>
              </figure>
            ))}
          </div>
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
          <p className="mt-2 text-sm/relaxed text-muted-foreground">
            exec, mask and trace pass on the exit code of the command they run.
          </p>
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
              {group.id === "agents" && (
                <>
                  {" "}
                  <Link
                    to="/agents"
                    className="underline underline-offset-3 hover:text-foreground"
                    data-ph-capture
                    data-ph-capture-attribute-action="navigate"
                    data-ph-capture-attribute-destination="agents"
                    data-ph-capture-attribute-location="cli_page"
                  >
                    How it works with AI agents
                  </Link>
                  .
                </>
              )}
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
