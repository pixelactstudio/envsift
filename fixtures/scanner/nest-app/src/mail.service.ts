import { Injectable } from "@nestjs/common"
import type { ConfigService } from "@nestjs/config"
import type { Cache } from "./cache"

@Injectable()
export class MailService {
  constructor(
    private readonly settings: ConfigService<Env, true>,
    private readonly cache: Cache,
  ) {}

  async send(to: string) {
    const key = this.settings.get("RESEND_API_KEY", { infer: true }) // reads: RESEND_API_KEY
    const template = await this.cache.get("WELCOME_MAIL")
    return deliver(key, to, template)
  }
}
