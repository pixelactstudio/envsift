import type { ReactNode } from "react"
import { createFileRoute, Link } from "@tanstack/react-router"
import { ArrowUpRightIcon, BotIcon } from "lucide-react"

import { InstallRow } from "@/components/install-row"
import { Terminal } from "@/components/terminal"
import { SITE_CONFIG } from "@/constants/site"
import { INSTALL_METHODS } from "@/data/cli-commands"
import { seoHead } from "@/lib/seo"

export const Route = createFileRoute("/agents")({
  head: () =>
    seoHead(
      "Use .env Secrets With Claude Code, Codex and Cursor",
      "Let AI coding agents run your app without reading your secrets: values go into the command, output is scrubbed, live keys need your approval.",
      "/agents",
      { kind: "article" }
    ),
  component: AgentsPage,
})

// Everything here is in docs/agents.md, and the output is what the CLI prints.
const RUN = [
  "$ envsift exec -- ./migrate.sh",
  "Connecting to [DATABASE_URL]",
  "Stripe key [STRIPE_SECRET_KEY]",
  "Listening on port 3000",
]

const REFUSED = [
  "$ envsift exec --env production -- ./migrate.sh",
  "Waiting for a person to run `envsift agent approve h6kjr` in their own",
  "terminal (up to 60 seconds).",
  "",
  "$ envsift agent approve    # typed by the agent",
  "✗ this was started by Claude Code; a person has to do this in a terminal",
  "  they opened themselves",
]

const TOOLS = [
  {
    name: "env_describe",
    what: "Variable names of an environment, the shape of each value (kind, provider, length, URL host), the files that define it and whether it looks secret.",
  },
  {
    name: "env_missing",
    what: "Variables the code reads or .env.example lists that nobody has set, with where they are used.",
  },
  {
    name: "run_with_env",
    what: "Runs a command with the values. The agent gets the scrubbed output and the exit code.",
  },
  {
    name: "request_value",
    what: "Asks you to type a missing value, through your agent's own prompt. It is saved to .env or the team file and never shown to the agent.",
  },
]

const LIMITS = [
  {
    title: "A program that runs as you",
    text: "The agent, envsift and your files all belong to the same user. The checks stop shortcuts, not a program written to hide where it comes from or to change envsift's own files. For that, use your agent's sandbox, a container or a virtual machine without your secrets.",
  },
  {
    title: "A command written to send values away",
    text: "exec gives real values to the command. One that sends them over the network, writes them to a file the agent then reads, or encodes them in a way the scrubber does not know (encrypted, compressed, one character at a time) gets through. Read what agents run, above all with production values.",
  },
  {
    title: "An agent with a full shell",
    text: "It can read files by other means, such as a script of its own. The deny rules are only written for Claude Code.",
  },
  {
    title: "A quick yes from you",
    text: "An approval is only as good as the look you take at the command. It says nothing about what the scripts it starts do.",
  },
  {
    title: "Secrets that are already out",
    text: "If a value was pasted into a chat or committed before, rotate it. envsift exposed and envsift panic help you find them.",
  },
  {
    title: "What your model provider sees",
    text: "Names, value shapes, file paths and scrubbed output still reach it. They are not secret, but they describe your setup.",
  },
]

function Section({
  id,
  title,
  children,
}: {
  id: string
  title: string
  children: ReactNode
}) {
  return (
    <section id={id} className="scroll-mt-20" aria-labelledby={`${id}-title`}>
      <h2 id={`${id}-title`} className="text-xl font-semibold tracking-tight">
        {title}
      </h2>
      <div className="mt-3 grid min-w-0 gap-4 text-sm/relaxed text-muted-foreground">
        {children}
      </div>
    </section>
  )
}

function Code({ children }: { children: ReactNode }) {
  return <code className="text-foreground">{children}</code>
}

