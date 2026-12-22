import { useState } from "react"
import type { ReactNode } from "react"
import type { Recipient, SkippedKey } from "@envsift/crypto"
import {
  DownloadIcon,
  KeyRoundIcon,
  ShieldCheckIcon,
  UserPlusIcon,
  XIcon,
} from "lucide-react"

import { CopyButton } from "@/components/tool-ui"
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
import { countBucket, useAnalytics } from "@/lib/analytics"
import type { ToolName } from "@/lib/analytics"
import {
  downloadBlob,
  errorMessage,
  isCryptoError,
  loadCrypto,
} from "@/lib/share"

export type RecipientEntry = {
  id: string
  label: string
  user?: string
  avatarUrl?: string
  recipients: Recipient[]
  skipped: SkippedKey[]
}

export function recipientsOf(entries: readonly RecipientEntry[]) {
  return entries.flatMap((entry) => entry.recipients)
}

export function usersOf(entries: readonly RecipientEntry[]) {
  return entries.flatMap((entry) => (entry.user ? [entry.user] : []))
}

export function PrivacyNote({ children }: { children?: ReactNode }) {
  return (
    <section
      aria-labelledby="privacy-note"
      className="mb-6 border border-primary/30 bg-primary/5 p-4"
    >
      <div className="flex items-center gap-2">
        <ShieldCheckIcon className="size-4 text-primary" />
        <h2 id="privacy-note" className="text-sm font-semibold">
          How this stays private
        </h2>
      </div>
      <ul className="mt-2 grid gap-1 text-xs/relaxed text-muted-foreground">
        <li>
          Encryption and decryption run in this tab, using the open age format.
        </li>
        <li>
          The encrypted payload sits after the # in the link. Browsers never
          send that part to any server, including ours.
        </li>
        <li>
          To find public keys, this page asks GitHub about the usernames it
          shows.
        </li>
        <li>
          Analytics only counts actions. Values, usernames, keys, and
          fingerprints are never sent.
        </li>
        {children}
      </ul>
    </section>
  )
}

function skippedNote(skipped: readonly SkippedKey[]) {
  const types = [...new Set(skipped.map(({ type }) => type))].join(", ")
  const plural = skipped.length === 1 ? "" : "s"
  return `Skipped ${skipped.length} unsupported key${plural} (${types}).`
}

function keyType(recipient: Recipient) {
  return recipient.kind === "age" ? "age" : recipient.key.type
}

export function RecipientPicker({
  tool,
  entries,
  onChange,
  label = "Recipients",
  description = "GitHub usernames, SSH public keys, or age public keys.",
}: {
  tool: ToolName
  entries: readonly RecipientEntry[]
  onChange: (entries: RecipientEntry[]) => void
  label?: string
  description?: string
}) {
  const track = useAnalytics()
  const [input, setInput] = useState("")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const inputId = `${tool}-recipient`

  async function add() {
    const value = input.trim()
    if (!value || busy) return
    setBusy(true)
    setError("")
    try {
      const crypto = await loadCrypto()
      let entry: RecipientEntry
      if (/^(ssh-|age1)/.test(value)) {
        const recipient = crypto.parseRecipient(value)
        entry = {
          id: recipient.fingerprint,
          label: recipient.kind === "age" ? "age public key" : "SSH public key",
          recipients: [recipient],
          skipped: [],
        }
      } else {
        const user = await crypto.lookupGitHubUser(value)
        entry = {
          id: `github:${user.user.toLowerCase()}`,
          label: `@${user.user}`,
          user: user.user,
          avatarUrl: user.avatarUrl,
          recipients: user.recipients,
          skipped: user.skipped,
        }
      }
      track("recipient added", {
        tool,
        result: entry.recipients.length ? "found" : "no_keys",
        key_count: countBucket(entry.recipients.length),
      })
      if (!entry.recipients.length) {
        setError(
          `${entry.label} has no ed25519 or RSA keys on GitHub. Ask them to add one, or paste an age public key.`
        )
        return
      }
      onChange([...entries.filter(({ id }) => id !== entry.id), entry])
      setInput("")
    } catch (caught) {
      setError(errorMessage(caught, "That recipient could not be added."))
      track("recipient added", {
        tool,
        result: isCryptoError(caught, "github_not_found")
          ? "not_found"
          : "failure",
        key_count: "0",
      })
    } finally {
      setBusy(false)
    }
  }

  return (
    <Card className="min-w-0">
      <CardHeader>
        <CardTitle>
          <label htmlFor={inputId}>{label}</label>
        </CardTitle>
        <CardDescription>{description}</CardDescription>
      </CardHeader>
      <CardContent className="space-y-3">
        <form
          className="flex gap-2"
          onSubmit={(event) => {
            event.preventDefault()
            void add()
          }}
        >
          <Input
            id={inputId}
            value={input}
            onChange={(event) => setInput(event.target.value)}
            placeholder="octocat, ssh-ed25519 AAAA…, or age1…"
            autoComplete="off"
            spellCheck={false}
          />
          <Button
            type="submit"
            variant="outline"
            disabled={busy || !input.trim()}
          >
            <UserPlusIcon data-icon="inline-start" />
            {busy ? "Looking up…" : "Add"}
          </Button>
        </form>
        {error ? (
          <p role="alert" className="text-xs text-destructive">
            {error}
          </p>
        ) : null}
        {entries.length ? (
          <ul className="grid gap-2" aria-label="Recipients">
            {entries.map((entry) => (
              <li
                key={entry.id}
                className="flex min-w-0 items-start gap-3 border p-3"
              >
                {entry.avatarUrl ? (
                  <img
                    src={entry.avatarUrl}
                    alt=""
                    className="size-8 shrink-0 bg-muted"
                    loading="lazy"
                    referrerPolicy="no-referrer"
                  />
                ) : (
                  <span className="grid size-8 shrink-0 place-items-center border bg-muted">
                    <KeyRoundIcon className="size-4" />
                  </span>
                )}
                <div className="min-w-0 flex-1">
                  <p className="text-sm font-medium">{entry.label}</p>
                  <ul className="mt-1 grid gap-1">
                    {entry.recipients.map((recipient) => (
                      <li
                        key={recipient.fingerprint}
                        className="flex min-w-0 items-center gap-2"
                      >
                        <Badge variant="outline">{keyType(recipient)}</Badge>
                        <code
                          className="block truncate font-mono text-[11px] text-muted-foreground"
                          title={recipient.fingerprint}
                        >
                          {recipient.fingerprint}
                        </code>
                      </li>
                    ))}
                  </ul>
                  {entry.skipped.length ? (
                    <p className="mt-1 text-[11px] text-muted-foreground">
                      {skippedNote(entry.skipped)}
                    </p>
                  ) : null}
                </div>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  aria-label={`Remove ${entry.label}`}
                  onClick={() =>
                    onChange(entries.filter(({ id }) => id !== entry.id))
                  }
                >
                  <XIcon />
                </Button>
              </li>
            ))}
          </ul>
        ) : null}
      </CardContent>
    </Card>
  )
}

