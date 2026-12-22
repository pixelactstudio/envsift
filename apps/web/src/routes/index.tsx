import { createFileRoute, Link, useRouter } from "@tanstack/react-router"
import { ArrowUpRightIcon } from "lucide-react"

import { GithubIcon } from "@/components/github-icon"
import { InstallRow } from "@/components/install-row"
import { Terminal } from "@/components/terminal"
import { buttonVariants } from "@/components/ui/button"
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card"
import { SITE_CONFIG } from "@/constants/site"
import { HOME_GROUPS } from "@/constants/tool-groups"
import type { HomeEntry, HomeGroup } from "@/constants/tool-groups"
import { INSTALL_METHODS } from "@/data/cli-commands"
import { seoHead } from "@/lib/seo"
import { cn, plural } from "@/lib/utils"

export const Route = createFileRoute("/")({
  head: () =>
    seoHead(
      "Let AI Agents Use .env Secrets Without Reading Them",
      `${SITE_CONFIG.name} lets Claude Code, Codex and Cursor run your app without reading your secrets, with free browser tools to compare, check and share .env files.`,
      "/",
      { image: "home", kind: "website" }
    ),
  component: HomePage,
})

// What `envsift exec` prints when a script writes out what it was given. The
// fake key is cut short.
const RUN = [
  "$ envsift exec -- ./migrate.sh",
  "Fake keys: STRIPE_SECRET_KEY. Real values: DATABASE_URL.",
  "Connecting to [DATABASE_URL]",
  "Stripe key sk_test_VuQa…",
  "Listening on port 3000",
]

function HomePage() {
  const curl = INSTALL_METHODS.find((method) => method.id === "curl")!

  return (
    <main className="mx-auto flex min-h-[calc(100svh-3.5rem)] w-full max-w-7xl flex-col px-4 py-8 sm:px-6 lg:px-8 lg:py-10">
      <section className="grid items-center gap-8 border-b pb-8 lg:grid-cols-[1.1fr_1fr]">
        <div className="min-w-0">
          <p className="text-xs font-semibold tracking-[0.18em] text-primary uppercase">
            Command line tool for .env files
          </p>
          <h1 className="mt-3 text-3xl font-semibold tracking-tight text-balance sm:text-5xl">
            Let AI agents use your secrets without reading them.
          </h1>
          <p className="mt-4 max-w-2xl text-sm/relaxed text-muted-foreground sm:text-base/relaxed">
            Claude Code, Codex and Cursor run your app with fake API keys that
            only work at their own service, and see names where secrets would be
            printed. EnvSift also explains missing variables, shares files
            encrypted and keeps secrets out of git.
          </p>
          <div className="mt-5 flex flex-wrap gap-3">
            <Link
              to="/agents"
              className={buttonVariants({ size: "lg" })}
              data-ph-capture
              data-ph-capture-attribute-action="navigate"
              data-ph-capture-attribute-destination="agents"
              data-ph-capture-attribute-location="home_hero"
            >
              Set it up for your agent
            </Link>
            <Link
              to="/cli"
              className={buttonVariants({ variant: "outline", size: "lg" })}
              data-ph-capture
              data-ph-capture-attribute-action="navigate"
              data-ph-capture-attribute-destination="cli"
              data-ph-capture-attribute-location="home_hero"
            >
              All commands
            </Link>
          </div>
          <ul className="mt-5">
            <InstallRow method={curl} />
          </ul>
        </div>
        <Terminal
          lines={RUN}
          caption="The script got the real database address and a fake Stripe key. An agent reading this sees neither secret."
        />
      </section>

      <section className="grid items-center gap-8 border-b py-8 lg:grid-cols-[1fr_auto]">
        <div className="min-w-0">
          <h2 className="text-xl font-semibold tracking-tight sm:text-2xl">
            One screen for the whole repository
          </h2>
          <p className="mt-3 max-w-xl text-sm/relaxed text-muted-foreground">
            Run envsift in your project to see its health, every variable with
            the files and lines that use it, and the questions of AI agents,
            which you answer with one key.
          </p>
          {/* Relative on purpose: the prerender crawls links that start with
              "/", and would list /cli#app as a page of its own. */}
          <a
            href="cli#app"
            className={cn(
              buttonVariants({ variant: "outline", size: "lg" }),
              "mt-4"
            )}
            data-ph-capture
            data-ph-capture-attribute-action="navigate"
            data-ph-capture-attribute-destination="cli"
            data-ph-capture-attribute-location="home_app"
          >
            The terminal app
          </a>
        </div>
        <AppPicture />
      </section>

      {HOME_GROUPS.map((group) => (
        <HomeGroupSection key={group.id} group={group} />
      ))}

      <footer className="flex flex-col gap-1 border-t pt-4 text-[11px] text-muted-foreground sm:flex-row sm:items-center sm:justify-between">
        <p>{SITE_CONFIG.name} processes every file locally in this tab.</p>
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1">
          <p>
            Built for the community by{" "}
            <a
              href={SITE_CONFIG.damnLabs.url}
              data-ph-capture
              data-ph-capture-attribute-action="navigate_external"
              data-ph-capture-attribute-destination="damn_labs"
              data-ph-capture-attribute-location="home_footer"
              className="underline underline-offset-3 hover:text-foreground"
            >
              {SITE_CONFIG.damnLabs.name}
            </a>
            , a{" "}
            <a
              href={SITE_CONFIG.pixelactStudio.url}
              data-ph-capture
              data-ph-capture-attribute-action="navigate_external"
              data-ph-capture-attribute-destination="pixelact_studio"
              data-ph-capture-attribute-location="home_footer"
              className="underline underline-offset-3 hover:text-foreground"
            >
              {SITE_CONFIG.pixelactStudio.name}
            </a>{" "}
            product.
          </p>
          <a
            href={SITE_CONFIG.github.url}
            target="_blank"
            rel="noreferrer"
            className="inline-flex items-center gap-1.5 underline underline-offset-3 hover:text-foreground"
            data-ph-capture
            data-ph-capture-attribute-action="navigate_external"
            data-ph-capture-attribute-destination="github"
            data-ph-capture-attribute-location="home_footer"
          >
            <GithubIcon className="size-3" />
            {SITE_CONFIG.github.name}
          </a>
          <Link
            to="/guides"
            data-ph-capture
            data-ph-capture-attribute-action="navigate"
            data-ph-capture-attribute-destination="guides"
            data-ph-capture-attribute-location="home_footer"
            className="underline underline-offset-3 hover:text-foreground"
          >
            Guides
          </Link>
          <Link
            to="/privacy"
            data-ph-capture
            data-ph-capture-attribute-action="navigate"
            data-ph-capture-attribute-destination="privacy"
            data-ph-capture-attribute-location="home_footer"
            className="underline underline-offset-3 hover:text-foreground"
          >
            Privacy
          </Link>
        </div>
      </footer>
    </main>
  )
}

