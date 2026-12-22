import { useCallback, useEffect, useMemo, useState } from "react"
import { createFileRoute } from "@tanstack/react-router"
import type { ParsedPayload, Terms } from "@envsift/crypto"
import {
  EyeIcon,
  EyeOffIcon,
  FileUpIcon,
  LockKeyholeOpenIcon,
  Trash2Icon,
} from "lucide-react"

import { DownloadAction, PrivacyNote } from "@/components/share-ui"
import {
  CopyButton,
  EnvEditor,
  OutputPanel,
  ToolPage,
} from "@/components/tool-ui"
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
import { NativeSelect, NativeSelectOption } from "@/components/ui/native-select"
import { Textarea } from "@/components/ui/textarea"
import { SITE_CONFIG } from "@/constants/site"
import { useAnalytics } from "@/lib/analytics"
import { seoHead } from "@/lib/seo"
import {
  analyticsErrorCode,
  errorMessage,
  isCryptoError,
  loadCrypto,
  readHash,
  shortFingerprint,
} from "@/lib/share"
import { mergeEnvs, parseEnv } from "@envsift/core"

export const Route = createFileRoute("/o")({
  head: () =>
    seoHead(
      "Open an Encrypted .env Link",
      "Decrypt an EnvSift link or .envsift file in your browser with your SSH or age key. The key and the values never leave this tab.",
      "/o",
      { kind: "tool" }
    ),
  component: OpenPage,
})

type Signature =
  | { status: "checking" }
  | { status: "unsigned" }
  | { status: "valid"; fingerprint: string }
  | { status: "invalid"; reason: string }

const KEY_PLACEHOLDER =
  "-----BEGIN OPENSSH PRIVATE KEY-----\n...\n-----END OPENSSH PRIVATE KEY-----" // gitleaks:allow

type KeyType = "ssh-ed25519" | "ssh-rsa" | "age"

const KIND_LABEL = {
  env: "an .env file",
  value: "a single value",
  "request-response": "answers to a key request",
} as const

async function checkSignature(payload: ParsedPayload): Promise<Signature> {
  const header = payload.header
  if (!header?.sig) return { status: "unsigned" }
  if (!header.from) {
    return { status: "invalid", reason: "Signed, but no sender is named." }
  }
  try {
    const crypto = await loadCrypto()
    const sender = await crypto.lookupGitHubUser(header.from, {
      includeGist: false,
    })
    const allowedKeys = sender.recipients.flatMap((recipient) =>
      recipient.kind === "ssh" ? [recipient.key] : []
    )
    const check = await crypto.verifySshSignature({
      armored: crypto.decodeHeaderSignature(header.sig),
      message: payload.age,
      allowedKeys,
    })
    return check.status === "valid"
      ? { status: "valid", fingerprint: check.fingerprint }
      : check
  } catch (error) {
    return {
      status: "invalid",
      reason: errorMessage(error, "The signature could not be checked."),
    }
  }
}

function maskEnv(text: string) {
  const { entries } = parseEnv(text)
  return entries.length
    ? entries.map(({ key }) => `${key}=••••••••`).join("\n")
    : "••••••••"
}

function mergePreview(existing: string, incoming: string) {
  const current = new Map(
    parseEnv(existing).entries.map(({ key, value }) => [key, value])
  )
  const next = new Map(
    parseEnv(incoming).entries.map(({ key, value }) => [key, value])
  )
  const added: string[] = []
  const changed: string[] = []
  const same: string[] = []
  for (const [key, value] of next) {
    if (!current.has(key)) added.push(key)
    else if (current.get(key) === value) same.push(key)
    else changed.push(key)
  }
  return { added, changed, same }
}

