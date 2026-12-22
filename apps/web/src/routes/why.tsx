import { useEffect, useMemo, useRef, useState } from "react"
import { createFileRoute, Link } from "@tanstack/react-router"
import {
  ArrowUpRightIcon,
  RotateCcwIcon,
  StethoscopeIcon,
  TerminalIcon,
} from "lucide-react"

import { CopyButton, ToolPage } from "@/components/tool-ui"
import { Button } from "@/components/ui/button"
import {
  Card,
  CardAction,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card"
import { Input } from "@/components/ui/input"
import { useAnalytics } from "@/lib/analytics"
import { seoHead } from "@/lib/seo"
import { cn } from "@/lib/utils"
import {
  WHY_GUIDE_SLUG,
  cleanVariableName,
  diagnose,
  isComplete,
  nextQuestion,
  visibleQuestions,
} from "@/lib/why"
import type { WhyAnswers, WhyQuestionId } from "@/lib/why"

export const Route = createFileRoute("/why")({
  head: () =>
    seoHead(
      "Why Is My Env Var Undefined? — Troubleshooter",
      "Find out why an environment variable is undefined in Next.js, Vite, Node.js, Docker Compose, or Vercel. Get the load order, the likely cause, and the fix.",
      "/why",
      { image: "guides", kind: "tool" }
    ),
  component: WhyPage,
})

/** Drops answers that are no longer offered after an earlier change. */
function sanitize(answers: WhyAnswers): WhyAnswers {
  const next = { ...answers }
  for (const question of visibleQuestions(next)) {
    const value = next[question.id]
    if (
      value !== undefined &&
      !question.options.some((option) => option.value === value)
    ) {
      delete next[question.id]
    }
  }
  return next
}

function WhyPage() {
  const track = useAnalytics()
  const [answers, setAnswers] = useState<WhyAnswers>({})
  const pending = nextQuestion(answers)
  const questions = visibleQuestions(answers)
  const pendingIndex = questions.findIndex(({ id }) => id === pending?.id)
  const shown =
    pendingIndex === -1 ? questions : questions.slice(0, pendingIndex + 1)
  const complete = isComplete(answers)
  const diagnosis = useMemo(
    () =>
      complete && answers.stack
        ? diagnose({ ...answers, stack: answers.stack })
        : undefined,
    [answers, complete]
  )

  const typedName = answers.variable?.trim() ?? ""
  const invalidName = Boolean(typedName) && !cleanVariableName(typedName)
  const resultRef = useRef<HTMLDivElement>(null)

  // On a phone the diagnosis appears below the questions.
  useEffect(() => {
    if (complete) {
      resultRef.current?.scrollIntoView({
        behavior: "smooth",
        block: "nearest",
      })
    }
  }, [complete])

  const stackId = diagnosis?.stack.id
  const causeId = diagnosis?.primary.id
  const { side, when } = answers

  useEffect(() => {
    if (!stackId || !causeId || !side || !when) return
    const timeout = window.setTimeout(() => {
      track("why diagnosed", { stack: stackId, diagnosis: causeId, side, when })
    }, 800)
    return () => window.clearTimeout(timeout)
  }, [causeId, side, stackId, track, when])

  function answer(id: WhyQuestionId, value: string) {
    setAnswers((current) => sanitize({ ...current, [id]: value } as WhyAnswers))
  }

  return (
    <ToolPage
      tool="why"
      title="Why is my env var undefined?"
      description="Answer a few quick questions about your stack and get the likely cause, the load order, and the exact fix. Nothing you type leaves this tab."
    >
      <div className="grid gap-4 lg:grid-cols-[1fr_1.2fr]">
        <Card className="min-w-0">
          <CardHeader>
            <CardTitle>Your setup</CardTitle>
            <CardDescription>
              Pick the answers that fit. You can change any of them.
            </CardDescription>
            <CardAction>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                disabled={!Object.keys(answers).length}
                onClick={() => setAnswers({})}
              >
                <RotateCcwIcon data-icon="inline-start" />
                Start over
              </Button>
            </CardAction>
          </CardHeader>
          <CardContent className="space-y-6">
            <div className="space-y-2">
              <label htmlFor="why-variable" className="text-sm font-medium">
                Variable name (optional)
              </label>
              <Input
                id="why-variable"
                value={answers.variable ?? ""}
                onChange={(event) =>
                  setAnswers((current) =>
                    sanitize({ ...current, variable: event.target.value })
                  )
                }
                placeholder="API_URL"
                spellCheck={false}
                autoComplete="off"
                className="font-mono"
                aria-invalid={invalidName || undefined}
                aria-describedby={invalidName ? "why-variable-hint" : undefined}
              />
              {invalidName ? (
                <p id="why-variable-hint" className="text-xs text-destructive">
                  Use letters, digits and _, not starting with a digit. This
                  name is ignored.
                </p>
              ) : null}
            </div>
            {shown.map((question) => (
              <fieldset
                key={question.id}
                data-why-question={question.id}
                className="space-y-2"
              >
                <legend className="text-sm font-medium">
                  {question.label}
                </legend>
                <div className="flex flex-wrap gap-2">
                  {question.options.map((option) => {
                    const selected = answers[question.id] === option.value
                    return (
                      <button
                        key={option.value}
                        type="button"
                        data-value={option.value}
                        aria-pressed={selected}
                        onClick={() => answer(question.id, option.value)}
                        className={cn(
                          "border px-3 py-2 text-left text-xs transition-colors hover:border-foreground/40",
                          selected && "border-primary bg-primary/10"
                        )}
                      >
                        <span className="block font-medium">
                          {option.label}
                        </span>
                        {option.hint ? (
                          <span className="mt-0.5 block text-[11px] text-muted-foreground">
                            {option.hint}
                          </span>
                        ) : null}
                      </button>
                    )
                  })}
                </div>
              </fieldset>
            ))}
          </CardContent>
        </Card>

        <div
          ref={resultRef}
          className="min-w-0 scroll-mt-20"
          aria-live="polite"
        >
          {diagnosis ? (
            <Diagnosis diagnosis={diagnosis} />
          ) : (
            <Card>
              <CardContent>
                <div className="border border-dashed px-4 py-10 text-center text-sm text-muted-foreground">
                  {answers.stack
                    ? "Keep going. The diagnosis appears after the last question."
                    : "Start by picking your stack."}
                </div>
              </CardContent>
            </Card>
          )}
        </div>
      </div>
    </ToolPage>
  )
}

function Diagnosis({ diagnosis }: { diagnosis: ReturnType<typeof diagnose> }) {
  const { primary, others, stack } = diagnosis

  return (
    <div className="min-w-0 space-y-4" data-testid="why-diagnosis">
      <Card className="border-primary/40">
        <CardHeader>
          <p className="flex items-center gap-2 text-xs font-semibold tracking-widest text-primary uppercase">
            <StethoscopeIcon className="size-4" />
            Most likely
          </p>
          <CardTitle className="text-lg">{primary.title}</CardTitle>
          <CardDescription className="text-sm/relaxed">
            {primary.explanation}
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <ol className="grid gap-2">
            {primary.fix.map((step, index) => (
              <li key={step} className="flex gap-3 text-sm/relaxed">
                <span className="grid size-6 shrink-0 place-items-center border bg-muted text-xs font-medium">
                  {index + 1}
                </span>
                <span className="min-w-0 break-words">{step}</span>
              </li>
            ))}
          </ol>
          <a
            href={primary.docs.url}
            target="_blank"
            rel="noreferrer"
            className="inline-flex items-center gap-1 text-sm font-medium text-primary underline underline-offset-3"
          >
            {primary.docs.label}
            <ArrowUpRightIcon className="size-3.5" />
          </a>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>{stack.label} load order</CardTitle>
          <CardDescription>Highest precedence first.</CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <ol className="grid gap-1.5 font-mono text-xs">
            {stack.loadOrder.map((item, index) => (
              <li key={item} className="flex gap-2">
                <span className="text-muted-foreground">{index + 1}.</span>
                {item}
              </li>
            ))}
          </ol>
          <ul className="grid gap-1.5 text-xs/relaxed text-muted-foreground">
            {stack.notes.map((note) => (
              <li key={note} className="flex gap-2">
                <span aria-hidden="true" className="text-primary">
                  •
                </span>
                {note}
              </li>
            ))}
          </ul>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>Also check</CardTitle>
        </CardHeader>
        <CardContent>
          <div className="divide-y border-y">
            {others.map((cause) => (
              <details key={cause.id} className="py-3">
                <summary className="cursor-pointer text-sm font-medium">
                  {cause.title}
                </summary>
                <p className="mt-2 text-xs/relaxed text-muted-foreground">
                  {cause.explanation}
                </p>
                <ul className="mt-2 grid gap-1 text-xs/relaxed">
                  {cause.fix.map((step) => (
                    <li key={step} className="break-words">
                      {step}
                    </li>
                  ))}
                </ul>
              </details>
            ))}
          </div>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle className="flex items-center gap-2">
            <TerminalIcon className="size-4" />
            Ask your actual project
          </CardTitle>
          <CardDescription>
            The CLI reads your files and code locally: which files define it,
            which one wins, shell overrides, and every place it is read.
          </CardDescription>
          <CardAction>
            <CopyButton tool="why" text={diagnosis.cliCommand} />
          </CardAction>
        </CardHeader>
        <CardContent className="space-y-3">
          <pre className="border bg-muted/40 p-3 text-xs">
            {diagnosis.cliCommand}
          </pre>
          <Link
            to="/guides/$slug"
            params={{ slug: WHY_GUIDE_SLUG }}
            data-ph-capture
            data-ph-capture-attribute-action="navigate"
            data-ph-capture-attribute-destination="guide"
            data-ph-capture-attribute-location="why_result"
            data-ph-capture-attribute-tool="why"
            className="inline-flex items-center gap-1 text-sm font-medium text-primary underline underline-offset-3"
          >
            Read the full guide
            <ArrowUpRightIcon className="size-3.5" />
          </Link>
        </CardContent>
      </Card>
    </div>
  )
}
