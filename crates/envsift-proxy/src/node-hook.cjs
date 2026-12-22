// Runs first in every Node.js process, so it must work in every version and never fail.
try {
  const https = require("https")
  const request = https.request
  https.request = function (options, ...rest) {
    if (
      options &&
      options.createConnection &&
      !options.agent &&
      options.headers &&
      options.headers.Upgrade === "websocket"
    ) {
      options = { ...options, createConnection: undefined }
    }
    return request.call(this, options, ...rest)
  }
} catch {
  // Node.js without TLS.
}

// Next.js 15 reads NODE_OPTIONS and passes only one of several `--require` on, or joins them into
// one path that does not exist. When someone else uses the option too, its processes get this file
// with `--import`. They run on this version of Node.js, so it can tell whether that is allowed.
if (
  /[\\/]next$/.test(process.argv[1] || "") &&
  process.allowedNodeEnvironmentFlags.has("--import")
) {
  const all = process.env.NODE_OPTIONS || ""
  const others = all.replace(
    /--require=("[^"]*proxy-node-hook\.cjs"|[^" ]*proxy-node-hook\.cjs)/g,
    ""
  )
  if (/(^| )(--require|-r)\b/.test(others)) {
    const file = require("url").pathToFileURL(__filename)
    const free = !/(^| )--import\b/.test(others)
    process.env.NODE_OPTIONS = others + (free ? ` --import=${file}` : "")
  }
}
