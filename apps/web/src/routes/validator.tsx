import { createFileRoute, redirect } from "@tanstack/react-router"

// The validator is part of the score page now; old links keep working.
export const Route = createFileRoute("/validator")({
  beforeLoad: () => {
    throw redirect({ to: "/score", statusCode: 301 })
  },
})
