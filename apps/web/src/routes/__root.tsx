import { HeadContent, Scripts, createRootRoute } from "@tanstack/react-router"
import { ThemeProvider } from "next-themes"

import { AppHeader } from "@/components/app-header"
import { NotFoundPage } from "@/components/not-found-page"
import { TooltipProvider } from "@/components/ui/tooltip"
import { SITE_CONFIG } from "@/constants/site"
import { Analytics } from "@/lib/analytics"
import { WebMcp } from "@/lib/webmcp"
import appCss from "../styles.css?url"
import interLatin from "@fontsource-variable/inter/files/inter-latin-wght-normal.woff2?url"

export const Route = createRootRoute({
  head: () => ({
    meta: [
      {
        charSet: "utf-8",
      },
      {
        name: "viewport",
        content: "width=device-width, initial-scale=1",
      },
      {
        title: `${SITE_CONFIG.name} — Private ENV tools for developers`,
      },
      {
        name: "description",
        content:
          "Compare, validate, format, merge and convert .env files, or send them encrypted, privately in your browser. No uploads or accounts.",
      },
      {
        name: "author",
        content: `${SITE_CONFIG.damnLabs.name}, ${SITE_CONFIG.pixelactStudio.name}`,
      },
      {
        name: "application-name",
        content: SITE_CONFIG.name,
      },
      {
        name: "robots",
        content: "index, follow, max-image-preview:large",
      },
      {
        property: "og:title",
        content: `${SITE_CONFIG.name} — Private ENV tools for developers`,
      },
      {
        property: "og:description",
        content:
          "Compare, validate, format, merge and convert .env files without uploading secrets.",
      },
      {
        property: "og:type",
        content: "website",
      },
      {
        property: "og:site_name",
        content: SITE_CONFIG.name,
      },
      {
        property: "og:url",
        content: SITE_CONFIG.url,
      },
      {
        name: "twitter:card",
        content: "summary",
      },
      {
        name: "twitter:title",
        content: `${SITE_CONFIG.name} — Private ENV tools for developers`,
      },
      {
        name: "twitter:description",
        content:
          "Compare, validate, format, merge and convert .env files without uploading secrets.",
      },
      {
        name: "theme-color",
        content: "#0a0a0a",
      },
    ],
    links: [
      {
        rel: "stylesheet",
        href: appCss,
      },
      {
        // Fetch the Latin face with the stylesheet instead of after it, so text
        // renders in Inter on first paint more often.
        rel: "preload",
        href: interLatin,
        as: "font",
        type: "font/woff2",
        crossOrigin: "anonymous",
      },
      {
        rel: "icon",
        href: SITE_CONFIG.logo,
        type: "image/svg+xml",
      },
      {
        rel: "manifest",
        href: "/manifest.json",
      },
    ],
  }),
  notFoundComponent: NotFoundPage,
  shellComponent: RootDocument,
})

function RootDocument({ children }: { children: React.ReactNode }) {
  const app = (
    <ThemeProvider
      attribute="class"
      defaultTheme="dark"
      enableSystem={false}
      storageKey="envsift-theme"
    >
      <TooltipProvider delay={1200} timeout={0}>
        <a
          href="#content"
          className="sr-only focus:not-sr-only focus:fixed focus:top-2 focus:left-2 focus:z-50 focus:border focus:bg-background focus:px-3 focus:py-2 focus:text-sm"
        >
          Skip to content
        </a>
        <AppHeader />
        <div id="content" tabIndex={-1} className="outline-none">
          {children}
        </div>
      </TooltipProvider>
    </ThemeProvider>
  )

  return (
    <html lang="en" suppressHydrationWarning>
      <head>
        <HeadContent />
      </head>
      <body className="min-h-svh bg-background text-foreground antialiased">
        {app}
        <WebMcp />
        <Analytics />
        <Scripts />
      </body>
    </html>
  )
}
