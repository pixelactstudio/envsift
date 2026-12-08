const apiUrl = import.meta.env.VITE_API_URL;
const mode = import.meta.env.MODE;
const { VITE_SENTRY_DSN, DEV } = import.meta.env;
const token = import.meta.env.API_TOKEN;

console.log(apiUrl, mode, VITE_SENTRY_DSN, DEV, token);
