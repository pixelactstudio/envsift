import { useEffect, useMemo, useState } from "react"
import { createFileRoute } from "@tanstack/react-router"
import type { Recipient, RequestSpec } from "@envsift/crypto"
import { LinkIcon, LockIcon } from "lucide-react"

import {
  LongLinkNote,
  PrivacyNote,
  RecipientPicker,
  ShareResult,
  recipientsOf,
  usersOf,
} from "@/components/share-ui"
import type { RecipientEntry } from "@/components/share-ui"
import { CopyButton, EnvEditor, ToolPage } from "@/components/tool-ui"
import { Badge } from "@/components/ui/badge"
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
import { Textarea } from "@/components/ui/textarea"
import { SITE_CONFIG } from "@/constants/site"
import { countBucket, useAnalytics, variableCountBucket } from "@/lib/analytics"
import { answersToEnv, requestFieldsFromExample } from "@/lib/request-form"
import { seoHead } from "@/lib/seo"
import {
  analyticsErrorCode,
  errorMessage,
  loadCrypto,
  readHash,
  shortFingerprint,
} from "@/lib/share"

export const Route = createFileRoute("/request")({
  head: () =>
    seoHead(
      "Request API Keys Securely — Encrypted .env Form Link",
      "Turn an .env.example into a form link. The person with the keys fills it in and the answers are encrypted in their browser to your SSH key.",
      "/request",
      { kind: "tool" }
    ),
  component: RequestPage,
})

const EXAMPLE_PLACEHOLDER =
  "# Stripe > Developers > API keys\nSTRIPE_SECRET_KEY=\nPORT=3000"

type Incoming = { spec: RequestSpec; recipients: Recipient[] }

function RequestPage() {
  const [incoming, setIncoming] = useState<Incoming>()
  const [linkError, setLinkError] = useState("")
  const [loading, setLoading] = useState(false)

  useEffect(() => {
    const hash = readHash()
    if (!hash.startsWith("r1.")) return
    setLoading(true)
    void loadCrypto()
      .then((crypto) => {
        const spec = crypto.decodeRequest(hash)
        setIncoming({ spec, recipients: crypto.requestRecipients(spec) })
      })
      .catch((error: unknown) => {
        setLinkError(errorMessage(error, "This request link is damaged."))
      })
      .finally(() => setLoading(false))
  }, [])

  return (
    <ToolPage
      tool="request"
      title={incoming ? "Fill in a key request" : "Request keys"}
      description={
        incoming
          ? "Someone asked you for these values. They are encrypted in this tab to the requester's key before anything leaves your browser."
          : "Paste your .env.example and get a form link. Whoever fills it in sends back an encrypted link that only you can open."
      }
    >
      <PrivacyNote>
        <li>
          The request link is not encrypted. It holds the variable names,
          comments, example values that do not look secret, your note and public
          keys.
        </li>
      </PrivacyNote>
      {linkError ? (
        <p role="alert" className="mb-4 text-xs text-destructive">
          {linkError}
        </p>
      ) : null}
      {loading ? (
        <p className="text-sm text-muted-foreground" role="status">
          Reading the request…
        </p>
      ) : incoming ? (
        <FillRequest spec={incoming.spec} recipients={incoming.recipients} />
      ) : (
        <CreateRequest />
      )}
    </ToolPage>
  )
}

