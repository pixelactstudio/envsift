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
  },
  "node": { "PORT": "3000" }
}
```

The values are what dotenv 16 reads.

`key-blocks/` has the same kind of cases for private keys and certificates that
nobody put in quotes. There the engines read less than dotenv on purpose: dotenv
takes the last line of a key, `dGFpbA==`, for a variable. No line of a key is a
name, and the variable that holds the key has an error on its first line.


- `entries` lists every assignment in file order, duplicates included. `line` is
  the 1-based line where the assignment starts.
- `issues` lists problems in the order the parser reports them. Messages are not
  part of the contract, only `severity`, `line` and `key` (omitted when the line
  has no valid key).
- `duplicateKeys` lists keys assigned more than once, in first-seen order.
- `node` lists what Node's `util.parseEnv` reads differently: the value, or `null` when it
  does not see the variable. Leave it out when Node agrees. A system test checks it.
