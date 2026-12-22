import { useCallback, useEffect } from "react"
import type { PostHog, PostHogConfig } from "posthog-js"

import type { WhyCauseId, WhySide, WhyStack, WhyWhen } from "@/lib/why"

export type ToolName =
  | "compare"
  | "example"
  | "inspect"
  | "merge"
  | "format"
  | "convert"
  | "score"
  | "why"
  | "send"
  | "open"
  | "request"
export type ToolErrorCode =
  | "invalid_input"
  | "file_read_failed"
  | "copy_failed"
  | "lookup_failed"
  | "encrypt_failed"
  | "decrypt_failed"
  | "invalid_link"
type CountBucket = "0" | "1" | "2" | "3+"
/** Tools with analytics events: the text tools plus pages like /report. */
export type TrackedTool = ToolName | "report"
export type InstallMethodId = "curl" | "powershell" | "npm" | "cargo"
export type WebMcpToolName =
  | "compare_env_files"
  | "validate_env_file"
  | "format_env_file"
  | "generate_env_example"
  | "merge_env_files"
  | "convert_env_file"
  | "score_env_file"
  | "explain_env_var"

type AnalyticsEvents = {
  "tool opened": { tool: TrackedTool }
  "input added": {
    tool: TrackedTool
    source: "paste" | "file" | "drop"
    file_count: "1" | "2" | "3+"
  }
  "tool completed": {
    tool: TrackedTool
    variable_count: "0" | "1" | "2-10" | "11-50" | "51-100" | "101+"
    result: "success" | "failure"
  }
  "output copied": { tool: TrackedTool }
  "output downloaded": { tool: TrackedTool }
  "tool error": { tool: TrackedTool; error_code: ToolErrorCode }
  "webmcp tool called": {
    tool: WebMcpToolName
    result: "success" | "failure"
    input_size: "empty" | "small" | "medium" | "large"
  }
  "recipient added": {
    tool: ToolName
    result: "found" | "no_keys" | "not_found" | "failure"
    key_count: CountBucket
  }
  "payload encrypted": {
    tool: ToolName
    recipient_count: CountBucket
    variable_count: "0" | "1" | "2-10" | "11-50" | "51-100" | "101+"
  }
  "payload opened": {
    tool: ToolName
    result: "success" | "failure"
    key_type: "ssh-ed25519" | "ssh-rsa" | "age"
    signature: "valid" | "invalid" | "unsigned"
  }
  "request created": {
    tool: ToolName
    variable_count: "0" | "1" | "2-10" | "11-50" | "51-100" | "101+"
  }
  "install command copied": { method: InstallMethodId }
  "score computed": {
    grade: "A" | "B" | "C" | "D" | "F"
    variable_count: "0" | "1" | "2-10" | "11-50" | "51-100" | "101+"
    has_example: "yes" | "no"
  }
  "score shared": { method: "download" | "clipboard_image" | "badge" }
  "why diagnosed": {
    stack: WhyStack
    diagnosis: WhyCauseId
    side: WhySide
    when: WhyWhen
  }
}

const EVENT_PROPERTIES: {
  [TEvent in keyof AnalyticsEvents]: readonly (keyof AnalyticsEvents[TEvent])[]
} = {
  "tool opened": ["tool"],
  "input added": ["tool", "source", "file_count"],
  "tool completed": ["tool", "variable_count", "result"],
  "output copied": ["tool"],
  "output downloaded": ["tool"],
  "tool error": ["tool", "error_code"],
  "webmcp tool called": ["tool", "result", "input_size"],
  "recipient added": ["tool", "result", "key_count"],
  "payload encrypted": ["tool", "recipient_count", "variable_count"],
  "payload opened": ["tool", "result", "key_type", "signature"],
  "request created": ["tool", "variable_count"],
  "install command copied": ["method"],
  "score computed": ["grade", "variable_count", "has_example"],
  "score shared": ["method"],
  "why diagnosed": ["stack", "diagnosis", "side", "when"],
}
// Cookieless mode needs the user agent: PostHog hashes it with the IP and a
// daily salt into the visitor id, then drops it. Events without it are dropped.
// An event without `$process_person_profile: false` gets a person profile.
// `$timezone` stays out of every event: it picks the daily salt, so events with
// and without it could count one visitor twice.
const REQUIRED_POSTHOG_PROPERTIES = [
  "token",
  "distinct_id",
  "$cookieless_mode",
  "$raw_user_agent",
  "$process_person_profile",
] as const
const SAFE_CONTEXT_PROPERTIES = [
  "$session_id",
  "$window_id",
  "$pageview_id",
  "$current_url",
  "$pathname",
  "$host",
  "$browser",
  "$browser_version",
  "$os",
  "$os_version",
  "$device_type",
  "$viewport_width",
  "$viewport_height",
  "$screen_width",
  "$screen_height",
  "$browser_language_prefix",
  "$referrer",
  "$referring_domain",
  "$lib",
  "$lib_version",
  "$geoip_disable",
] as const
const AUTOCAPTURE_PROPERTIES = [
  "action",
  "destination",
  "location",
  "tool",
] as const
// What page stats and scroll depth read about the page that was left.
const PREVIOUS_PAGE_PROPERTIES = [
  "$prev_pageview_id",
  "$prev_pageview_pathname",
  "$prev_pageview_duration",
  "$prev_pageview_last_scroll",
  "$prev_pageview_last_scroll_percentage",
  "$prev_pageview_max_scroll",
  "$prev_pageview_max_scroll_percentage",
  "$prev_pageview_last_content",
  "$prev_pageview_last_content_percentage",
  "$prev_pageview_max_content",
  "$prev_pageview_max_content_percentage",
] as const
const WEB_VITALS = ["CLS", "FCP", "INP", "LCP"]
const WEB_VITAL_EVENTS = WEB_VITALS.map((name) => `$web_vitals_${name}_event`)
// PostHog's own events get a list too, so a new posthog-js version cannot add a
// field with a full address.
const AUTOMATIC_PROPERTIES = new Map<string, readonly string[]>([
  ["$pageview", PREVIOUS_PAGE_PROPERTIES],
  ["$pageleave", PREVIOUS_PAGE_PROPERTIES],
  [
    "$web_vitals",
    [
      ...WEB_VITAL_EVENTS,
      ...WEB_VITALS.map((name) => `$web_vitals_${name}_value`),
    ],
  ],
  ["$$heatmap", ["$heatmap_data"]],
])
// The rest of a web vital is the browser's performance entries, which hold the
// addresses of the page and of what it loaded.
const WEB_VITAL_FIELDS = [
  "name",
  "value",
  "delta",
  "rating",
  "id",
  "navigationType",
  "timestamp",
] as const
const HEATMAP_POINT_FIELDS = ["x", "y", "target_fixed", "type"] as const

