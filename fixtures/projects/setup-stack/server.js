const port = process.env.PORT;
const database = process.env.DATABASE_URL;
const redis = process.env.REDIS_URL;
const session = process.env.SESSION_SECRET;
const smtp = process.env.SMTP_PORT;
const sentry = process.env.SENTRY_DSN;
const stripe = process.env.STRIPE_SECRET_KEY;

module.exports = { port, database, redis, session, smtp, sentry, stripe };
