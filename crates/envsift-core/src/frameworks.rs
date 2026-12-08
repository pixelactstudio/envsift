//! Framework detection and env file load order.

/// Raw `packages/rules/frameworks.json`.
pub const FRAMEWORKS_JSON: &str = include_str!("../../../packages/rules/frameworks.json");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_frameworks_are_valid_json() {
        let frameworks: serde_json::Value = serde_json::from_str(FRAMEWORKS_JSON).unwrap();
        assert!(frameworks["frameworks"].is_array());
    }
}
