// @vitest-environment jsdom

import { createElement, useEffect } from "react"
import { act, render, waitFor } from "@testing-library/react"
import { afterEach, beforeEach, expect, it, vi } from "vite-plus/test"

const state = vi.hoisted(() => ({ imports: 0 }))
const posthog = vi.hoisted(() => ({
  init: vi.fn(),
  capture: vi.fn(),
}))

vi.mock("posthog-js", () => {
  state.imports += 1
  return { default: posthog }
})

beforeEach(() => {
  vi.resetModules()
  vi.stubEnv("VITE_POSTHOG_KEY", "phc_test")
  state.imports = 0
  posthog.init.mockClear()
  posthog.capture.mockClear()
})

afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllEnvs()
})

it("initializes cookieless analytics and permits privacy-safe events", async () => {
  const {
    Analytics,
    fileCountBucket,
    POSTHOG_OPTIONS,
    useAnalytics,
    variableCountBucket,
  } = await import("./analytics")

  function Capture() {
    const track = useAnalytics()
    useEffect(() => {
      track("input added", {
        tool: "compare",
        source: "drop",
        file_count: fileCountBucket(4),
      })
    }, [track])
    return null
  }

  render(createElement(Analytics))
  render(createElement(Capture))

  await waitFor(() =>
    expect(posthog.capture).toHaveBeenCalledWith("input added", {
      tool: "compare",
      source: "drop",
      file_count: "3+",
    })
  )
  expect(posthog.init).toHaveBeenCalledOnce()
  expect(variableCountBucket(77)).toBe("51-100")

  const config = POSTHOG_OPTIONS as Record<string, unknown>
  expect(config).toMatchObject({
    cookieless_mode: "always",
    disable_capture_url_hashes: true,
    person_profiles: "never",
    capture_pageview: "history_change",
    capture_pageleave: true,
    capture_exceptions: false,
    capture_heatmaps: true,
    disable_session_recording: true,
    disable_surveys: true,
    mask_all_text: true,
    respect_dnt: true,
  })
  expect(config).not.toHaveProperty("persistence")
  expect(config).not.toHaveProperty("property_denylist")
  expect(config).not.toHaveProperty("opt_out_persistence_by_default")
})

it("keeps only privacy-safe manual, route, and navigation properties", async () => {
  const { POSTHOG_OPTIONS } = await import("./analytics")
  const beforeSend = (POSTHOG_OPTIONS as Record<string, unknown>)
    .before_send as (event: {
    event: string
    properties: Record<string, unknown>
  }) => { event: string; properties: Record<string, unknown> } | null

  expect(
    beforeSend({
      event: "tool completed",
      properties: {
        token: "phc_test",
        distinct_id: "anonymous-user",
        $cookieless_mode: true,
        tool: "format",
        variable_count: "2-10",
        result: "success",
        $session_id: "session-id",
        $current_url:
          "https://envsift.damnlabs.com/format?secret=value#toolbar",
        $pathname: "/format?secret=value",
        $browser: "Chrome",
        editor_state: "SECRET=value",
        $raw_user_agent: "test-user-agent",
        $process_person_profile: false,
        $referrer: "$direct",
        $timezone: "Europe/Berlin",
      },
    })
  ).toEqual({
    event: "tool completed",
    properties: {
      token: "phc_test",
      distinct_id: "anonymous-user",
      $cookieless_mode: true,
      // PostHog drops cookieless events that arrive without it.
      $raw_user_agent: "test-user-agent",
      // Without it PostHog creates a person profile.
      $process_person_profile: false,
      $referrer: "$direct",
      $session_id: "session-id",
      $current_url: "https://envsift.damnlabs.com/format",
      $pathname: "/format",
      $browser: "Chrome",
      $geoip_disable: true,
      tool: "format",
      variable_count: "2-10",
      result: "success",
      route: "/format",
      page_kind: "tool",
    },
  })

  expect(
    beforeSend({
      event: "$autocapture",
      properties: {
        token: "phc_test",
        distinct_id: "anonymous-user",
        $cookieless_mode: true,
        action: "navigate",
        destination: "/compare",
        location: "home_tool_grid",
        tool: "compare",
        $elements: [{ text: "potentially sensitive" }],
        $pathname: "/",
      },
    })
  ).toEqual({
    event: "$autocapture",
    properties: {
      token: "phc_test",
      distinct_id: "anonymous-user",
      $cookieless_mode: true,
      $pathname: "/",
      $geoip_disable: true,
      action: "navigate",
      destination: "/compare",
      location: "home_tool_grid",
      tool: "compare",
      route: "/",
      page_kind: "home",
    },
  })
})

it("does not load analytics without a project key", async () => {
  vi.stubEnv("VITE_POSTHOG_KEY", "")
  vi.resetModules()
  const { Analytics, useAnalytics } = await import("./analytics")

  function Capture() {
    const track = useAnalytics()
    useEffect(() => track("tool opened", { tool: "inspect" }), [track])
    return null
  }

  render(createElement(Analytics))
  render(createElement(Capture))
  await vi.dynamicImportSettled()

  expect(state.imports).toBe(0)
  expect(posthog.init).not.toHaveBeenCalled()
  expect(posthog.capture).not.toHaveBeenCalled()
})

