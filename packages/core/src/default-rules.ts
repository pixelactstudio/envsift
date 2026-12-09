import secretRulesData from "@envsift/rules/secret-rules.json"

import { loadSecretRules } from "./rules"

// Marked pure so bundles that never read the rules drop the JSON and skip
// compiling every pattern at startup.
const rules = /* @__PURE__ */ loadSecretRules(secretRulesData)

/** Secret rules shipped in `@envsift/rules`, compiled once. */
export const DEFAULT_SECRET_RULES = rules