function CreateRequest() {
  const track = useAnalytics()
  const [example, setExample] = useState("")
  const [entries, setEntries] = useState<RecipientEntry[]>([])
  const [note, setNote] = useState("")
  const [link, setLink] = useState("")
  const [error, setError] = useState("")
  const fields = useMemo(() => requestFieldsFromExample(example), [example])
  const recipients = recipientsOf(entries)
  const fieldSummary = `${fields.length} field${fields.length === 1 ? "" : "s"} will be asked for.`

  function reset() {
    setLink("")
    setError("")
  }

  async function create() {
    setError("")
    try {
      const crypto = await loadCrypto()
      const spec = crypto.createRequestSpec({
        from: usersOf(entries)[0],
        recipients,
        fields,
        note: note.trim() || undefined,
      })
      setLink(crypto.requestLink(spec, SITE_CONFIG.url))
      track("request created", {
        tool: "request",
        variable_count: variableCountBucket(fields.length),
      })
    } catch (caught) {
      setError(errorMessage(caught, "The request could not be created."))
      track("tool error", {
        tool: "request",
        error_code: analyticsErrorCode(caught, "invalid_input"),
      })
    }
  }

  return (
    <>
      <div className="grid gap-4 lg:grid-cols-2">
        <EnvEditor
          tool="request"
          fileCount={1}
          id="request-example"
          label="Your .env.example"
          description="Comments above a variable become its help text."
          placeholder={EXAMPLE_PLACEHOLDER}
          value={example}
          onChange={(value) => {
            setExample(value)
            reset()
          }}
        />
        <div className="grid min-w-0 content-start gap-4">
          <RecipientPicker
            tool="request"
            entries={entries}
            onChange={(next) => {
              setEntries(next)
              reset()
            }}
            label="Encrypt answers to"
            description="Your GitHub username, or your age public key from envsift key."
          />
          <Card className="min-w-0">
            <CardHeader>
              <CardTitle>
                <label htmlFor="request-note">Note (optional)</label>
              </CardTitle>
              <CardDescription>
                Shown at the top of the form. Do not put secrets here.
              </CardDescription>
            </CardHeader>
            <CardContent>
              <Input
                id="request-note"
                value={note}
                onChange={(event) => {
                  setNote(event.target.value)
                  reset()
                }}
                placeholder="Keys for the staging deploy"
              />
            </CardContent>
          </Card>
        </div>
      </div>

      {fields.length ? (
        <Card className="mt-4 min-w-0">
          <CardHeader>
            <CardTitle>Form preview</CardTitle>
            <CardDescription>{fieldSummary}</CardDescription>
          </CardHeader>
          <CardContent>
            <ul className="grid gap-2 sm:grid-cols-2">
              {fields.map((field) => (
                <li key={field.name} className="min-w-0 border p-3">
                  <div className="flex flex-wrap items-center gap-2">
                    <code className="font-medium text-primary">
                      {field.name}
                    </code>
                    {field.secret ? (
                      <Badge variant="secondary">hidden input</Badge>
                    ) : null}
                    {field.required ? null : (
                      <Badge variant="outline">optional</Badge>
                    )}
                  </div>
                  {field.help ? (
                    <p className="mt-1 text-xs text-muted-foreground">
                      {field.help}
                    </p>
                  ) : null}
                </li>
              ))}
            </ul>
          </CardContent>
        </Card>
      ) : null}

      <div className="mt-4 flex flex-wrap items-center gap-3">
        <Button
          type="button"
          disabled={!fields.length || !recipients.length}
          onClick={() => void create()}
        >
          <LinkIcon data-icon="inline-start" />
          Create request link
        </Button>
        {!fields.length || !recipients.length ? (
          <p className="text-xs text-muted-foreground">
            {fields.length
              ? "Add who the answers are encrypted to."
              : "Paste your .env.example first."}
          </p>
        ) : null}
        {error ? (
          <p role="alert" className="text-xs text-destructive">
            {error}
          </p>
        ) : null}
      </div>

      {link ? (
        <Card className="mt-4 min-w-0">
          <CardHeader>
            <CardTitle>
              <label htmlFor="request-link">Request link</label>
            </CardTitle>
            <CardDescription>
              Send it to the person who has the keys. Open their reply on the
              open page or with envsift open.
            </CardDescription>
            <CardAction>
              <CopyButton tool="request" text={link} label="Copy link" />
            </CardAction>
          </CardHeader>
          <CardContent className="space-y-3">
            <Textarea
              id="request-link"
              value={link}
              readOnly
              spellCheck={false}
              className="env-scrollbar field-sizing-fixed! h-28! max-h-28! min-h-28! resize-none overflow-auto bg-muted/30 font-mono text-[13px] leading-6"
            />
            <LongLinkNote link={link} advice="Ask for fewer variables." />
          </CardContent>
        </Card>
      ) : null}
    </>
  )
}

type EncryptedAnswers = {
  link: string
  file: string
  age: Uint8Array<ArrayBuffer>
}

