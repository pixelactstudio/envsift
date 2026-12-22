import { describe, expect, it } from "vite-plus/test"

import { setupCommand } from "./format"

describe("setupCommand", () => {
  it("keeps a shell from reading an app name as anything but a name", () => {
    expect(setupCommand()).toBe("envsift setup")
    expect(setupCommand("apps/web")).toBe("envsift setup --app apps/web")
    expect(setupCommand("$(id) it's")).toBe(
      "envsift setup --app '$(id) it'\\''s'"
    )
  })
})
