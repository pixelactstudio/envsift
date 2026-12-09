//! Revoke links for the offboarding list, from the shared secret rules.
//!
//! Matching uses variable names only: a variable whose name contains a provider name as a
//! word (`STRIPE_SECRET_KEY` → Stripe) gets that provider's revoke URL.

use envsift_core::rules::SECRET_RULES_JSON;
use envsift_crypto::team::{RevokeHint, RevokeHints};
use serde::Deserialize;

#[derive(Deserialize)]
struct Rules {
    #[serde(default)]
    rules: Vec<Rule>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rule {
    provider: String,
    #[serde(default)]
    revoke_url: Option<String>,
}

/// Provider hints from `packages/rules/secret-rules.json`.
#[derive(Debug, Clone, Default)]
pub struct RulesHints {
    /// (name token, provider, revoke URL), first rule per provider wins.
    providers: Vec<(String, String, String)>,
}

impl RulesHints {
    /// Loads the embedded rules. Broken rules data gives no hints rather than an error.
    pub fn load() -> Self {
        Self::from_json(SECRET_RULES_JSON)
    }

    /// Builds hints from secret rules JSON.
    pub fn from_json(json: &str) -> Self {
        let Ok(rules) = serde_json::from_str::<Rules>(json) else {
            return Self::default();
        };
        let mut providers: Vec<(String, String, String)> = Vec::new();
        for rule in rules.rules {
            let Some(url) = rule.revoke_url else {
                continue;
            };
            let token: String = rule
                .provider
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .collect::<String>()
                .to_ascii_uppercase();
            if token.len() < 3 || providers.iter().any(|(existing, ..)| *existing == token) {
                continue;
            }
            providers.push((token, rule.provider, url));
        }
        Self { providers }
    }
}

impl RevokeHints for RulesHints {
    fn hint(&self, variable: &str) -> Option<RevokeHint> {
        let upper = variable.to_ascii_uppercase();
        self.providers
            .iter()
            .find(|(token, ..)| {
                upper.starts_with(token.as_str())
                    || upper.split('_').any(|part| part == token.as_str())
            })
            .map(|(_, provider, url)| RevokeHint {
                provider: provider.clone(),
                url: url.clone(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_provider_names_in_variable_names() {
        let json = r#"{"rules": [
            {"provider": "Stripe", "revokeUrl": "https://dashboard.stripe.com/apikeys"},
            {"provider": "Stripe", "revokeUrl": "https://other.example"},
            {"provider": "GitHub", "revokeUrl": "https://github.com/settings/tokens"},
            {"provider": "AWS"}
        ]}"#;
        let hints = RulesHints::from_json(json);
        let stripe = hints.hint("STRIPE_SECRET_KEY").unwrap();
        assert_eq!(stripe.url, "https://dashboard.stripe.com/apikeys");
        assert_eq!(hints.hint("MY_GITHUB_TOKEN").unwrap().provider, "GitHub");
        assert!(hints.hint("AWS_ACCESS_KEY_ID").is_none());
        assert!(hints.hint("DATABASE_URL").is_none());
        assert!(RulesHints::from_json("nope").hint("STRIPE_KEY").is_none());
    }

    #[test]
    fn loads_the_embedded_rules() {
        let hints = RulesHints::load();
        assert!(hints.hint("STRIPE_SECRET_KEY").is_some());
    }
}
