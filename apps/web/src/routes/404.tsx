import { createFileRoute } from "@tanstack/react-router"

import { NotFoundPage } from "@/components/not-found-page"
import { notFoundHead } from "@/lib/seo"

export const Route = createFileRoute("/404")({
  head: notFoundHead,
  component: NotFoundPage,
  // The browser opens this page as "/$", which has a pendingComponent and so a
  // Suspense boundary. Without the same boundary here React reports a mismatch.
  wrapInSuspense: true,
})
