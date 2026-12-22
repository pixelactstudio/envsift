# Env file corpus

Whole env files in the style of real projects, with fake values. Unlike the cases in
`fixtures/env`, they have no expected output: `crates/envsift-cli/tests/system_dotenv.rs` reads
each one with our parser and with Node's `util.parseEnv` and expects the same variables.

Put lines that Node reads differently on purpose into a case with a `node` field instead.
