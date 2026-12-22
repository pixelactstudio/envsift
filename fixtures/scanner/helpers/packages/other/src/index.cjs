const { must } = require("./env.cjs")

function requireEnv(name) {
  return headers[name]
}

module.exports = { key: must("OTHER_KEY"), header: requireEnv("X_HEADER") } // reads: OTHER_KEY
