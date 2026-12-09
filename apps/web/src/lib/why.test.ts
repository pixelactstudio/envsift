import { describe, expect, it } from "vite-plus/test"

import { WHY_CAUSES } from "@/data/why-causes"
import { WHY_STACKS } from "@/data/why-stacks"
import type { WhyStack } from "@/data/why-types"
import {
  cleanVariableName,
  diagnose,
  fillPlaceholders,
  isComplete,
  nextQuestion,
  prefixState,
  visibleQuestions,
} from "./why"

describe("why engine", () => {
  it("diagnoses a Next.js client read without NEXT_PUBLIC_", () => {
    const result = diagnose({
      stack: "next",
      variable: "API_URL",
      location: "env-local",
      side: "client",
      when: "dev",
      restarted: "yes",
    })

    expect(result.prefix).toBe("missing")
    expect(result.primary.id).toBe("client-prefix-missing")
    expect(result.primary.title).toBe(
      "Browser code only sees NEXT_PUBLIC_ variables"
    )
    expect(result.primary.fix[0]).toContain("NEXT_PUBLIC_API_URL")
    expect(result.primary.docs.url).toContain("nextjs.org")
    expect(result.others.at(-1)?.id).toBe("generic-typo")
    expect(result.cliCommand).toBe("envsift why API_URL")
    expect(result.stack.loadOrder[0]).toContain("Shell")
  })

  it("explains baked-in public values for production builds", () => {
    const result = diagnose({
      stack: "vite",
      variable: "VITE_API",
      location: "platform",
      side: "client",
      when: "production",
      restarted: "yes",
    })
    expect(result.primary.id).toBe("client-public-inlined-at-build")
    expect(result.others.map(({ id }) => id)).toContain("vite-process-env")
  })

  it("covers Docker, Node, and the fallback checklist", () => {
    const docker = diagnose({
      stack: "docker",
      location: "env",
      side: "server",
      when: "production",
      restarted: "yes",
    })
    expect(docker.primary.id).toBe("docker-env-not-passed")
    expect(docker.others.map(({ id }) => id)).toEqual([
      "docker-recreate",
      "generic-typo",
    ])

    const node = diagnose({
      stack: "node",
      location: "env",
      side: "server",
      when: "dev",
      restarted: "yes",
    })
    expect(node.primary.id).toBe("node-dotenv-not-loaded")
    expect(node.others.map(({ id }) => id)).toEqual([
      "node-import-order",
      "node-cwd",
      "generic-typo",
    ])

    const other = diagnose({
      stack: "other",
      location: "env",
      side: "server",
      when: "dev",
      restarted: "yes",
    })
    expect(other.primary.id).toBe("generic-checklist")
    expect(other.prefix).toBe("not-applicable")
  })

  it("works with partial answers and ignores invalid names", () => {
    const result = diagnose({ stack: "vercel", variable: "not valid!" })
    expect(result.variable).toBe("")
    expect(result.cliCommand).toBe("envsift why YOUR_VAR")
    expect(result.primary.id).toBe("generic-checklist")
    expect(cleanVariableName("  DATABASE_URL ")).toBe("DATABASE_URL")
  })

  it("fills every placeholder for every stack", () => {
    for (const stack of Object.values(WHY_STACKS)) {
      for (const cause of WHY_CAUSES) {
        const text = [cause.title, cause.explanation, ...cause.fix]
          .map((part) => fillPlaceholders(part, stack, "MY_VAR"))
          .join("\n")
        expect(text).not.toMatch(/\{(VAR|PREFIX|PUBLIC_NAME)\}/)
      }
    }
    const ids = WHY_CAUSES.map(({ id }) => id)
    expect(new Set(ids).size).toBe(ids.length)
  })
})

describe("why questions", () => {
  it("asks for the prefix only when the name is unknown and read on the client", () => {
    const ids = (answers: Parameters<typeof visibleQuestions>[0]) =>
      visibleQuestions(answers).map(({ id }) => id)

    expect(ids({})).toEqual(["stack"])
    expect(ids({ stack: "next", side: "client" })).toContain("prefix")
    expect(
      ids({ stack: "next", side: "client", variable: "NEXT_PUBLIC_A" })
    ).not.toContain("prefix")
    expect(ids({ stack: "node", side: "client" })).not.toContain("prefix")
    expect(
      visibleQuestions({ stack: "vite", side: "client" }).at(-1)?.label
    ).toBe("Does the name start with VITE_?")
    expect(prefixState({ stack: "next", prefix: "yes" })).toBe("present")
  })

  it("only offers compose files for Docker", () => {
    const options = (stack: WhyStack) =>
      visibleQuestions({ stack })
        .find(({ id }) => id === "location")
        ?.options.map(({ value }) => value)

    expect(options("docker")).toContain("compose")
    expect(options("next")).not.toContain("compose")
  })

  it("walks the questions in order until complete", () => {
    expect(nextQuestion({})?.id).toBe("stack")
    expect(nextQuestion({ stack: "next" })?.id).toBe("location")
    const answers = {
      stack: "next",
      location: "env",
      side: "server",
      when: "dev",
    } as const
    expect(nextQuestion(answers)?.id).toBe("restarted")
    expect(isComplete(answers)).toBe(false)
    expect(isComplete({ ...answers, restarted: "yes" })).toBe(true)
  })
})
