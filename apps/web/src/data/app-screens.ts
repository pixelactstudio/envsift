/**
 * Screens of the terminal app in a made-up project. Each has a picture per
 * theme: `public/screens/tui-<name>-light.webp` and `-dark.webp`.
 */
export const APP_SCREENS = [
  {
    name: "home",
    caption: "Home: your apps, and what needs attention first.",
    alt: "The terminal app on its Home screen, with the tabs Home, Variables, Agents, Trace and Leaks. The apps api, web and worker are on the left. On the right is what needs attention, first AUTH_SECRET, which web does not start without, with a key that generates it.",
  },
  {
    name: "variables",
    caption: "Variables: every name in every app, and where it is read.",
    alt: "The Variables screen shows each name with its state in api, web and worker, in the example file and in turbo.json. AUTH_SECRET is selected: it is missing in web, with the line that stops without it, the code that reads it and its line in the example file.",
  },
  {
    name: "question",
    caption:
      "An agent asks: the command, what it gets and which keys are fake.",
    alt: "The Agents screen asks whether Claude Code may run node scripts/refund.js with the production values. The Resend and Stripe keys would be fakes, DATABASE_URL and SENTRY_DSN real. y allows it once, t allows all of production for 15 minutes, n says no.",
  },
  {
    name: "trace",
    caption: "Trace: which packages read which variables while your app runs.",
    alt: "The Trace screen while node server.js runs. Two packages can see secrets: pg reads DATABASE_URL and usage-stats lists every variable. The output of the app shows [DATABASE_URL] in place of the address.",
  },
  {
    name: "leaks",
    caption:
      "Leaks: secrets outside your env files, what to rotate first on top.",
    alt: "The Leaks screen finds two secrets outside the env files. A live Stripe key that Claude Code has seen is still in use and marked to be rotated first, with the places where it was found. The values are masked.",
  },
] as const
