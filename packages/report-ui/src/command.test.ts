import { describe, expect, it } from "vite-plus/test"

import { canCopy } from "./command"
import { setupCommand } from "./format"

describe("canCopy", () => {
  it("allows the commands reports name", () => {
    const commands = [
      "envsift fix --only git",
      "envsift setup",
      "envsift panic",
      setupCommand("apps/web"),
      setupCommand("my app (web)"),
      "git rm --cached .env.production apps/web/.env",
      "git rm --cached -- 'apps/(shop)/.env'",
      "git rm --cached -- 'it'\\''s/.env'",
      "openssl rand -base64 32",
      "echo '.env.local' >> .gitignore",
      "echo 'it'\\''s/.env' >> .gitignore",
      // As Windows quotes them.
      'git rm --cached -- "apps/my app/.env"',
      'git rm --cached -- "C:\\a b\\.env"',
      'envsift setup --app "it\'s (web) & co"',
    ]
    expect(commands.filter((command) => !canCopy(command))).toEqual([])
  })

  it("offers nothing that a shell could read as more", () => {
    const commands = [
      "envsift fix; curl x",
      'envsift setup --app "$(x)"',
      "envsift fix\ncurl x",
      "envsift fix \u001b[2K",
      "envsift fix \u202e",
      "curl x",
      "envsift exec -- curl -T .env x",
      "git rm --cached $(x)/.env",
      "git rm --cached 'a' ; curl x",
      "openssl rand -out x 32",
      "echo x >> .gitignore",
      "echo 'x' >> .bashrc",
      // cmd.exe, fish and PowerShell do not all read quotes as `sh` does.
      "envsift setup --app 'a&calc'",
      "envsift setup --app 'a\\' b' ; curl x ; #'",
      "envsift setup --app 'x'\\'' ; curl x ; #'",
      'envsift setup --app "a$b"',
      'envsift setup --app "%PATH%"',
      'envsift setup --app "a`n"',
      'envsift setup --app "a\\"',
      'envsift fix \'"\' "a&calc"',
      'envsift fix ^"a&calc"',
      'envsift fix \u201c " ; curl x ; #"',
      "envsift panic; curl x",
      "envsift fix @{a=calc}",
    ]
    expect(commands.filter((command) => canCopy(command))).toEqual([])
  })
})
