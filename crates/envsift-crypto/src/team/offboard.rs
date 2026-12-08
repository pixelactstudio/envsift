//! The offboarding list printed when a member is removed: every variable they could read, with
//! a revoke link when the provider is known. Uses variable names only, never values.

use serde::Serialize;

/// Where to revoke a credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RevokeHint {
    /// Provider name, for example `Stripe`.
    pub provider: String,
    /// Page where the credential can be rotated or revoked.
    pub url: String,
}

/// Maps a variable name to a provider. The CLI implements it with the shared secret rules.
pub trait RevokeHints {
    /// A hint for `variable`, if its provider is known.
    fn hint(&self, variable: &str) -> Option<RevokeHint>;
}

/// No hints at all.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHints;

impl RevokeHints for NoHints {
    fn hint(&self, _variable: &str) -> Option<RevokeHint> {
        None
    }
}

/// One variable to rotate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OffboardingItem {
    /// Environment the variable lives in.
    pub environment: String,
    /// Variable name.
    pub variable: String,
    /// Where to revoke it, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoke: Option<RevokeHint>,
}

/// Builds the list from `(environment, variable names)` pairs.
pub fn offboarding_list(
    readable: &[(String, Vec<String>)],
    hints: &dyn RevokeHints,
) -> Vec<OffboardingItem> {
    readable
        .iter()
        .flat_map(|(environment, names)| {
            names.iter().map(move |variable| OffboardingItem {
                environment: environment.clone(),
                variable: variable.clone(),
                revoke: hints.hint(variable),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Stripe;

    impl RevokeHints for Stripe {
        fn hint(&self, variable: &str) -> Option<RevokeHint> {
            variable.contains("STRIPE").then(|| RevokeHint {
                provider: "Stripe".into(),
                url: "https://dashboard.stripe.com/apikeys".into(),
            })
        }
    }

    #[test]
    fn lists_every_readable_variable() {
        let readable = vec![
            ("development".to_owned(), vec!["STRIPE_KEY".to_owned()]),
            (
                "production".to_owned(),
                vec!["STRIPE_KEY".to_owned(), "DB".to_owned()],
            ),
        ];
        let list = offboarding_list(&readable, &Stripe);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].revoke.as_ref().unwrap().provider, "Stripe");
        assert_eq!(list[2].variable, "DB");
        assert_eq!(list[2].revoke, None);
        assert!(
            offboarding_list(&readable, &NoHints)
                .iter()
                .all(|item| item.revoke.is_none())
        );
    }
}
