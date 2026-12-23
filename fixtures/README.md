# Fixtures

Cross-language test data. Every value here is fake and exists only for tests.
`.gitleaks.toml` allowlists this directory.

| Directory   | Contents                                                       |
| ----------- | -------------------------------------------------------------- |
| `env/`      | `.env` parser cases shared by `@envsift/core` and Rust         |
| `env/key-blocks/` | The same for private keys without quotes                       |
| `env-corpus/` | Whole env files we must read like Node's `util.parseEnv`     |
| `loaders/`  | What the real env file loaders read, and the scripts that ask them |
| `projects/` | Small sample projects for the scanner and framework detection  |
| `scanner/`  | Code whose comments say which variables each line reads        |
| `crypto/`   | Interop vectors for send/open (test-only keys)                 |
| `platforms/` | Answers of hosting platforms for `envsift drift`, after their public API docs |

Add a case once and run it from both languages. Never copy a real key or token
into this directory.
