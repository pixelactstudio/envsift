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
import { SITE_CONFIG } from "@/constants/site"
import { countBucket, useAnalytics, variableCountBucket } from "@/lib/analytics"
import { seoHead } from "@/lib/seo"
import { analyticsErrorCode, errorMessage, loadCrypto } from "@/lib/share"
import { plural } from "@/lib/utils"
import { parseEnv } from "@envsift/core"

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

type Kind = "env" | "value"

type Result = {
  link: string
  file: string
  age: Uint8Array<ArrayBuffer>
}

function SendPage() {
  const track = useAnalytics()
  const [kind, setKind] = useState<Kind>("env")
  const [source, setSource] = useState("")
  const [entries, setEntries] = useState<RecipientEntry[]>([])
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const [result, setResult] = useState<Result>()
  const resultRef = useRef<HTMLDivElement>(null)
  const recipients = recipientsOf(entries)
  const variables = kind === "env" ? parseEnv(source).entries.length : 1
  const filename = kind === "env" ? "env" : "secret"
  let hint = `${plural(recipients.length, "key")} will be able to open it.`
  if (!recipients.length) hint = "Add at least one recipient to encrypt."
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
      // `age -d` reads the .age file, so that one is not compressed.
      const raw = await crypto.encryptText(source, recipients)
      const envelope = {
        header: crypto.createHeader({
          to: usersOf(entries),
          kind,
          ...(kind === "env" ? { vars: variables } : {}),
        }),
        age: await crypto.sealText(source, recipients),
        packed: true,
      }
      setResult({
        link: crypto.envelopeLink(envelope, SITE_CONFIG.url),
        file: crypto.envelopeFile(envelope),
        age: new Uint8Array(raw),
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
      <div className="mt-4 flex flex-wrap items-center gap-3">
        <Button
          type="button"
          disabled={busy || !source.trim() || !recipients.length}
          onClick={() => void encrypt()}
        >
          <LockIcon data-icon="inline-start" />
          {busy ? "Encrypting…" : "Encrypt"}
        </Button>
        <p className="text-xs text-muted-foreground">{hint}</p>
      </div>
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
              <code className="font-mono text-foreground">
                age -d -i ~/.ssh/id_ed25519 {filename}.age
              </code>
            </div>
          </ShareResult>
        </div>
      ) : null}
    </ToolPage>
  )
}
