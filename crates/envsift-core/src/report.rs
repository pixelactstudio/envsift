//! Report model (`packages/rules/report.schema.json`).

use serde::{Deserialize, Serialize};

/// Report format version written by this crate.
pub const SCHEMA_VERSION: u32 = 1;

/// Raw `packages/rules/report.schema.json`.
pub const REPORT_SCHEMA_JSON: &str = include_str!("../../../packages/rules/report.schema.json");

/// Letter grade derived from the score.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Grade {
    A,
    B,
    C,
    D,
    F,
}

/// Overall score of a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Score {
    /// 0 to 100.
    pub value: u8,
    /// Letter grade.
    pub grade: Grade,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_matches_version() {
        let schema: serde_json::Value = serde_json::from_str(REPORT_SCHEMA_JSON).unwrap();
        let version = &schema["properties"]["schemaVersion"]["const"];
        assert_eq!(version, SCHEMA_VERSION);
    }
}
