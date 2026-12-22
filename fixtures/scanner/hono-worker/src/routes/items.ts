import { drizzle } from "drizzle-orm/d1"
import type { Context } from "hono"

export const items = {
  async list(c: Context) {
    const db = drizzle(c.env.DB)
    const session = await load(c.env.SESSIONS, c.req.header("cookie"))
    const { API_KEY, COUNTER } = c.env // reads: API_KEY
    await c.env.JOBS.send({ session })
    return db.all(API_KEY, COUNTER, c.env.JOBS)
  },
}
