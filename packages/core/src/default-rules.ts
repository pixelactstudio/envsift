import secretRulesData from "@envsift/rules/secret-rules.json"

import { loadSecretRules } from "./rules"

/** Secret rules shipped in `@envsift/rules`, compiled once. */
export const DEFAULT_SECRET_RULES = loadSecretRules(secretRulesData)
