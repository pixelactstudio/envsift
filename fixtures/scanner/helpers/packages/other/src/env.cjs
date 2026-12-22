exports.must = function (name) {
  if (!(name in process.env)) throw new Error(name)
  return process.env[name]
}