export function DownloadAction({
  tool,
  data,
  filename,
  type = "text/plain",
  label,
}: {
  tool: ToolName
  data: BlobPart
  filename: string
  type?: string
  label: string
}) {
  const track = useAnalytics()

  return (
    <Button
      type="button"
      variant="outline"
      size="sm"
      onClick={() => {
        downloadBlob(data, filename, type)
        track("output downloaded", { tool })
      }}
    >
      <DownloadIcon data-icon="inline-start" />
      {label}
    </Button>
  )
}

/** Chat apps split or cut very long messages. */
const LONG_LINK = 4000

export function LongLinkNote({
  link,
  advice,
}: {
  link: string
  advice: string
}) {
  if (link.length <= LONG_LINK) return null
  return (
    <p className="text-xs text-amber-700 dark:text-amber-400">
      This link is {link.length.toLocaleString("en")} characters long, and some
      chat apps cut links that long. {advice}
    </p>
  )
}

export function ShareResult({
  tool,
  id,
  title,
  description,
  link,
  file,
  age,
  filename,
  children,
}: {
  tool: ToolName
  id: string
  title: string
  description: string
  link: string
  file: string
  /** Left out when the payload says more than a raw age file can hold. */
  age?: Uint8Array<ArrayBuffer>
  filename: string
  children?: ReactNode
}) {
  return (
    <Card className="min-w-0">
      <CardHeader>
        <CardTitle>
          <label htmlFor={id}>{title}</label>
        </CardTitle>
        <CardDescription>{description}</CardDescription>
        <CardAction className="flex gap-2">
          <CopyButton tool={tool} text={link} label="Copy link" />
        </CardAction>
      </CardHeader>
      <CardContent className="space-y-3">
        <Textarea
          id={id}
          value={link}
          readOnly
          spellCheck={false}
          className="env-scrollbar field-sizing-fixed! h-28! max-h-28! min-h-28! resize-none overflow-auto bg-muted/30 font-mono text-[13px] leading-6"
        />
        <LongLinkNote link={link} advice="Send the .envsift file instead." />
        <div className="flex flex-wrap gap-2">
          <DownloadAction
            tool={tool}
            data={file}
            filename={`${filename}.envsift`}
            label="Download .envsift"
          />
          {age ? (
            <DownloadAction
              tool={tool}
              data={age}
              filename={`${filename}.age`}
              type="application/octet-stream"
              label="Download .age"
            />
          ) : null}
        </div>
        {children}
      </CardContent>
    </Card>
  )
}