it("completes an operation without sending its editor state", async () => {
  vi.useFakeTimers()
  const { useToolCompletion } = await import("./analytics")

  function Completion() {
    useToolCompletion({
      tool: "format",
      operation: "SECRET_KEY=sensitive-value",
      active: true,
      variableCount: 12,
    })
    return null
  }

  render(createElement(Completion))
  await act(async () => {
    vi.advanceTimersByTime(800)
    await vi.dynamicImportSettled()
  })

  expect(posthog.capture).toHaveBeenCalledWith("tool completed", {
    tool: "format",
    variable_count: "11-50",
    result: "success",
  })
  expect(JSON.stringify(posthog.capture.mock.calls)).not.toContain(
    "sensitive-value"
  )
})

it("retries after the analytics chunk fails to load", async () => {
  let imports = 0
  vi.doMock("posthog-js", () => {
    imports += 1
    if (imports === 1) throw new Error("temporary chunk failure")
    return { default: posthog }
  })

  const { Analytics, useAnalytics } = await import("./analytics")
  render(createElement(Analytics))
  await vi.dynamicImportSettled()

  function Capture() {
    const track = useAnalytics()
    useEffect(() => track("tool opened", { tool: "compare" }), [track])
    return null
  }

  render(createElement(Capture))
  await waitFor(() =>
    expect(posthog.capture).toHaveBeenCalledWith("tool opened", {
      tool: "compare",
    })
  )
  expect(imports).toBe(2)
})

const SITE = "https://envsift.damnlabs.com"
const PAYLOAD = "payload-marker"
const POINT = { x: 1, y: 2, target_fixed: false, type: "click" }

type Sent = {
  event: string
  properties: Record<string, unknown>
  $set?: unknown
  $set_once?: unknown
}

/** PostHog's own events for a page, as posthog-js 1.404.0 builds them. */
function automaticEvents(address: string): Sent[] {
  const path = address.slice(SITE.length)
  const base = {
    token: "phc_test",
    distinct_id: "$posthog_cookieless",
    $cookieless_mode: true,
    $process_person_profile: false,
    $raw_user_agent: "test-user-agent",
    $current_url: address,
    $host: "envsift.damnlabs.com",
    $pathname: new URL(address).pathname,
    $referrer: address,
    $referring_domain: "envsift.damnlabs.com",
    $viewport_width: 1280,
    $viewport_height: 800,
    // Fields that hold, or could hold, the address.
    $session_entry_url: address,
    $session_entry_referrer: address,
    $initial_current_url: address,
    $geoip_city_name: PAYLOAD,
    title: address,
    utm_source: PAYLOAD,
    ph_keyword: PAYLOAD,
    added_by_a_later_version: address,
  }
  const person = { $initial_current_url: address, $initial_referrer: address }
  const vital = (name: string) => ({
    name,
    value: 1.5,
    delta: 1.5,
    rating: "good",
    id: "v4-1",
    navigationType: "navigate",
    timestamp: 1,
    $current_url: address,
    entries: [{ name: address, url: address }],
    attribution: { url: address },
  })

  return [
    {
      event: "$pageview",
      properties: {
        ...base,
        $prev_pageview_pathname: path,
        $prev_pageview_max_scroll: 100,
      },
      $set_once: person,
    },
    {
      event: "$pageleave",
      properties: { ...base, $prev_pageview_pathname: path },
      $set: person,
    },
    {
      event: "$web_vitals",
      properties: {
        ...base,
        $web_vitals_LCP_event: vital("LCP"),
        $web_vitals_LCP_value: 1.5,
        $web_vitals_CLS_event: vital("CLS"),
        $web_vitals_CLS_value: 1.5,
      },
    },
    {
      event: "$$heatmap",
      properties: {
        ...base,
        $heatmap_data: {
          [address]: [{ ...POINT, href: address }],
          [`${address}-again`]: [POINT],
        },
      },
    },
  ]
}

async function send(events: Sent[]) {
  const { POSTHOG_OPTIONS } = await import("./analytics")
  const beforeSend = (POSTHOG_OPTIONS as Record<string, unknown>)
    .before_send as (event: Sent) => Sent | null
  return events.map((event) => beforeSend(event))
}

it.each([
  `${SITE}/o#v1.${PAYLOAD}`,
  `${SITE}/report#data=${PAYLOAD}`,
  `${SITE}/request#r1.${PAYLOAD}`,
  `${SITE}/format?env=${PAYLOAD}`,
])("sends nothing after the path of %s", async (address) => {
  const sent = await send(automaticEvents(address))

  expect(sent).not.toContain(null)
  expect(JSON.stringify(sent)).not.toContain(PAYLOAD)
})

it("keeps what page, speed and heatmap reports read", async () => {
  const [pageview, , vitals, heatmap] = await send(
    automaticEvents(`${SITE}/o#v1.${PAYLOAD}`)
  )

  expect(pageview?.properties).toMatchObject({
    $current_url: `${SITE}/o`,
    $referrer: `${SITE}/o`,
    $process_person_profile: false,
    $prev_pageview_pathname: "/o",
    $prev_pageview_max_scroll: 100,
    $viewport_width: 1280,
    route: "/o",
    tool: "open",
  })
  expect(vitals?.properties.$web_vitals_LCP_value).toBe(1.5)
  expect(vitals?.properties.$web_vitals_LCP_event).toEqual({
    name: "LCP",
    value: 1.5,
    delta: 1.5,
    rating: "good",
    id: "v4-1",
    navigationType: "navigate",
    timestamp: 1,
    $current_url: `${SITE}/o`,
  })
  // Both addresses are the same page, so their points are filed together.
  expect(heatmap?.properties.$heatmap_data).toEqual({
    [`${SITE}/o`]: [POINT, POINT],
  })
})