function AgentsPage() {
  const curl = INSTALL_METHODS.find((method) => method.id === "curl")!
  return (
    <main className="mx-auto min-h-[calc(100svh-3.5rem)] w-full max-w-3xl px-4 py-10 sm:px-6 lg:py-16">
      <BotIcon className="size-8 text-primary" />
      <p className="mt-4 text-xs font-semibold tracking-[0.18em] text-primary uppercase">
        AI agents
      </p>
      <h1 className="mt-3 text-3xl font-semibold tracking-tight text-balance sm:text-4xl">
        Let your agent use secrets without reading them
      </h1>
      <p className="mt-4 text-base/relaxed text-muted-foreground">
        Claude Code, Codex and Cursor run your tests, dev servers and
        migrations, and all of that needs env values. With EnvSift they use the
        values and see <Code>[NAME]</Code> where one would be printed.
      </p>

      <div className="mt-12 grid gap-12">
        <Section id="problem" title="The problem">
          <p>
            The usual way to give an agent your values is to let it read{" "}
            <Code>.env</Code>. That puts every secret into the model&apos;s
            context, its logs and whatever it decides to print. A page or a
            comment with a hidden instruction can steer it from there.
          </p>
        </Section>

        <Section id="how" title="How it works">
          <ul className="grid list-disc gap-2 pl-5">
            <li>
              The agent runs commands through <Code>envsift exec</Code> or the{" "}
              <Code>envsift</Code> MCP server.
            </li>
            <li>
              The values go into the command&apos;s environment, not into the
              agent&apos;s context.
            </li>
            <li>
              Secrets in the output are replaced with <Code>[NAME]</Code>, also
              when they come out as base64, hex or percent-encoding.
            </li>
            <li>
              Live keys, production and other protected environments need a
              person&apos;s approval.
            </li>
            <li>Every run is logged, with names only.</li>
          </ul>
          <Terminal
            lines={RUN}
            caption="The script got the real values. Whoever reads the output sees names."
          />
        </Section>

        <Section id="set-up" title="Set it up">
          <p>Install the CLI:</p>
          <ul>
            <InstallRow method={curl} />
          </ul>
          <p>
            <Link
              to="/cli"
              className="underline underline-offset-3 hover:text-foreground"
              data-ph-capture
              data-ph-capture-attribute-action="navigate"
              data-ph-capture-attribute-destination="cli"
              data-ph-capture-attribute-location="agents_page"
            >
              Windows, npm and Cargo
            </Link>
          </p>
          <p>Then, in your project and in your own terminal:</p>
          <Terminal
            lines={["$ envsift agent init"]}
            caption="It shows a diff and asks before it writes anything."
          />
          <ul className="grid list-disc gap-2 pl-5">
            <li>
              <Code>.mcp.json</Code> gets the <Code>envsift</Code> MCP server.
            </li>
            <li>
              <Code>.claude/settings.json</Code> gets deny rules: Claude Code
              does not read your <Code>.env</Code> files, SSH and AWS keys or
              envsift&apos;s own files, and does not approve its own requests.
              Templates such as <Code>.env.example</Code> stay readable.
            </li>
            <li>
              <Code>AGENTS.md</Code> gets a short block that tells agents how to
              work with envsift.
            </li>
          </ul>
          <p>Restart your agent so it loads the server.</p>
          <p>
            <strong className="text-foreground">Claude Code:</strong> you are
            done. With its sandbox on, its shell cannot read <Code>.env</Code>{" "}
            files at all, so it uses the MCP tools, which keep working.
          </p>
          <p>
            <strong className="text-foreground">
              Codex, Cursor and others:
            </strong>{" "}
            they get the instructions from <Code>AGENTS.md</Code>. If yours does
            not read <Code>.mcp.json</Code>, add an MCP server by hand with the
            command <Code>envsift</Code> and the arguments{" "}
            <Code>[&quot;mcp&quot;]</Code>. The deny rules are only written for
            Claude Code.
          </p>
        </Section>

        <Section id="tools" title="What the agent gets">
          <p>Four MCP tools. None of them returns a value.</p>
          <dl className="grid gap-3 border bg-muted/30 p-4">
            {TOOLS.map((tool) => (
              <div key={tool.name}>
                <dt>
                  <Code>{tool.name}</Code>
                </dt>
                <dd>{tool.what}</dd>
              </div>
            ))}
          </dl>
        </Section>

        <Section id="approvals" title="You stay in charge">
          <p>
            Live keys, and every environment except development, wait for you.
            The agent cannot answer for you: not with a flag, not by editing the
            policy, not by running the approval itself.
          </p>
          <Terminal
            lines={REFUSED}
            caption="An agent that tries to approve its own request is turned away."
          />
          <ul className="grid list-disc gap-2 pl-5">
            <li>
              <Code>envsift agent approve</Code> in your own terminal answers
              what is waiting: once, for 15 minutes, or no.
            </li>
            <li>
              <Code>envsift agent grant production --minutes 15</Code> opens an
              environment ahead of time.
            </li>
            <li>
              <Code>envsift agent log</Code> shows what ran, with which
              environment and who started it.
            </li>
            <li>
              <Code>.envsift/agent.toml</Code> sets the policy per environment:{" "}
              <Code>auto</Code>, <Code>grant</Code> or <Code>deny</Code>. Looser
              rules only count after you have reviewed them.
            </li>
          </ul>
        </Section>

        <Section id="limits" title="What it cannot stop">
          <p>
            This is built for an agent that is helpful but careless, or steered
            by a prompt injection. It is not a wall against a determined
            program.
          </p>
          <ul className="grid gap-3">
            {LIMITS.map((limit) => (
              <li
                key={limit.title}
                className="border-l-2 border-primary/40 pl-3"
              >
                <p className="font-medium text-foreground">{limit.title}</p>
                <p>{limit.text}</p>
              </li>
            ))}
          </ul>
        </Section>

        <p className="flex flex-wrap gap-x-4 gap-y-2 text-sm">
          <a
            href={`${SITE_CONFIG.github.url}/blob/main/docs/agents.md`}
            target="_blank"
            rel="noreferrer"
            className="inline-flex items-center gap-1 font-medium text-primary underline underline-offset-3"
            data-ph-capture
            data-ph-capture-attribute-action="navigate_external"
            data-ph-capture-attribute-destination="github"
            data-ph-capture-attribute-location="agents_page"
          >
            Read the full guide
            <ArrowUpRightIcon className="size-3.5" />
          </a>
          <Link
            to="/cli"
            className="inline-flex items-center gap-1 font-medium text-primary underline underline-offset-3"
            data-ph-capture
            data-ph-capture-attribute-action="navigate"
            data-ph-capture-attribute-destination="cli"
            data-ph-capture-attribute-location="agents_page"
          >
            Every command for agents
            <ArrowUpRightIcon className="size-3.5" />
          </Link>
        </p>
      </div>
    </main>
  )
}
