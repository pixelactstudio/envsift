export type WhyStack = "next" | "vite" | "node" | "docker" | "vercel" | "other"
export type WhyLocation =
  | "env"
  | "env-local"
  | "env-mode"
  | "compose"
  | "platform"
  | "shell"
  | "unsure"
export type WhySide = "client" | "server" | "config" | "unsure"
export type WhyWhen = "dev" | "build" | "production" | "test"
export type WhyRestarted = "yes" | "no"
export type WhyPrefixAnswer = "yes" | "no" | "unsure"
/** Whether the variable name carries the stack's client prefix. */
export type WhyPrefixState =
  | "present"
  | "missing"
  | "unknown"
  | "not-applicable"

export type WhyAnswers = {
  stack?: WhyStack
  /** Optional variable name. Used locally to tailor the answer; never sent anywhere. */
  variable?: string
  location?: WhyLocation
  side?: WhySide
  when?: WhyWhen
  restarted?: WhyRestarted
  prefix?: WhyPrefixAnswer
}

export type WhyCauseId =
  | "client-prefix-missing"
  | "vite-config-loadenv"
  | "docker-env-not-passed"
  | "docker-build-time"
  | "client-public-inlined-at-build"
  | "vercel-local-dev"
  | "vercel-redeploy"
  | "env-file-not-deployed"
  | "vercel-environment-scope"
  | "node-dotenv-not-loaded"
  | "restart-needed"
  | "next-env-local-test"
  | "test-runner-no-env"
  | "mode-file-mismatch"
  | "node-import-order"
  | "node-env-local-not-default"
  | "node-cwd"
  | "docker-shell-interpolation"
  | "shell-scope"
  | "vite-process-env"
  | "next-dynamic-access"
  | "docker-recreate"
  | "location-unsure"
  | "generic-typo"
  | "generic-checklist"

/** Every listed key must match the answers for a cause to apply. */
export type WhyCondition = {
  stacks?: readonly WhyStack[]
  locations?: readonly WhyLocation[]
  sides?: readonly WhySide[]
  when?: readonly WhyWhen[]
  restarted?: readonly WhyRestarted[]
  prefix?: "present" | "missing"
}

export type WhyLink = { label: string; url: string }

/**
 * Cause text may use `{VAR}` (the variable name or YOUR_VAR), `{PREFIX}`
 * (the stack's client prefixes) and `{PUBLIC_NAME}` (the name with the
 * first client prefix added).
 */
export type WhyCause = {
  id: WhyCauseId
  title: string
  explanation: string
  fix: readonly string[]
  docs?: WhyLink
  condition: WhyCondition
}

export type WhyStackInfo = {
  id: WhyStack
  label: string
  /** Highest precedence first. */
  loadOrder: readonly string[]
  clientPrefixes: readonly string[]
  notes: readonly string[]
  docs: WhyLink
}

export type WhyQuestionId =
  | "stack"
  | "location"
  | "side"
  | "when"
  | "restarted"
  | "prefix"

export type WhyOption = {
  value: string
  label: string
  hint?: string
  /** Only offer this option for these stacks. */
  stacks?: readonly WhyStack[]
}

export type WhyQuestion = {
  id: WhyQuestionId
  label: string
  options: readonly WhyOption[]
}
