import type { WhyCause } from "@/data/why-types"

const ENV_FILES = ["env", "env-local", "env-mode"] as const
const BUNDLED = ["next", "vite", "vercel"] as const

/**
 * Known causes, most specific first. The first matching cause becomes the
 * diagnosis; later matches are listed as other things to check.
 */
export const WHY_CAUSES: readonly WhyCause[] = [
  {
    id: "client-prefix-missing",
    title: "Browser code only sees {PREFIX} variables",
    explanation:
      "{VAR} is read in client code, but the bundler only inlines variables whose names start with {PREFIX}. Every other name becomes undefined in the browser so server secrets cannot leak.",
    fix: [
      "If the value is safe for every visitor to see, rename it to {PUBLIC_NAME} in your .env file and in the code that reads it.",
      "Restart the dev server or rebuild: public values are inlined when the bundle is built.",
      "If it is a secret, keep the name and read it in server code (API route, server component, loader), then pass only the result to the client.",
    ],
    condition: { stacks: BUNDLED, sides: ["client"], prefix: "missing" },
  },
  {
    id: "vite-config-loadenv",
    title: "vite.config does not load .env into process.env",
    explanation:
      "Vite reads .env files after it has loaded your config, so process.env.{VAR} is undefined inside vite.config.",
    fix: [
      'Use loadEnv: import { defineConfig, loadEnv } from "vite", then export default defineConfig(({ mode }) => { const env = loadEnv(mode, process.cwd(), ""); ... }).',
      'The third argument "" loads every variable, not only VITE_ ones. Read env.{VAR} from the result.',
    ],
    condition: { stacks: ["vite"], sides: ["config"] },
  },
  {
    id: "docker-env-not-passed",
    title: "The .env next to compose.yaml is not passed into containers",
    explanation:
      "Compose uses that file only to fill ${VAR} placeholders inside compose.yaml. The container gets just what the service lists under environment: or env_file:.",
    fix: [
      "Add env_file: .env to the service, or",
      'list it explicitly: environment: ["{VAR}=${{VAR}}"].',
      "Then run docker compose up -d so the container is recreated.",
    ],
    docs: {
      label: "Compose variable interpolation",
      url: "https://docs.docker.com/compose/how-tos/environment-variables/variable-interpolation/",
    },
    condition: { stacks: ["docker"], locations: ENV_FILES },
  },
  {
    id: "docker-build-time",
    title: "environment: values do not exist during docker build",
    explanation:
      "environment: and env_file: are applied when the container starts. RUN steps in the Dockerfile (npm run build, for example) never see them.",
    fix: [
      "Pass it as a build argument: build: { args: { {VAR}: ${{VAR}} } } in compose.yaml and ARG {VAR} in the Dockerfile before the step that needs it.",
      "Add ENV {VAR}=${{VAR}} after the ARG only if the running app also needs it.",
      "Never bake secrets into image layers; use RUN --mount=type=secret for build-time secrets.",
    ],
    docs: {
      label: "Docker build variables",
      url: "https://docs.docker.com/build/building/variables/",
    },
    condition: { stacks: ["docker"], when: ["build"] },
  },
  {
    id: "client-public-inlined-at-build",
    title: "Public values are baked in at build time",
    explanation:
      "{VAR} is replaced with its value when the client bundle is built. Setting it later on the server or in the container changes nothing in the browser.",
    fix: [
      "Make sure the variable exists in the environment that runs the build (CI, platform build settings, Docker build args).",
      "Rebuild and redeploy after changing it.",
      "For values that must change without a rebuild, fetch them at runtime from a server endpoint instead.",
    ],
    condition: {
      stacks: BUNDLED,
      sides: ["client"],
      prefix: "present",
      when: ["build", "production"],
    },
  },
  {
    id: "vercel-local-dev",
    title: "Dashboard variables do not reach your laptop",
    explanation:
      "Variables set in the Vercel dashboard live on Vercel. Your local dev server only sees files on disk and your shell.",
    fix: [
      "Run vercel env pull .env.local to download Development variables.",
      "Restart the dev server afterwards, or use vercel dev.",
    ],
    docs: {
      label: "vercel env pull",
      url: "https://vercel.com/docs/cli/env",
    },
    condition: { stacks: ["vercel"], locations: ["platform"], when: ["dev"] },
  },
  {
    id: "vercel-redeploy",
    title: "Changes only apply to new deployments",
    explanation:
      "Vercel snapshots variables when a deployment is built. Existing deployments keep the old values, including undefined.",
    fix: [
      "Redeploy (Deployments, then Redeploy) or push a new commit.",
      "Client-side values need a fresh build, so a redeploy from cache is not enough after a rename.",
    ],
    condition: { stacks: ["vercel"], restarted: ["no"] },
  },
  {
    id: "env-file-not-deployed",
    title: ".env files usually do not ship with a deploy",
    explanation:
      ".env and .env.local are normally gitignored, so your host never sees them. It works locally because the file is on your disk.",
    fix: [
      "Add {VAR} to your hosting platform's environment settings (or CI secrets).",
      "Redeploy after adding it.",
      "Keep .env.example up to date so the next deploy does not miss it.",
    ],
    condition: {
      stacks: ["next", "vite", "node", "vercel"],
      locations: ENV_FILES,
      when: ["production"],
    },
  },
  {
    id: "vercel-environment-scope",
    title: "The variable is not enabled for this environment",
    explanation:
      "Each Vercel variable is scoped to Production, Preview and Development, and Preview can be limited to one branch.",
    fix: [
      "Open Settings, Environment Variables and check {VAR} is ticked for the environment you deployed.",
      "Or list them with vercel env ls.",
      "Redeploy after changing the scope.",
    ],
    docs: {
      label: "Vercel environments",
      url: "https://vercel.com/docs/environment-variables#environments",
    },
    condition: { stacks: ["vercel"], locations: ["platform"] },
  },
  {
    id: "node-dotenv-not-loaded",
    title: "Node does not read .env on its own",
    explanation:
      "Plain node never loads .env files. Something has to load them before your code reads process.env.{VAR}.",
    fix: [
      "Node 20.6+: node --env-file=.env app.js (no dependency needed).",
      'Or with dotenv: make import "dotenv/config" the very first import of your entry file.',
      "Or preload it: node -r dotenv/config app.js.",
    ],
    docs: {
      label: "dotenv usage",
      url: "https://github.com/motdotla/dotenv#usage",
    },
    condition: { stacks: ["node"], locations: ENV_FILES },
  },
  {
    id: "restart-needed",
    title: "The process still has the old environment",
    explanation:
      "Environment variables are read when a process starts. A dev server started before you edited the file keeps the old values.",
    fix: [
      "Stop the dev server or process and start it again.",
      "Restart the editor's terminal too if you exported the variable in your shell profile.",
    ],
    condition: {
      stacks: ["next", "vite", "node", "other"],
      restarted: ["no"],
    },
  },
  {
    id: "next-env-local-test",
    title: ".env.local is skipped when NODE_ENV=test",
    explanation:
      "Next.js ignores .env.local in tests so every run gets the same values.",
    fix: [
      "Put test values in .env.test (committed) or .env.test.local.",
      "With Jest, use next/jest or call loadEnvConfig(process.cwd()) from @next/env in a setup file.",
    ],
    docs: {
      label: "Next.js test environment variables",
      url: "https://nextjs.org/docs/app/guides/environment-variables#test-environment-variables",
    },
    condition: { stacks: ["next"], locations: ["env-local"], when: ["test"] },
  },
  {
    id: "test-runner-no-env",
    title: "Your test runner may not load .env files",
    explanation:
      "Jest and Vitest do not populate process.env from .env files by default. Vitest only fills import.meta.env with VITE_ variables.",
    fix: [
      'Load them in a setup file: import "dotenv/config".',
      'Or in vitest.config: test: { env: loadEnv("test", process.cwd(), "") }.',
    ],
    condition: { stacks: ["next", "vite", "node"], when: ["test"] },
  },
  {
    id: "mode-file-mismatch",
    title: "Mode files only load for their mode",
    explanation:
      ".env.development loads for the dev server and .env.production for builds. A value in the other file is invisible to the command you are running.",
    fix: [
      "Put values shared by every mode in .env.",
      "Check the command: next dev and vite use development; next build, next start and vite build use production; vite --mode staging loads .env.staging.",
    ],
    condition: { stacks: ["next", "vite"], locations: ["env-mode"] },
  },
  {
    id: "node-import-order",
    title: "dotenv ran after the code that reads the variable",
    explanation:
      "ESM imports are evaluated before the rest of the file. If config.js reads process.env.{VAR} at import time, calling dotenv.config() below the imports is too late.",
    fix: [
      'Replace dotenv.config() with import "dotenv/config" as the first import.',
      "Or load the file from the command line: node --env-file=.env app.js.",
    ],
    condition: { stacks: ["node"], locations: ENV_FILES },
  },
  {
    id: "node-env-local-not-default",
    title: "dotenv only loads .env by default",
    explanation:
      ".env.local and .env.development are framework conventions. dotenv and --env-file ignore them unless you name them.",
    fix: [
      'dotenv.config({ path: [".env.local", ".env"] }) (the first file that sets a variable wins).',
      "Or node --env-file=.env.local app.js.",
    ],
    condition: { stacks: ["node"], locations: ["env-local", "env-mode"] },
  },
  {
    id: "node-cwd",
    title: ".env is resolved from the current directory",
    explanation:
      "dotenv looks for .env in process.cwd(), not next to your script. Running from another folder (or a monorepo root) silently loads nothing.",
    fix: [
      "Run the command from the folder that contains .env.",
      'Or pass an absolute path: dotenv.config({ path: new URL("../.env", import.meta.url) }).',
    ],
    condition: { stacks: ["node"], locations: ENV_FILES },
  },
  {
    id: "docker-shell-interpolation",
    title: "Shell exports only fill compose placeholders",
    explanation:
      "Compose reads your shell to fill ${VAR} placeholders, but the container only receives variables listed for the service.",
    fix: [
      "List it under environment: as - {VAR} (no value) to pass it through from your shell.",
      "Run docker compose up -d again so the container is recreated.",
    ],
    condition: { stacks: ["docker"], locations: ["shell"] },
  },
  {
    id: "shell-scope",
    title: "Shell variables only reach child processes of that terminal",
    explanation:
      "{VAR}=value without export is not inherited, and another terminal, your IDE or a GUI-launched app never sees it. sudo drops most variables too.",
    fix: [
      "Use export {VAR}=value in the same terminal, then start the app from there.",
      "Check with printenv {VAR} in that terminal.",
      "For something permanent, put it in a .env file instead of your shell profile.",
    ],
    condition: { locations: ["shell"] },
  },
  {
    id: "vite-process-env",
    title: "Use import.meta.env in Vite client code",
    explanation:
      "Vite does not define process.env in the browser. Client code reads variables from import.meta.env.",
    fix: [
      "Read it as import.meta.env.{VAR}.",
      "For TypeScript, declare it in vite-env.d.ts under ImportMetaEnv.",
    ],
    condition: { stacks: ["vite"], sides: ["client"] },
  },
  {
    id: "next-dynamic-access",
    title: "Read it as process.env.{VAR}, literally",
    explanation:
      "Next.js replaces exact process.env.NEXT_PUBLIC_... references at build time. Dynamic lookups like process.env[name], destructuring from process.env, or passing process.env around stay undefined in the browser.",
    fix: [
      "Write process.env.{VAR} in full wherever you read it on the client.",
      "Rebuild after the change.",
    ],
    condition: { stacks: ["next"], sides: ["client"], prefix: "present" },
  },
  {
    id: "docker-recreate",
    title: "docker compose restart keeps the old environment",
    explanation:
      "restart reuses the existing container and its environment. Changes to .env, env_file or environment: only apply to a new container.",
    fix: [
      "Run docker compose up -d (recreates changed services) or add --force-recreate.",
      "Check what the container sees with docker compose exec <service> printenv {VAR}.",
    ],
    condition: { stacks: ["docker"] },
  },
  {
    id: "location-unsure",
    title: "First find out where (and if) it is defined",
    explanation:
      "Most undefined variables are simply not defined where the app looks.",
    fix: [
      'Search your files: grep -rn "{VAR}" .env* *.yml *.yaml',
      "Check the running shell: printenv {VAR}",
      "Run envsift why {VAR} in the project for files, load order and usages in one view.",
    ],
    condition: { locations: ["unsure"] },
  },
  {
    id: "generic-typo",
    title: "Check the exact name",
    explanation:
      "Names are case-sensitive on Linux and macOS. A typo, a stray space before =, or a different spelling in code and file gives you undefined without an error.",
    fix: [
      "Copy the name from the code into the file (or the other way round).",
      "envsift why {VAR} suggests close matches when the name is misspelled.",
    ],
    condition: {},
  },
  {
    id: "generic-checklist",
    title: "Walk the load order",
    explanation:
      "Nothing stands out from your answers, so check each place the value can come from, highest precedence first.",
    fix: [
      "Confirm the file is in the folder the app runs from.",
      "Confirm nothing earlier in the load order sets {VAR} to an empty value.",
      "Restart the process after every change.",
    ],
    condition: {},
  },
]
