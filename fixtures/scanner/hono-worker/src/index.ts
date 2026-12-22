import { Hono } from "hono"
import { env } from "hono/adapter"
import { jwt } from "hono/jwt"
import { items } from "./routes/items"

type Bindings = {
  DB: D1Database
  JWT_SECRET: string
}

const app = new Hono<{ Bindings: Bindings }>()
app.use("/api/*", (c, next) => jwt({ secret: c.env.JWT_SECRET })(c, next)) // reads: JWT_SECRET
app.get("/origins", (c) => c.json(c.env.ORIGINS.split(","))) // reads: ORIGINS
app.get("/site", (c) => {
  const { SITE_NAME } = env<{ SITE_NAME: string }>(c) // reads: SITE_NAME
  return c.text(SITE_NAME)
})
app.route("/items", items)
export default app
