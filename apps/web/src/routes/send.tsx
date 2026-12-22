import { useEffect, useRef, useState } from "react"
import { createFileRoute } from "@tanstack/react-router"
import { LockIcon } from "lucide-react"

import {
  PrivacyNote,
  RecipientPicker,
  ShareResult,
  recipientsOf,
  usersOf,
} from "@/components/share-ui"
import type { RecipientEntry } from "@/components/share-ui"
import { EnvEditor, ToolPage } from "@/components/tool-ui"
import { Button } from "@/components/ui/button"
import { NativeSelect, NativeSelectOption } from "@/components/ui/native-select"
import { Textarea } from "@/components/ui/textarea"
import { SITE_CONFIG } from "@/constants/site"
import { countBucket, useAnalytics, variableCountBucket } from "@/lib/analytics"
import { seoHead } from "@/lib/seo"
import { analyticsErrorCode, errorMessage, loadCrypto } from "@/lib/share"
import { plural } from "@/lib/utils"
import { isCutKey, parseEnv, pickAssignments } from "@envsift/core"

export const Route = createFileRoute("/send")({
  head: () =>
    seoHead(
      "Send an .env File Securely — Encrypted to GitHub SSH Keys",
      "Encrypt .env files and secrets in your browser to a teammate's GitHub SSH keys. Share a link only they can open. No server ever sees the values.",
      "/send",
      { kind: "tool" }
    ),
  component: SendPage,
})

const OPEN_COMMAND = "envsift open '<link or file>'"

const LIFETIMES = [
  { label: "Never", seconds: 0 },
  { label: "1 hour", seconds: 3600 },
  { label: "1 day", seconds: 86_400 },
  { label: "7 days", seconds: 604_800 },
  { label: "30 days", seconds: 2_592_000 },
]

type Kind = "env" | "value"

type Result = {
  link: string
  file: string
  age?: Uint8Array<ArrayBuffer>
}

function cutKeyMessage(keys: Array<[string, number]>, canSkip: boolean) {
  const many = keys.length > 1
  const where = keys
    .map(([name, line]) => `${name} on line ${line}`)
    .join(" and ")
  const them = many ? "them" : "it"
  const skip = canSkip ? `, or leave ${them} out above` : ""
  return [
    `${where}: ${many ? "keys" : "a key"} without quotes.`,
    "The recipient would get only the first line.",
    `Put ${them} in double quotes${skip}.`,
  ].join(" ")
}

