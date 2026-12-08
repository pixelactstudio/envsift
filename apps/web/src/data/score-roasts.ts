import type { ScoreBand } from "@envsift/core"

/** One light line per score band. About the file, never the person. */
export const SCORE_ROASTS: Record<ScoreBand, readonly string[]> = {
  spotless: [
    "This .env is so clean it squeaks. Frame it.",
    "Not a single finding. Your future self sends thanks.",
    "Immaculate. Even the linter is a little jealous.",
  ],
  tidy: [
    "Nearly spotless. A couple of crumbs on the counter.",
    "Tidy enough to show your tech lead without warning.",
    "Solid file. A quick sweep and it is perfect.",
  ],
  decent: [
    "Decent. Like a desk with one coffee mug too many.",
    "Works on your machine, and mostly on others too.",
    "Respectable. A few sticky notes still need peeling off.",
  ],
  messy: [
    "This file has seen some late-night deploys.",
    "A bit like a junk drawer: everything is in there somewhere.",
    "It runs, but the next teammate will have questions.",
  ],
  risky: [
    "This .env lives dangerously. Time for a gentle intervention.",
    "Some of these values are one screenshot away from a bad day.",
    "Your secrets are holding a party and everyone is invited.",
  ],
  "on-fire": [
    "This file is fine. Everything is fine. (Pour water on it.)",
    "Achievement unlocked: every category at once.",
    "Good news: the only way from here is up.",
  ],
}

export const SCORE_BAND_LABELS: Record<ScoreBand, string> = {
  spotless: "Spotless",
  tidy: "Tidy",
  decent: "Decent",
  messy: "Messy",
  risky: "Risky",
  "on-fire": "On fire",
}