export const POSTHOG_API_KEY = import.meta.env.VITE_POSTHOG_KEY
type PageKind =
  | "tool"
  | "home"
  | "guides"
  | "guide"
  | "privacy"
  | "cli"
  | "other"

const TOOL_BY_PATH: Partial<Record<string, TrackedTool>> = {
  "/compare": "compare",
  "/example": "example",
  "/validator": "inspect",
  "/merge": "merge",
  "/format": "format",
  "/convert": "convert",
  "/send": "send",
  "/o": "open",
  "/request": "request",
  "/report": "report",
  "/score": "score",
  "/why": "why",
}
const PAGE_KIND_BY_PATH: Partial<Record<string, PageKind>> = {
  "/": "home",
  "/guides": "guides",
  "/privacy": "privacy",
  "/cli": "cli",
}

function pick(source: unknown, keys: readonly string[]) {
  const record = Object(source) as Record<string, unknown>
  return Object.fromEntries(
    keys
      .filter((key) => record[key] !== undefined)
      .map((key) => [key, record[key]])
  )
}

/** Origin and path of a web address: no query string and no `#`. */
function cleanUrl(value: unknown) {
  if (typeof value !== "string") return undefined
  try {
    const url = new URL(value, "https://envsift.damnlabs.com")
    // The "path" of a data: or blob: address is its content.
    if (url.protocol !== "https:" && url.protocol !== "http:") return undefined
    return `${url.origin}${url.pathname}`
  } catch {
    return undefined
  }
}