function SendPage() {
  const track = useAnalytics()
  const [kind, setKind] = useState<Kind>("env")
  const [source, setSource] = useState("")
  const [entries, setEntries] = useState<RecipientEntry[]>([])
  const [skipped, setSkipped] = useState<ReadonlySet<string>>(new Set())
  const [lifetime, setLifetime] = useState(0)
  const [note, setNote] = useState("")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const [result, setResult] = useState<Result>()
  const resultRef = useRef<HTMLDivElement>(null)
  const recipients = recipientsOf(entries)
  // The last assignment of a name is the one that programs read.
  const assigned = new Map(
    kind === "env"
      ? parseEnv(source).entries.map((entry) => [entry.key, entry] as const)
      : []
  )
  const names = [...assigned.keys()]
  const chosen = names.filter((name) => !skipped.has(name))
  // The recipient would get only the first line of these, so none goes out.
  const cutKeys = chosen.flatMap((name): Array<[string, number]> => {
    const { value, line } = assigned.get(name)!
    return isCutKey(value) ? [[name, line]] : []
  })
  const variables = kind === "env" ? chosen.length : 1
  const nothingChosen = names.length > 0 && chosen.length === 0
  const filename = kind === "env" ? "env" : "secret"
  let hint = `${plural(recipients.length, "key")} will be able to open it.`
  if (!recipients.length) hint = "Add at least one recipient to encrypt."
  if (nothingChosen) hint = "Choose at least one variable."
  if (!source.trim()) hint = "Paste what you want to send."

  // On a phone the result appears below the fold.
  useEffect(() => {
    resultRef.current?.scrollIntoView({ behavior: "smooth", block: "nearest" })
  }, [result])

  function update(next: () => void) {
    next()
    setResult(undefined)
    setError("")
  }

  async function encrypt() {
    setBusy(true)
    setError("")
    try {
      const crypto = await loadCrypto()
      // The whole file goes out as it is, comments included.
      const text =
        chosen.length < names.length
          ? pickAssignments(source, new Set(chosen))
          : source
      const terms = {
        ...(lifetime
          ? { expires: Math.floor(Date.now() / 1000) + lifetime }
          : {}),
        ...(note.trim() ? { note: note.trim() } : {}),
      }
      // A raw .age file has no room for a note or an end date. `age -d` reads
      // it, so it is not compressed.
      const raw =
        Object.keys(terms).length === 0
          ? await crypto.encryptText(text, recipients)
          : undefined
      const envelope = {
        header: crypto.createHeader({
          to: usersOf(entries),
          kind,
          ...(kind === "env" ? { vars: variables } : {}),
        }),
        age: await crypto.sealText(text, recipients, terms),
        packed: true,
      }
      setResult({
        link: crypto.envelopeLink(envelope, SITE_CONFIG.url),
        file: crypto.envelopeFile(envelope),
        age: raw && new Uint8Array(raw),
      })
      track("payload encrypted", {
        tool: "send",
        recipient_count: countBucket(recipients.length),
        variable_count: variableCountBucket(variables),
      })
    } catch (caught) {
      setError(errorMessage(caught, "The file could not be encrypted."))
      track("tool error", {
        tool: "send",
        error_code: analyticsErrorCode(caught, "encrypt_failed"),
      })
    } finally {
      setBusy(false)
    }
  }

  return (
    <ToolPage
      tool="send"
      title="Send an encrypted .env"
      description="Encrypt an .env file or a single secret to a teammate's GitHub SSH keys. They open the link with their private key; nobody else can read it."
    >
      <PrivacyNote />
      <div className="mb-4 flex flex-wrap items-center gap-3 border bg-muted/30 p-3">
        <label htmlFor="send-kind" className="text-xs font-medium">
          Sending
        </label>
        <NativeSelect
          id="send-kind"
          value={kind}
          onChange={(event) =>
            update(() => setKind(event.target.value as Kind))
          }
        >
          <NativeSelectOption value="env">An .env file</NativeSelectOption>
          <NativeSelectOption value="value">A single value</NativeSelectOption>
        </NativeSelect>
      </div>
      <div className="grid gap-4 lg:grid-cols-2">
        <EnvEditor
          tool="send"
          fileCount={1}
          id="send-source"
          label={kind === "env" ? "ENV to send" : "Value to send"}
          description="Stays in this tab until it is encrypted."
          placeholder={
            kind === "env"
              ? "# Paste or drop an .env file\nDATABASE_URL=...\nAPI_KEY=..."
              : "Paste one secret value"
          }
          value={source}
          onChange={(value) => update(() => setSource(value))}
        />
        <RecipientPicker
          tool="send"
          entries={entries}
          onChange={(next) => update(() => setEntries(next))}
          description="Add GitHub usernames. Every ed25519 and RSA key on their account can open the result."
        />
      </div>
      {names.length > 1 ? (
        <fieldset className="mt-4 min-w-0 border bg-muted/30 p-3">
          <legend className="px-1 text-xs font-medium">
            Variables to send
          </legend>
          <div className="flex max-h-48 flex-wrap gap-x-4 gap-y-2 overflow-y-auto">
            {names.map((name) => (
              <label
                key={name}
                className="flex min-w-0 items-center gap-2 font-mono text-xs"
              >
                <input
                  type="checkbox"
                  checked={!skipped.has(name)}
                  onChange={(event) =>
                    update(() => {
                      const next = new Set(skipped)
                      if (event.target.checked) next.delete(name)
                      else next.add(name)
                      setSkipped(next)
                    })
                  }
                />
                <span className="break-all">{name}</span>
              </label>
            ))}
          </div>
          <div className="mt-3 flex flex-wrap items-center gap-3 text-xs">
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => update(() => setSkipped(new Set()))}
            >
              All
            </Button>
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => update(() => setSkipped(new Set(names)))}
            >
              None
            </Button>
            <p className="text-muted-foreground" role="status">
              {chosen.length === names.length
                ? "The whole file goes out, comments included."
                : `${chosen.length} of ${names.length} go out, without comments.`}
            </p>
          </div>
        </fieldset>
      ) : null}
      <div className="mt-4 grid gap-4 border bg-muted/30 p-3 sm:grid-cols-2">
        <div className="grid content-start gap-2">
          <label htmlFor="send-lifetime" className="text-xs font-medium">
            Stop showing it after
          </label>
          <NativeSelect
            id="send-lifetime"
            value={String(lifetime)}
            aria-describedby="send-lifetime-note"
            onChange={(event) =>
              update(() => setLifetime(Number(event.target.value)))
            }
          >
            {LIFETIMES.map(({ label, seconds }) => (
              <NativeSelectOption key={seconds} value={String(seconds)}>
                {label}
              </NativeSelectOption>
            ))}
          </NativeSelect>
          <p
            id="send-lifetime-note"
            className="text-xs/relaxed text-muted-foreground"
          >
            Nobody can delete a link. After the end date EnvSift stops showing
            it, but whoever has the key can still decrypt it with other tools.
          </p>
        </div>
        <div className="grid content-start gap-2">
          <label htmlFor="send-note" className="text-xs font-medium">
            Note for the recipient (optional)
          </label>
          <Textarea
            id="send-note"
            value={note}
            maxLength={1000}
            placeholder="What this is for"
            onChange={(event) => update(() => setNote(event.target.value))}
          />
          <p className="text-xs/relaxed text-muted-foreground">
            It is encrypted with the values.
          </p>
        </div>
      </div>
      <div className="mt-4 flex flex-wrap items-center gap-3">
        <Button
          type="button"
          disabled={
            busy ||
            !source.trim() ||
            !recipients.length ||
            nothingChosen ||
            cutKeys.length > 0
          }
          onClick={() => void encrypt()}
        >
          <LockIcon data-icon="inline-start" />
          {busy ? "Encrypting…" : "Encrypt"}
        </Button>
        {cutKeys.length ? null : (
          <p className="text-xs text-muted-foreground">{hint}</p>
        )}
      </div>
      {cutKeys.length ? (
        <p role="alert" className="mt-3 text-xs text-destructive">
          {cutKeyMessage(cutKeys, names.length > 1)}
        </p>
      ) : null}
      {error ? (
        <p role="alert" className="mt-3 text-xs text-destructive">
          {error}
        </p>
      ) : null}
      <p className="sr-only" role="status">
        {result ? "Encrypted. The link is below." : ""}
      </p>
      {result ? (
        <div className="mt-4" ref={resultRef}>
          <ShareResult
            tool="send"
            id="send-link"
            title="Encrypted link"
            description="Send it over any channel. The part after # never reaches a server."
            link={result.link}
            file={result.file}
            age={result.age}
            filename={filename}
          >
            <div className="grid gap-1 text-xs text-muted-foreground">
              <p>Recipients can also open it in a terminal:</p>
              <code className="font-mono text-foreground">{OPEN_COMMAND}</code>
              {result.age ? (
                <code className="font-mono text-foreground">
                  age -d -i ~/.ssh/id_ed25519 {filename}.age
                </code>
              ) : null}
            </div>
          </ShareResult>
        </div>
      ) : null}
    </ToolPage>
  )
}