function OpenPage() {
  const track = useAnalytics()
  const [source, setSource] = useState("")
  const [link, setLink] = useState("")
  const [payload, setPayload] = useState<ParsedPayload>()
  const [loading, setLoading] = useState(false)
  const [payloadError, setPayloadError] = useState("")
  const [signature, setSignature] = useState<Signature>({ status: "unsigned" })
  const [keyText, setKeyText] = useState("")
  const [passphrase, setPassphrase] = useState("")
  const [needsPassphrase, setNeedsPassphrase] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const [plaintext, setPlaintext] = useState<string>()
  const [terms, setTerms] = useState<Terms>({})
  const [reveal, setReveal] = useState(false)
  const [existing, setExisting] = useState("")
  const [winner, setWinner] = useState<"right" | "left">("right")

  const load = useCallback(
    async (input: string | Uint8Array, fromLink: string) => {
      setPayload(undefined)
      setPlaintext(undefined)
      setPayloadError("")
      setError("")
      try {
        const crypto = await loadCrypto()
        const parsed = crypto.parsePayload(input)
        setPayload(parsed)
        setLink(fromLink)
        setSignature(
          parsed.header?.sig ? { status: "checking" } : { status: "unsigned" }
        )
        setSignature(await checkSignature(parsed))
      } catch (caught) {
        setPayloadError(
          errorMessage(caught, "That is not a valid EnvSift link or file.")
        )
        track("tool error", { tool: "open", error_code: "invalid_link" })
      }
    },
    [track]
  )

  useEffect(() => {
    function fromHash() {
      const hash = readHash()
      if (/^v\d+\./.test(hash)) {
        setLoading(true)
        void load(hash, `${SITE_CONFIG.url}/o#${hash}`).finally(() =>
          setLoading(false)
        )
      }
    }
    fromHash()
    window.addEventListener("hashchange", fromHash)
    return () => window.removeEventListener("hashchange", fromHash)
  }, [load])

  function openSource() {
    const value = source.trim()
    void load(value, value.includes("#") ? value : "")
  }

  async function loadFile(file: File | undefined) {
    if (!file) return
    const bytes = new Uint8Array(await file.arrayBuffer())
    await load(bytes, "")
  }

  useEffect(() => {
    if (plaintext !== undefined) {
      document.getElementById("open-plaintext")?.focus()
    }
  }, [plaintext])

  function openAnother() {
    setPayload(undefined)
    setPlaintext(undefined)
    setLink("")
    // Otherwise a reload opens the old payload again.
    window.history.replaceState(null, "", window.location.pathname)
  }

  async function decrypt() {
    if (!payload) return
    setBusy(true)
    setError("")
    let keyType: KeyType | undefined
    try {
      const crypto = await loadCrypto()
      const identity = await crypto.parseIdentity(
        keyText,
        passphrase || undefined
      )
      keyType = identity.kind === "age" ? "age" : identity.key.type
      const opened = await crypto.openPayload(payload, identity)
      setPlaintext(opened.text)
      setTerms(opened.terms)
      setReveal(false)
      setKeyText("")
      setPassphrase("")
      track("payload opened", {
        tool: "open",
        result: "success",
        key_type: keyType,
        signature:
          signature.status === "valid" || signature.status === "invalid"
            ? signature.status
            : "unsigned",
      })
    } catch (caught) {
      if (isCryptoError(caught, "passphrase_required")) {
        setNeedsPassphrase(true)
        setError("This key has a passphrase. Enter it below.")
        document.getElementById("open-passphrase")?.focus()
        return
      }
      setError(errorMessage(caught, "The payload could not be decrypted."))
      if (keyType) {
        track("payload opened", {
          tool: "open",
          result: "failure",
          key_type: keyType,
          signature: "unsigned",
        })
      } else {
        track("tool error", {
          tool: "open",
          error_code: analyticsErrorCode(caught, "decrypt_failed"),
        })
      }
    } finally {
      setBusy(false)
    }
  }

  const kind = payload?.header?.kind ?? "env"
  const isEnv = kind !== "value"
  const preview = useMemo(
    () =>
      plaintext !== undefined && isEnv && existing.trim()
        ? mergePreview(existing, plaintext)
        : undefined,
    [existing, isEnv, plaintext]
  )
  const merged = useMemo(
    () =>
      plaintext !== undefined && existing.trim()
        ? mergeEnvs(existing, plaintext, winner, {}, "left")
        : undefined,
    [existing, plaintext, winner]
  )
  const command = link
    ? `envsift open '${link}'`
    : "envsift open <file.envsift or file.age>"

  return (
    <ToolPage
      tool="open"
      title="Open an encrypted .env"
      description="Decrypt an EnvSift link or file with the SSH or age key it was sent to. Your private key is read in this tab and never uploaded."
    >
      <PrivacyNote>
        <li>Your private key is parsed in memory and cleared after use.</li>
      </PrivacyNote>

      {loading && !payload ? (
        <p className="text-sm text-muted-foreground" role="status">
          Reading the link…
        </p>
      ) : !payload ? (
        <Card className="min-w-0">
          <CardHeader>
            <CardTitle>
              <label htmlFor="open-source">Link or .envsift file</label>
            </CardTitle>
            <CardDescription>
              Paste the link you received, or load a .envsift or .age file.
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-3">
            <Textarea
              id="open-source"
              value={source}
              onChange={(event) => setSource(event.target.value)}
              placeholder="https://envsift.damnlabs.com/o#v2...."
              spellCheck={false}
              className="env-scrollbar field-sizing-fixed! h-28! max-h-28! min-h-28! resize-none overflow-auto font-mono text-[13px] leading-6"
            />
            <div className="flex flex-wrap items-center gap-2">
              <Button
                type="button"
                disabled={!source.trim()}
                onClick={openSource}
              >
                Open
              </Button>
              <label className="flex cursor-pointer items-center gap-2 border border-dashed border-border px-3 py-2 text-xs text-muted-foreground transition-colors focus-within:border-ring focus-within:ring-1 focus-within:ring-ring/50 hover:border-foreground/30 hover:text-foreground">
                <FileUpIcon className="size-4" />
                <span>Load a .envsift or .age file</span>
                {/* Input's own width and padding would undo sr-only. */}
                <input
                  type="file"
                  accept=".envsift,.age,.txt"
                  className="sr-only"
                  onChange={(event) => {
                    void loadFile(event.target.files?.[0])
                    event.currentTarget.value = ""
                  }}
                />
              </label>
            </div>
            {payloadError ? (
              <p role="alert" className="text-xs text-destructive">
                {payloadError}
              </p>
            ) : null}
          </CardContent>
        </Card>
      ) : (
        <div className="grid gap-4 lg:grid-cols-2">
          <Card className="min-w-0">
            <CardHeader>
              <CardTitle>Encrypted payload</CardTitle>
              <CardDescription>
                The header is public; the contents are encrypted.
              </CardDescription>
              <CardAction>
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  onClick={openAnother}
                >
                  Open another
                </Button>
              </CardAction>
            </CardHeader>
            <CardContent>
              <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-2 text-xs">
                <dt className="text-muted-foreground">Contains</dt>
                <dd>
                  {payload.header
                    ? KIND_LABEL[payload.header.kind]
                    : "an age file"}
                  {payload.header?.vars !== undefined
                    ? ` (${payload.header.vars} variables)`
                    : ""}
                </dd>
                <dt className="text-muted-foreground">For</dt>
                <dd>
                  {payload.header?.to.length
                    ? payload.header.to.map((user) => `@${user}`).join(", ")
                    : "The keys it was encrypted to"}
                </dd>
                <dt className="text-muted-foreground">From</dt>
                <dd>
                  {payload.header?.from
                    ? `@${payload.header.from}`
                    : "Not named"}
                </dd>
                <dt className="text-muted-foreground">Signature</dt>
                <dd data-testid="signature-status">
                  {signature.status === "valid" ? (
                    <Badge>
                      Verified · {shortFingerprint(signature.fingerprint)}
                    </Badge>
                  ) : signature.status === "invalid" ? (
                    <>
                      <Badge variant="destructive">Not verified</Badge>
                      <p className="mt-1 text-muted-foreground">
                        {signature.reason}
                      </p>
                    </>
                  ) : signature.status === "checking" ? (
                    <Badge variant="outline">Checking…</Badge>
                  ) : (
                    <Badge variant="secondary">Unsigned</Badge>
                  )}
                </dd>
              </dl>
              <div className="mt-4 border bg-muted/30 p-3">
                <p className="text-[11px] font-medium text-muted-foreground">
                  Or open it in a terminal
                </p>
                <div className="mt-2 flex items-center gap-2">
                  <code className="block truncate font-mono text-xs">
                    {command}
                  </code>
                  <CopyButton tool="open" text={command} label="Copy" />
                </div>
              </div>
            </CardContent>
          </Card>

          {plaintext === undefined ? (
            <div className="grid min-w-0 gap-3">
              <EnvEditor
                tool="open"
                fileCount={1}
                id="open-key"
                label="Your private key"
                description="For example ~/.ssh/id_ed25519, or an envsift age identity. The .ssh folder is hidden: press Cmd+Shift+. (macOS) or Ctrl+H (Linux) in the file picker."
                placeholder={KEY_PLACEHOLDER}
                value={keyText}
                onChange={setKeyText}
              />
              <form
                className="flex flex-wrap items-center gap-2"
                onSubmit={(event) => {
                  event.preventDefault()
                  void decrypt()
                }}
              >
                <Input
                  id="open-passphrase"
                  type="password"
                  value={passphrase}
                  onChange={(event) => setPassphrase(event.target.value)}
                  placeholder={
                    needsPassphrase
                      ? "Key passphrase"
                      : "Key passphrase (if it has one)"
                  }
                  aria-label="Key passphrase"
                  autoComplete="off"
                  className="max-w-64"
                />
                <Button type="submit" disabled={busy || !keyText.trim()}>
                  <LockKeyholeOpenIcon data-icon="inline-start" />
                  {busy ? "Decrypting…" : "Decrypt here"}
                </Button>
              </form>
              {error ? (
                <p role="alert" className="text-xs text-destructive">
                  {error}
                </p>
              ) : null}
            </div>
          ) : (
            <Card className="min-w-0">
              <CardHeader>
                <CardTitle>
                  <label htmlFor="open-plaintext">Decrypted</label>
                </CardTitle>
                <CardDescription>
                  Values are hidden until you reveal them.
                </CardDescription>
                <CardAction className="flex gap-1">
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    onClick={() => setReveal((current) => !current)}
                  >
                    {reveal ? (
                      <EyeOffIcon data-icon="inline-start" />
                    ) : (
                      <EyeIcon data-icon="inline-start" />
                    )}
                    {reveal ? "Hide" : "Reveal"}
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    onClick={() => {
                      setPlaintext(undefined)
                      setExisting("")
                    }}
                  >
                    <Trash2Icon data-icon="inline-start" />
                    Forget
                  </Button>
                </CardAction>
              </CardHeader>
              <CardContent className="space-y-3">
                {terms.note ? (
                  <p className="border bg-muted/30 p-3 text-xs whitespace-pre-wrap">
                    {terms.note}
                  </p>
                ) : null}
                {terms.expires === undefined ? null : (
                  <p className="text-xs text-muted-foreground">
                    EnvSift stops showing this on{" "}
                    {new Date(terms.expires * 1000).toLocaleString()}. Save what
                    you need before then.
                  </p>
                )}
                <Textarea
                  id="open-plaintext"
                  value={
                    reveal ? plaintext : isEnv ? maskEnv(plaintext) : "••••••••"
                  }
                  readOnly
                  spellCheck={false}
                  className="env-scrollbar field-sizing-fixed! h-64! max-h-64! min-h-64! resize-none overflow-auto bg-muted/30 font-mono text-[13px] leading-6"
                />
                <div className="flex flex-wrap gap-2">
                  <CopyButton tool="open" text={plaintext} />
                  <DownloadAction
                    tool="open"
                    data={plaintext}
                    filename={isEnv ? ".env" : "secret.txt"}
                    label="Download"
                  />
                </div>
              </CardContent>
            </Card>
          )}
        </div>
      )}

      {plaintext !== undefined && isEnv ? (
        <div className="mt-4 grid gap-4 lg:grid-cols-2">
          <EnvEditor
            tool="open"
            fileCount={2}
            id="open-existing"
            label="Merge into an existing .env"
            description="Optional. Paste or drop the .env you want to update."
            value={existing}
            onChange={setExisting}
          />
          <div className="grid min-w-0 gap-3">
            <div className="flex flex-wrap items-center gap-3 border bg-muted/30 p-3">
              <label htmlFor="open-winner" className="text-xs font-medium">
                On conflicts
              </label>
              <NativeSelect
                id="open-winner"
                value={winner}
                onChange={(event) =>
                  setWinner(event.target.value as typeof winner)
                }
              >
                <NativeSelectOption value="right">
                  Use the received value
                </NativeSelectOption>
                <NativeSelectOption value="left">
                  Keep my value
                </NativeSelectOption>
              </NativeSelect>
              {preview ? (
                <>
                  <Badge variant="outline">+ {preview.added.length} new</Badge>
                  <Badge variant="outline">
                    ~ {preview.changed.length} changed
                  </Badge>
                  <Badge variant="outline">= {preview.same.length} same</Badge>
                </>
              ) : null}
            </div>
            {preview?.changed.length ? (
              <p className="text-xs text-muted-foreground">
                Changed: {preview.changed.join(", ")}
              </p>
            ) : null}
            <OutputPanel
              tool="open"
              id="open-merged"
              label="Merged .env"
              description="Your comments and order stay; new variables go at the end."
              value={merged?.output ?? ""}
              filename=".env"
              error={merged?.error}
              errorTitle="Unable to merge"
            />
          </div>
        </div>
      ) : null}
    </ToolPage>
  )
}
