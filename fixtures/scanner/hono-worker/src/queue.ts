import { env as shared, WorkerEntrypoint } from "cloudflare:workers"

export class Jobs extends WorkerEntrypoint<Env> {
  async run() {
    return fetch(this.env.HOOK_URL) // reads: HOOK_URL
  }
}

export default {
  async scheduled(event: ScheduledEvent, env: Env, ctx: ExecutionContext) {
    ctx.waitUntil(notify(env.SLACK_TOKEN, env.lower)) // reads: SLACK_TOKEN
    ctx.waitUntil(env.FILES.put("last", String(event.scheduledTime)))
  },
}