function cleanPath(value: unknown) {
  return typeof value === "string" ? value.split(/[?#]/, 1)[0] : undefined
}

function cleanWebVital(metric: unknown) {
  if (!metric) return undefined
  const { $current_url } = metric as { $current_url?: unknown }
  return {
    ...pick(metric, WEB_VITAL_FIELDS),
    $current_url: cleanUrl($current_url),
  }
}

/** Heatmap points are filed under the full address of their page. */
function cleanHeatmap(data: unknown) {
  const pages: Record<string, unknown[]> = {}
  for (const [address, points] of Object.entries(Object(data))) {
    const url = cleanUrl(address)
    if (!url || !Array.isArray(points)) continue
    pages[url] = [
      ...(pages[url] ?? []),
      ...points.map((point) => pick(point, HEATMAP_POINT_FIELDS)),
    ]
  }
  return pages
}

function pageContext(pathname: string) {
  const tool = TOOL_BY_PATH[pathname]
  let page_kind = PAGE_KIND_BY_PATH[pathname] ?? "other"
  if (tool) page_kind = "tool"
  else if (pathname.startsWith("/guides/")) page_kind = "guide"

  return { route: pathname, page_kind, ...(tool ? { tool } : {}) }
}

export const POSTHOG_OPTIONS = {
  api_host: import.meta.env.VITE_POSTHOG_HOST || "https://us.i.posthog.com",
  defaults: "2026-05-30",
  autocapture: {
    dom_event_allowlist: ["click"],
    element_allowlist: ["a", "button"],
    css_selector_allowlist: ["[data-ph-capture]"],
    element_attribute_ignorelist: [
      "href",
      "class",
      "style",
      "title",
      "aria-label",
    ],
    capture_copied_text: false,
  },
  capture_pageview: "history_change",
  capture_pageleave: true,
  capture_dead_clicks: false,
  capture_exceptions: false,
  capture_heatmaps: true,
  capture_performance: true,
  disable_session_recording: true,
  disable_surveys: true,
  advanced_disable_flags: true,
  rageclick: false,
  person_profiles: "never",
  cookieless_mode: "always",
  // `before_send` is the guarantee; this has the library drop `#` as well.
  disable_capture_url_hashes: true,
  mask_all_text: true,
  respect_dnt: true,
  before_send: (event) => {
    if (!event) return null

    const eventName = event.event as keyof AnalyticsEvents
    const eventProperties =
      AUTOMATIC_PROPERTIES.get(event.event) ??
      (Object.hasOwn(EVENT_PROPERTIES, eventName)
        ? EVENT_PROPERTIES[eventName]
        : event.event === "$autocapture"
          ? AUTOCAPTURE_PROPERTIES
          : undefined)
    if (!eventProperties) return null

    const raw = event.properties
    const currentUrl = cleanUrl(raw.$current_url)
    const pathname =
      cleanPath(raw.$pathname) ??
      (currentUrl ? new URL(currentUrl).pathname : "/")
    const properties: Record<string, unknown> = {
      ...raw,
      $geoip_disable: true,
      $current_url: currentUrl,
      // PostHog's word for "no referrer".
      $referrer:
        raw.$referrer === "$direct" ? "$direct" : cleanUrl(raw.$referrer),
      $pathname: pathname,
      $prev_pageview_pathname: cleanPath(raw.$prev_pageview_pathname),
      $heatmap_data: cleanHeatmap(raw.$heatmap_data),
    }
    for (const key of WEB_VITAL_EVENTS) {
      properties[key] = cleanWebVital(properties[key])
    }

    return {
      ...event,
      // Person properties would carry the first address of the visit.
      $set: undefined,
      $set_once: undefined,
      properties: {
        ...pick(properties, [
          ...REQUIRED_POSTHOG_PROPERTIES,
          ...SAFE_CONTEXT_PROPERTIES,
          ...eventProperties,
        ]),
        ...pageContext(pathname),
      },
    }
  },
} satisfies Partial<PostHogConfig>

let posthogPromise: Promise<PostHog | undefined> | undefined

function getPostHog() {
  if (!POSTHOG_API_KEY) return

  posthogPromise ??= import("posthog-js")
    .then(({ default: posthog }) => {
      posthog.init(POSTHOG_API_KEY, POSTHOG_OPTIONS)
      return posthog
    })
    .catch(() => {
      posthogPromise = undefined
      return undefined
    })
  return posthogPromise
}

function withPostHog(callback: (posthog: PostHog) => void) {
  void getPostHog()?.then((posthog) => {
    if (posthog) callback(posthog)
  })
}

export function Analytics() {
  useEffect(() => {
    void getPostHog()
  }, [])

  return null
}

export function useAnalytics() {
  return useCallback(
    <TEvent extends keyof AnalyticsEvents>(
      event: TEvent,
      properties: AnalyticsEvents[TEvent]
    ) => {
      withPostHog((posthog) => posthog.capture(event, properties))
    },
    []
  )
}

export function countBucket(count: number): CountBucket {
  if (count <= 0) return "0"
  if (count === 1) return "1"
  return count === 2 ? "2" : "3+"
}

export function fileCountBucket(count: number): "1" | "2" | "3+" {
  return count <= 1 ? "1" : count === 2 ? "2" : "3+"
}

export function variableCountBucket(
  count: number
): "0" | "1" | "2-10" | "11-50" | "51-100" | "101+" {
  if (count <= 0) return "0"
  if (count === 1) return "1"
  if (count <= 10) return "2-10"
  if (count <= 50) return "11-50"
  if (count <= 100) return "51-100"
  return "101+"
}

export function contentSizeBucket(
  length: number
): "empty" | "small" | "medium" | "large" {
  if (length <= 0) return "empty"
  if (length <= 1_000) return "small"
  if (length <= 10_000) return "medium"
  return "large"
}

export function useToolCompletion({
  tool,
  operation,
  active,
  variableCount,
  errorCode,
}: {
  tool: ToolName
  operation: string
  active: boolean
  variableCount: number
  errorCode?: ToolErrorCode
}) {
  const track = useAnalytics()

  useEffect(() => {
    if (!active) return

    const timeout = window.setTimeout(() => {
      track("tool completed", {
        tool,
        variable_count: variableCountBucket(variableCount),
        result: errorCode ? "failure" : "success",
      })
      if (errorCode) track("tool error", { tool, error_code: errorCode })
    }, 800)

    return () => window.clearTimeout(timeout)
  }, [active, errorCode, operation, tool, track, variableCount])
}
