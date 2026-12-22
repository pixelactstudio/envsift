export function plural(count: number, word: string, many = `${word}s`) {
  return `${count} ${count === 1 ? word : many}`
}

export function location(file?: string, line?: number) {
  if (!file) return undefined
  return line ? `${file}:${line}` : file
}

/** An app's folder as a person reads it. */
export function appName(app: string) {
  return app === "." ? "root folder" : app
}

/** Single quotes: a report can come from somebody else, and people run this. */
export function setupCommand(app = ".") {
  if (app === ".") return "envsift setup"
  const word = /^[\w./@-]+$/.test(app)
    ? app
    : `'${app.replaceAll("'", `'\\''`)}'`
  return `envsift setup --app ${word}`
}

export function formatDate(value: string) {
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return value
  return date.toLocaleString("en", {
    dateStyle: "medium",
    timeStyle: "short",
  })
}

export function daysUntil(value: string, now = Date.now()) {
  const time = new Date(value).getTime()
  if (Number.isNaN(time)) return undefined
  return Math.ceil((time - now) / 86_400_000)
}
