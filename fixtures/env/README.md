# Parser cases

Each `*.json` file is one `.env` parser case shared by the TypeScript engine
(`packages/core`) and the Rust engine (`crates/envsift-core`).

```json
{
  "name": "short description",
  "input": "raw .env text",
  "expected": {
    "entries": [{ "key": "PORT", "value": "3000", "line": 1 }],
    "issues": [{ "severity": "warning", "line": 2, "key": "PORT" }],
    "duplicateKeys": ["PORT"]
  }
}
```

- `entries` lists every assignment in file order, duplicates included. `line` is
  the 1-based line where the assignment starts.
- `issues` lists problems in the order the parser reports them. Messages are not
  part of the contract, only `severity`, `line` and `key` (omitted when the line
  has no valid key).
- `duplicateKeys` lists keys assigned more than once, in first-seen order.