function EntryCard({ entry, ready }: { entry: HomeEntry; ready: boolean }) {
  return (
    <Card
      size="sm"
      className="h-full border-transparent transition-colors group-hover:bg-muted/50 group-focus-visible:ring-2 group-focus-visible:ring-ring"
    >
      <CardHeader>
        <div className="mb-2 flex items-center justify-between">
          <span className="grid size-8 place-items-center border bg-background text-primary">
            <entry.icon className="size-4" />
          </span>
          {ready && (
            <ArrowUpRightIcon className="size-4 text-muted-foreground transition-transform group-hover:translate-x-0.5 group-hover:-translate-y-0.5 group-hover:text-foreground" />
          )}
        </div>
        <CardTitle className="text-sm">{entry.title}</CardTitle>
        <CardDescription className="line-clamp-2">
          {entry.description}
        </CardDescription>
      </CardHeader>
      <CardContent className="mt-auto text-xs font-medium text-primary">
        {ready ? entry.cta : "Coming soon"}
      </CardContent>
    </Card>
  )
}

const APP_ALT =
  "The EnvSift terminal app: the apps of a repository on the left, and what needs attention on the right. First on the list is a secret that the app does not start without, with a key that generates it."

/** The home screen of the terminal app, in a made-up project. */
function AppPicture() {
  return (
    <div className="w-full max-w-[574px] min-w-0 border">
      <img
        src="/screens/app-home-light.webp"
        alt={APP_ALT}
        width={574}
        height={398}
        loading="lazy"
        className="h-auto w-full dark:hidden"
      />
      <img
        src="/screens/app-home-dark.webp"
        alt={APP_ALT}
        width={574}
        height={398}
        loading="lazy"
        className="hidden h-auto w-full dark:block"
      />
    </div>
  )
}

function HomeGroupSection({ group }: { group: HomeGroup }) {
  const router = useRouter()

  return (
    <section className="py-6" aria-labelledby={`home-group-${group.id}`}>
      <div className="mb-4 flex items-end justify-between gap-4">
        <div>
          <h2
            id={`home-group-${group.id}`}
            className="text-xl font-semibold tracking-tight"
          >
            {group.title}
          </h2>
          <p className="mt-1 text-sm text-muted-foreground">
            {group.description}
          </p>
        </div>
        <p className="hidden text-xs text-muted-foreground sm:block">
          {plural(group.entries.length, "tool")}
        </p>
      </div>

      <div
        className={cn(
          "grid gap-3 sm:grid-cols-2",
          group.entries.length % 4 === 0 ? "lg:grid-cols-4" : "lg:grid-cols-3"
        )}
      >
        {group.entries.map((entry) => {
          // Routes from other workstreams show as "Coming soon" until built.
          if (!Object.hasOwn(router.routesByPath, entry.to)) {
            return (
              <div key={entry.to} aria-disabled="true" className="opacity-70">
                <EntryCard entry={entry} ready={false} />
              </div>
            )
          }

          return (
            <Link
              key={entry.to}
              to={entry.to as "/"}
              className="group outline-none"
              data-ph-capture
              data-ph-capture-attribute-action="navigate"
              data-ph-capture-attribute-destination={entry.to}
              data-ph-capture-attribute-location={`home_${group.id}_grid`}
              data-ph-capture-attribute-tool={entry.id}
            >
              <EntryCard entry={entry} ready />
            </Link>
          )
        })}
      </div>
    </section>
  )
}
