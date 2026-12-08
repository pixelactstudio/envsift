import { ENV_KEY_PATTERN } from "@envsift/core"
import { WHY_CAUSES } from "@/data/why-causes"
import { WHY_QUESTIONS, WHY_STACKS } from "@/data/why-stacks"
import type {
  WhyAnswers,
  WhyCause,
  WhyCondition,
  WhyLink,
  WhyOption,
  WhyPrefixState,
  WhyQuestion,
  WhyStack,
  WhyStackInfo,
} from "@/data/why-types"

export type {
  WhyAnswers,
  WhyCauseId,
  WhyLocation,
  WhyPrefixAnswer,
  WhyQuestionId,
  WhyRestarted,
  WhySide,
  WhyStack,
  WhyWhen,
} from "@/data/why-types"

export const WHY_GUIDE_SLUG = "why-is-my-env-var-undefined"
const PLACEHOLDER_NAME = "YOUR_VAR"
const MAX_OTHER_CAUSES = 4

/** A cause with placeholders filled in for one variable and stack. */
export type WhyCauseView = {
  id: WhyCause["id"]
  title: string
  explanation: string
  fix: string[]
  docs: WhyLink
}

export type WhyDiagnosis = {
  stack: WhyStackInfo
  variable: string
  prefix: WhyPrefixState
  primary: WhyCauseView
  others: WhyCauseView[]
  cliCommand: string
}

export type WhyVisibleQuestion = Omit<WhyQuestion, "options"> & {
  options: WhyOption[]
}

/** Returns the trimmed name when it is a portable variable name. */
export function cleanVariableName(value: string | undefined) {
  const name = value?.trim() ?? ""
  return ENV_KEY_PATTERN.test(name) ? name : ""
}

export function prefixState(answers: WhyAnswers): WhyPrefixState {
  if (!answers.stack) return "unknown"
  const prefixes = WHY_STACKS[answers.stack].clientPrefixes
  if (!prefixes.length) return "not-applicable"

  const name = cleanVariableName(answers.variable)
  if (name) {
    return prefixes.some((prefix) => name.startsWith(prefix))
      ? "present"
      : "missing"
  }
  if (answers.prefix === "yes") return "present"
  if (answers.prefix === "no") return "missing"
  return "unknown"
}

function includes<T>(list: readonly T[] | undefined, value: T | undefined) {
  return !list || (value !== undefined && list.includes(value))
}

export function matchesCondition(
  condition: WhyCondition,
  answers: WhyAnswers
) {
  return (
    includes(condition.stacks, answers.stack) &&
    includes(condition.locations, answers.location) &&
    includes(condition.sides, answers.side) &&
    includes(condition.when, answers.when) &&
    includes(condition.restarted, answers.restarted) &&
    (!condition.prefix || condition.prefix === prefixState(answers))
  )
}

function prefixLabel(stack: WhyStackInfo) {
  return stack.clientPrefixes.join(" or ") || "a public prefix"
}

/** Fills `{VAR}`, `{PREFIX}` and `{PUBLIC_NAME}` placeholders. */
export function fillPlaceholders(
  text: string,
  stack: WhyStackInfo,
  variable: string
) {
  const name = variable || PLACEHOLDER_NAME
  const firstPrefix = stack.clientPrefixes[0] ?? ""
  return text
    .replaceAll("{PUBLIC_NAME}", `${firstPrefix}${name}`)
    .replaceAll("{PREFIX}", prefixLabel(stack))
    .replaceAll("{VAR}", name)
}

function view(
  cause: WhyCause,
  stack: WhyStackInfo,
  variable: string
): WhyCauseView {
  return {
    id: cause.id,
    title: fillPlaceholders(cause.title, stack, variable),
    explanation: fillPlaceholders(cause.explanation, stack, variable),
    fix: cause.fix.map((step) => fillPlaceholders(step, stack, variable)),
    docs: cause.docs ?? stack.docs,
  }
}

/** Questions to show for the current answers, in order. */
export function visibleQuestions(answers: WhyAnswers): WhyVisibleQuestion[] {
  const stack = answers.stack ? WHY_STACKS[answers.stack] : undefined
  return WHY_QUESTIONS.flatMap((question) => {
    if (question.id !== "stack" && !stack) return []
    if (question.id === "prefix") {
      if (
        !stack?.clientPrefixes.length ||
        answers.side !== "client" ||
        cleanVariableName(answers.variable)
      ) {
        return []
      }
    }
    const options = question.options.filter(
      (option) =>
        !option.stacks ||
        (answers.stack && option.stacks.includes(answers.stack))
    )
    const label = stack
      ? question.label.replaceAll("{PREFIX}", prefixLabel(stack))
      : question.label
    return [{ ...question, label, options }]
  })
}

/** The first question without an answer, or undefined when complete. */
export function nextQuestion(answers: WhyAnswers) {
  return visibleQuestions(answers).find(
    (question) => answers[question.id] === undefined
  )
}

export function isComplete(answers: WhyAnswers) {
  return Boolean(answers.stack) && !nextQuestion(answers)
}

/**
 * Picks the most likely cause plus other things worth checking. Pure and
 * deterministic: works with partial answers (unanswered conditions do not
 * match), so it also serves the WebMCP tool.
 */
export function diagnose(
  answers: WhyAnswers & { stack: WhyStack }
): WhyDiagnosis {
  const stack = WHY_STACKS[answers.stack]
  const variable = cleanVariableName(answers.variable)
  const matches = WHY_CAUSES.filter(
    (cause) =>
      cause.id !== "generic-typo" &&
      cause.id !== "generic-checklist" &&
      matchesCondition(cause.condition, answers)
  )
  const byId = (id: WhyCause["id"]) =>
    WHY_CAUSES.find((cause) => cause.id === id) as WhyCause
  const primary = matches[0] ?? byId("generic-checklist")
  const others = [...matches.slice(1, MAX_OTHER_CAUSES), byId("generic-typo")]

  return {
    stack,
    variable,
    prefix: prefixState(answers),
    primary: view(primary, stack, variable),
    others: others.map((cause) => view(cause, stack, variable)),
    cliCommand: `envsift why ${variable || PLACEHOLDER_NAME}`,
  }
}
