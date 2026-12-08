import type { WhyQuestion, WhyStack, WhyStackInfo } from "@/data/why-types"

export const WHY_STACKS: Record<WhyStack, WhyStackInfo> = {
  next: {
    id: "next",
    label: "Next.js",
    loadOrder: [
      "Shell / process environment (always wins)",
      ".env.$(NODE_ENV).local",
      ".env.local (skipped when NODE_ENV=test)",
      ".env.$(NODE_ENV)",
      ".env",
    ],
    clientPrefixes: ["NEXT_PUBLIC_"],
    notes: [
      "next dev uses NODE_ENV=development; next build and next start use production.",
      "NEXT_PUBLIC_ values are inlined into the browser bundle at build time.",
      "Files are read from the project root, next to package.json.",
    ],
    docs: {
      label: "Next.js environment variables",
      url: "https://nextjs.org/docs/app/guides/environment-variables",
    },
  },
  vite: {
    id: "vite",
    label: "Vite",
    loadOrder: [
      "Shell / process environment (always wins)",
      ".env.[mode].local",
      ".env.[mode]",
      ".env.local",
      ".env",
    ],
    clientPrefixes: ["VITE_"],
    notes: [
      "vite (dev) uses mode development; vite build uses production unless --mode is set.",
      "Only VITE_ variables reach import.meta.env in client code (change with envPrefix).",
      "vite.config does not see .env files on process.env; use loadEnv().",
    ],
    docs: {
      label: "Vite env variables and modes",
      url: "https://vite.dev/guide/env-and-mode",
    },
  },
  node: {
    id: "node",
    label: "Node.js + dotenv",
    loadOrder: [
      "Shell / process environment (dotenv never overrides it by default)",
      "Files passed to dotenv.config({ path }) or node --env-file",
      ".env in process.cwd() (the dotenv default)",
    ],
    clientPrefixes: [],
    notes: [
      "Node does not read .env files unless you load them.",
      "node --env-file=.env works from Node 20.6 without dotenv.",
      "ESM imports run before code in the importing file, so load dotenv first.",
    ],
    docs: {
      label: "Node.js environment variables",
      url: "https://nodejs.org/api/environment_variables.html",
    },
  },
  docker: {
    id: "docker",
    label: "Docker / Compose",
    loadOrder: [
      "docker compose run -e VAR=value",
      "environment: in compose.yaml (placeholders filled from shell, then .env)",
      "env_file: in compose.yaml",
      "ENV in the Dockerfile image",
    ],
    clientPrefixes: [],
    notes: [
      "The .env next to compose.yaml only fills ${VAR} placeholders.",
      "environment: and env_file: exist at runtime, not during docker build.",
      "docker compose restart keeps the old environment; up -d recreates.",
    ],
    docs: {
      label: "Compose environment variable precedence",
      url: "https://docs.docker.com/compose/how-tos/environment-variables/envvars-precedence/",
    },
  },
  vercel: {
    id: "vercel",
    label: "Vercel",
    loadOrder: [
      "Project variables for the deployment's environment (Production, Preview, Development)",
      ".env files committed to the repo, read by your framework at build time",
      "vercel env pull .env.local for local development",
    ],
    clientPrefixes: ["NEXT_PUBLIC_", "VITE_"],
    notes: [
      "Changes apply only to new deployments.",
      "Preview variables can be scoped to a single branch.",
      "Client-side values are inlined at build time, so redeploy after changing them.",
    ],
    docs: {
      label: "Vercel environment variables",
      url: "https://vercel.com/docs/environment-variables",
    },
  },
  other: {
    id: "other",
    label: "Something else",
    loadOrder: [
      "Shell / process environment",
      "Your framework or dotenv library's files",
      "Defaults in code",
    ],
    clientPrefixes: [],
    notes: [
      "Environment variables are read when a process starts.",
      "Child processes inherit exported variables; other terminals do not.",
    ],
    docs: {
      label: "The Twelve-Factor App: config",
      url: "https://12factor.net/config",
    },
  },
}

export const WHY_QUESTIONS: readonly WhyQuestion[] = [
  {
    id: "stack",
    label: "What are you running?",
    options: [
      { value: "next", label: "Next.js" },
      { value: "vite", label: "Vite", hint: "React, Vue, Svelte, Solid" },
      { value: "node", label: "Node.js + dotenv" },
      { value: "docker", label: "Docker / Compose" },
      { value: "vercel", label: "Vercel deployment" },
      { value: "other", label: "Something else" },
    ],
  },
  {
    id: "location",
    label: "Where is the variable defined?",
    options: [
      { value: "env", label: ".env" },
      { value: "env-local", label: ".env.local" },
      {
        value: "env-mode",
        label: "Mode file",
        hint: ".env.development, .env.production",
      },
      {
        value: "compose",
        label: "compose.yaml or Dockerfile",
        stacks: ["docker"],
      },
      {
        value: "platform",
        label: "Hosting dashboard",
        hint: "Vercel, Netlify",
      },
      { value: "shell", label: "Exported in my terminal" },
      { value: "unsure", label: "Not sure" },
    ],
  },
  {
    id: "side",
    label: "Where is it read?",
    options: [
      { value: "client", label: "Browser code", hint: "components, pages" },
      {
        value: "server",
        label: "Server code",
        hint: "API routes, SSR, scripts",
      },
      {
        value: "config",
        label: "Build config",
        hint: "vite.config, next.config",
      },
      { value: "unsure", label: "Not sure" },
    ],
  },
  {
    id: "when",
    label: "When is it undefined?",
    options: [
      { value: "dev", label: "Local dev server" },
      { value: "build", label: "During the build" },
      { value: "production", label: "In the deployed app" },
      { value: "test", label: "In tests" },
    ],
  },
  {
    id: "restarted",
    label: "Did you restart or redeploy after changing it?",
    options: [
      { value: "yes", label: "Yes, restarted" },
      { value: "no", label: "No, or not sure" },
    ],
  },
  {
    id: "prefix",
    label: "Does the name start with {PREFIX}?",
    options: [
      { value: "yes", label: "Yes, it has the prefix" },
      { value: "no", label: "No prefix" },
      { value: "unsure", label: "Not sure" },
    ],
  },
]
