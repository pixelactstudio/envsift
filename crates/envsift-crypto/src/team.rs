//! Team mode: values encrypted with a per-environment data key, wrapped for every member.

/// Prefix of an encrypted value in `.envsift/<environment>.env`.
pub const VALUE_PREFIX: &str = "enc:v1:";

/// Additional authenticated data that binds a ciphertext to its environment and variable.
pub fn associated_data(environment: &str, variable: &str) -> String {
    format!("envsift:v1:{environment}:{variable}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binds_environment_and_variable() {
        assert_eq!(
            associated_data("production", "DATABASE_URL"),
            "envsift:v1:production:DATABASE_URL"
        );
    }
}
