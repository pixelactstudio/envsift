//! GitHub public key lookup.

/// Base URL of the GitHub REST API.
pub const API_BASE: &str = "https://api.github.com";

/// URL that lists a user's public SSH keys.
pub fn keys_url(user: &str) -> String {
    format!("{API_BASE}/users/{user}/keys")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_the_keys_url() {
        assert_eq!(
            keys_url("octocat"),
            "https://api.github.com/users/octocat/keys"
        );
    }
}
