//! Secret detection rules shared with the website.

/// Raw `packages/rules/secret-rules.json`.
pub const SECRET_RULES_JSON: &str = include_str!("../../../packages/rules/secret-rules.json");

/// Raw `packages/rules/known-vars.json`.
pub const KNOWN_VARS_JSON: &str = include_str!("../../../packages/rules/known-vars.json");

/// Version of the secret rules format this crate understands.
pub const SECRET_RULES_VERSION: u64 = 1;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_rules_are_valid_json() {
        let rules: serde_json::Value = serde_json::from_str(SECRET_RULES_JSON).unwrap();
        assert_eq!(rules["version"], SECRET_RULES_VERSION);
        assert!(rules["rules"].is_array());

        let known: serde_json::Value = serde_json::from_str(KNOWN_VARS_JSON).unwrap();
        assert!(known["variables"].is_array());
    }
}
