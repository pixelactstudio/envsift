import { createFileRoute, notFound } from "@tanstack/react-router"

import { NotFoundPage } from "@/components/not-found-page"
import { notFoundHead } from "@/lib/seo"

export const Route = createFileRoute("/$")({
  // The splitter takes the import of a split component out of this file, but
  // pendingComponent stays here and needs it.
  codeSplitGroupings: [],
  head: notFoundHead,
  loader: () => {
    throw notFound()
  },
  component: NotFoundPage,
  notFoundComponent: NotFoundPage,
  pendingComponent: NotFoundPage,
})
