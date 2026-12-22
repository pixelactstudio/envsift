import { createFileRoute, redirect } from "@tanstack/react-router"

// The handover page was removed. Old bookmarks land on send, and links made
// with it still open on /o.
export const Route = createFileRoute("/handover")({
  beforeLoad: () => {
    throw redirect({ to: "/send", statusCode: 301 })
  },
})
