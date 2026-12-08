import { createFileRoute, Link, useRouter } from "@tanstack/react-router"
import { ArrowUpRightIcon } from "lucide-react"

import { GithubIcon } from "@/components/github-icon"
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
import { seoHead } from "@/lib/seo"

export const Route = createFileRoute("/")({
  head: () =>
    seoHead(
      "Free .env Tools — Compare, Validate & Format",
      `Compare, validate, format, merge, redact, and convert .env files free in your browser with ${SITE_CONFIG.name}. No uploads or server processing.`,
      "/",
      { image: "home", kind: "website" }
    ),
  component: HomePage,
})

function HomePage() {
  return (
    <main className="mx-auto flex min-h-[calc(100svh-3.5rem)] w-full max-w-7xl flex-col px-4 py-8 sm:px-6 lg:px-8 lg:py-7">
      <section className="grid items-end gap-5 border-b pb-7 lg:grid-cols-[1fr_auto]">
        <div className="max-w-3xl">
          <p className="text-xs font-semibold tracking-[0.18em] text-primary uppercase">
            Private developer utilities
          </p>
          <h1 className="mt-3 text-3xl font-semibold tracking-tight text-balance sm:text-5xl">
            All your .env tools, in one private workspace.
          </h1>
          <p className="mt-3 max-w-2xl text-sm/relaxed text-muted-foreground sm:text-base/relaxed">
            Compare, validate, format, merge, redact, and convert .env files
            without sending credentials to a server.
          </p>
        </div>
        <div className="hidden border-l border-primary/40 pl-5 text-xs/relaxed text-muted-foreground lg:block">
          <p className="font-medium text-foreground">Browser-only processing</p>
          <p>No uploads. No accounts. No saved files.</p>
        </div>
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
          {plural(group.entries.length)}
        </p>
      </div>

      <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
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

function plural(count: number) {
  return count === 1 ? "1 tool" : `${count} tools`
}