function FillRequest({
  spec,
  recipients,
}: {
  spec: RequestSpec
  recipients: Recipient[]
}) {
  const track = useAnalytics()
  const [answers, setAnswers] = useState<Partial<Record<string, string>>>({})
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const [response, setResponse] = useState<EncryptedAnswers>()
  const [show, setShow] = useState(false)
  const requester = spec.from ? `@${spec.from}` : "the requester"

  async function encrypt() {
    const { env, count, missing } = answersToEnv(spec.fields, answers)
    if (missing.length) {
      setError(`Fill in the required fields: ${missing.join(", ")}.`)
      return
    }
    setBusy(true)
    setError("")
    try {
      const crypto = await loadCrypto()
      // `age -d` reads the .age file, so that one is not compressed.
      const raw = await crypto.encryptText(`${env}\n`, recipients)
      const envelope = {
        header: crypto.createHeader({
          to: spec.from ? [spec.from] : [],
          kind: "request-response",
          vars: count,
        }),
        age: await crypto.sealText(`${env}\n`, recipients),
        packed: true,
      }
      setResponse({
        link: crypto.envelopeLink(envelope, SITE_CONFIG.url),
        file: crypto.envelopeFile(envelope),
        age: new Uint8Array(raw),
      })
      track("payload encrypted", {
        tool: "request",
        recipient_count: countBucket(recipients.length),
        variable_count: variableCountBucket(count),
      })
    } catch (caught) {
      setError(errorMessage(caught, "The answers could not be encrypted."))
      track("tool error", { tool: "request", error_code: "encrypt_failed" })
    } finally {
      setBusy(false)
    }
  }

  if (response) {
    return (
      <ShareResult
        tool="request"
        id="request-response"
        title={`Encrypted answers for ${requester}`}
        description="Send this link back. Only the requester's key can open it."
        link={response.link}
        file={response.file}
        age={response.age}
        filename="answers"
      >
        <Button
          type="button"
          variant="ghost"
          size="sm"
          onClick={() => setResponse(undefined)}
        >
          Change answers
        </Button>
      </ShareResult>
    )
  }

  return (
    <div className="grid gap-4 lg:grid-cols-[1fr_20rem]">
      <Card className="min-w-0">
        <CardHeader>
          <CardTitle>{requester} asked for these values</CardTitle>
          {spec.note ? <CardDescription>{spec.note}</CardDescription> : null}
        </CardHeader>
        <CardContent>
          <form
            className="grid gap-4"
            onSubmit={(event) => {
              event.preventDefault()
              void encrypt()
            }}
          >
            {spec.fields.map((field) => {
              const id = `field-${field.name}`
              return (
                <div key={field.name} className="grid gap-1.5">
                  <label htmlFor={id} className="flex items-center gap-2">
                    <code className="text-xs font-medium">{field.name}</code>
                    {field.required ? null : (
                      <span className="text-[11px] text-muted-foreground">
                        optional
                      </span>
                    )}
                  </label>
                  <Input
                    id={id}
                    name={field.name}
                    type={field.secret && !show ? "password" : "text"}
                    autoComplete="off"
                    spellCheck={false}
                    required={field.required}
                    value={answers[field.name] ?? ""}
                    onChange={(event) =>
                      setAnswers((current) => ({
                        ...current,
                        [field.name]: event.target.value,
                      }))
                    }
                  />
                  {field.help ? (
                    <p className="text-xs text-muted-foreground">
                      {field.help}
                    </p>
                  ) : null}
                </div>
              )
            })}
            {spec.fields.some((field) => field.secret) ? (
              <label className="flex items-center gap-2 text-xs">
                <input
                  type="checkbox"
                  checked={show}
                  onChange={(event) => setShow(event.target.checked)}
                />
                Show hidden values
              </label>
            ) : null}
            <div className="flex flex-wrap items-center gap-3">
              <Button type="submit" disabled={busy}>
                <LockIcon data-icon="inline-start" />
                {busy ? "Encrypting…" : "Encrypt answers"}
              </Button>
              {error ? (
                <p role="alert" className="text-xs text-destructive">
                  {error}
                </p>
              ) : null}
            </div>
          </form>
        </CardContent>
      </Card>
      <Card size="sm" className="h-fit min-w-0">
        <CardHeader>
          <CardTitle>Encrypted to</CardTitle>
          <CardDescription>
            Compare these fingerprints with {requester} if you are unsure the
            link came from them.
          </CardDescription>
        </CardHeader>
        <CardContent>
          <ul className="grid gap-2">
            {recipients.map((recipient) => (
              <li key={recipient.fingerprint} className="grid gap-1">
                <Badge variant="outline">
                  {recipient.kind === "age" ? "age" : recipient.key.type}
                </Badge>
                <code
                  className="block truncate font-mono text-[11px] text-muted-foreground"
                  title={recipient.fingerprint}
                >
                  {shortFingerprint(recipient.fingerprint)}
                </code>
              </li>
            ))}
          </ul>
        </CardContent>
      </Card>
    </div>
  )
}
