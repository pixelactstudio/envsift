import { useMemo, useState } from "react"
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
import { EnvEditor, OutputPanel, ToolPage } from "@/components/tool-ui"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card"
import { Input } from "@/components/ui/input"
import { SITE_CONFIG } from "@/constants/site"
import { countBucket, useAnalytics, variableCountBucket } from "@/lib/analytics"
import { buildHandoverChecklist, detectProviders } from "@/lib/handover"
import { seoHead } from "@/lib/seo"
import { analyticsErrorCode, errorMessage, loadCrypto } from "@/lib/share"
import { parseEnv } from "@envsift/core"

export const Route = createFileRoute("/handover")({
  head: () =>
    seoHead(
      "Client Project Handover — Encrypted .env and Checklist",
      "Hand a project over to a client: encrypt its .env to their GitHub SSH keys and generate a markdown checklist of accounts and keys to transfer or rotate.",
      "/handover",
      { kind: "tool" }
    ),
  component: HandoverPage,
})

type Result = { link: string; file: string; age: Uint8Array<ArrayBuffer> }

function HandoverPage() {
  const track = useAnalytics()
  const [source, setSource] = useState("")
  const [project, setProject] = useState("")
  const [entries, setEntries] = useState<RecipientEntry[]>([])
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const [result, setResult] = useState<Result>()
  const recipients = recipientsOf(entries)
  const clients = usersOf(entries)
  const variables = useMemo(() => parseEnv(source).entries.length, [source])
  const { providers } = useMemo(() => detectProviders(source), [source])
  const checklist = source.trim()
    ? buildHandoverChecklist({ source, project, clients })
    : ""

  async function encrypt() {
    setBusy(true)
    setError("")
    try {
      const crypto = await loadCrypto()
      const age = await crypto.encryptText(source, recipients)
      const envelope = {
        header: crypto.createHeader({
          to: clients,
          kind: "env",
          vars: variables,
        }),
        age,
      }
      setResult({
        link: crypto.envelopeLink(envelope, SITE_CONFIG.url),
        file: crypto.envelopeFile(envelope),
        age: new Uint8Array(age),
      })
      track("payload encrypted", {
        tool: "handover",
        recipient_count: countBucket(recipients.length),
        variable_count: variableCountBucket(variables),
      })
    } catch (caught) {
      setError(errorMessage(caught, "The file could not be encrypted."))
      track("tool error", {
        tool: "handover",
        error_code: analyticsErrorCode(caught, "encrypt_failed"),
      })
    } finally {
      setBusy(false)
    }
  }

  return (
    <ToolPage
      tool="handover"
      title="Project handover"
      description="Encrypt a project's .env to your client's GitHub SSH keys and generate a checklist of the accounts and keys to transfer or rotate."
    >
      <PrivacyNote>
        <li>The checklist lists variable names and providers, never values.</li>
      </PrivacyNote>
      <div className="grid gap-4 lg:grid-cols-2">
        <EnvEditor
          tool="handover"
          fileCount={1}
          id="handover-source"
          label="Project .env"
          description="Paste or drop the environment you are handing over."
          value={source}
          onChange={(value) => {
            setSource(value)
            setResult(undefined)
          }}
        />
        <div className="grid min-w-0 content-start gap-4">
          <RecipientPicker
            tool="handover"
            entries={entries}
            onChange={(next) => {
              setEntries(next)
              setResult(undefined)
            }}
            label="Client"
            description="The client's GitHub username. Every ed25519 and RSA key on the account can open the link."
          />
          <Card className="min-w-0">
            <CardHeader>
              <CardTitle>
                <label htmlFor="handover-project">Project name</label>
              </CardTitle>
              <CardDescription>Used as the checklist title.</CardDescription>
            </CardHeader>
            <CardContent>
              <Input
                id="handover-project"
                value={project}
                onChange={(event) => setProject(event.target.value)}
                placeholder="Acme storefront"
              />
              {providers.length ? (
                <div
                  className="mt-3 flex flex-wrap gap-1"
                  aria-label="Detected providers"
                >
                  {providers.map(({ provider }) => (
                    <Badge key={provider} variant="outline">
                      {provider}
                    </Badge>
                  ))}
                </div>
              ) : null}
            </CardContent>
          </Card>
        </div>
      </div>

      <div className="mt-4 flex flex-wrap items-center gap-3">
        <Button
          type="button"
          disabled={busy || !source.trim() || !recipients.length}
          onClick={() => void encrypt()}
        >
          <LockIcon data-icon="inline-start" />
          {busy ? "Encrypting…" : "Encrypt for the client"}
        </Button>
        {error ? (
          <p role="alert" className="text-xs text-destructive">
            {error}
          </p>
        ) : null}
      </div>

      <div className="mt-4 grid gap-4 lg:grid-cols-2">
        {result ? (
          <ShareResult
            tool="handover"
            id="handover-link"
            title="Encrypted environment"
            description="Send this link to the client. Only their keys can open it."
            link={result.link}
            file={result.file}
            age={result.age}
            filename="handover"
          />
        ) : null}
        <OutputPanel
          tool="handover"
          id="handover-checklist"
          label="Handover checklist"
          description="Markdown with names and providers only."
          value={checklist}
          filename="HANDOVER.md"
        />
      </div>
    </ToolPage>
  )
}
