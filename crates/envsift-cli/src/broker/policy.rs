//! Which environments agents may use: `.envsift/agent.toml`.
//!
//! ```toml
//! [environments.development]
//! allow = "auto"   # use the values without asking
//!
//! [environments.production]
//! allow = "grant"  # only while a person's `envsift agent grant production` is active
//!
//! [environments.staging]
//! allow = "deny"   # never
//! ```
//!
//! Without a file (or for environments it does not list), development is `auto` and every other
//! environment needs a grant.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use envsift_crypto::team;
use serde::{Deserialize, Serialize};

use super::grants::{Grant, Grants};
use crate::error::CliError;
use crate::share::failed;
use crate::share::files::read_optional;

/// File name of the policy inside `.envsift`.
pub const FILE: &str = "agent.toml";

/// What agents may do with an environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Allow {
    /// Use the values without asking.
    Auto,
    /// Use the values only while a grant is active (or after approval over MCP).
    Grant,
    /// Never use the values.
    Deny,
}

impl Allow {
    /// Lowercase name, as in the policy file.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Grant => "grant",
            Self::Deny => "deny",
        }
    }
}

/// The default for an environment that the policy file does not list.
pub fn default_allow(env: &str) -> Allow {
    if env == team::DEFAULT_ENV {
        Allow::Auto
    } else {
        Allow::Grant
    }
}

#[derive(Debug, Deserialize)]
struct PolicyFile {
    #[serde(default)]
    environments: BTreeMap<String, EnvPolicy>,
}

#[derive(Debug, Deserialize)]
struct EnvPolicy {
    allow: Allow,
}

/// The agent policy of a project.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Policy {
    environments: BTreeMap<String, Allow>,
}

impl Policy {
    /// Path of the policy file under `root`.
    pub fn path(root: &Path) -> PathBuf {
        root.join(team::DIR).join(FILE)
    }

    /// Reads the policy of the project at `root`. A missing file gives the defaults.
    pub fn load(root: &Path) -> Result<Self, CliError> {
        match read_optional(&Self::path(root))? {
            Some(text) => Self::parse(&text),
            None => Ok(Self::default()),
        }
    }

    /// Parses the policy file.
    pub fn parse(text: &str) -> Result<Self, CliError> {
        let file: PolicyFile = toml::from_str(text).map_err(|error| {
            failed(
                "agent_policy",
                format!("{}/{FILE} is not valid: {error}", team::DIR),
            )
        })?;
        let environments = file
            .environments
            .into_iter()
            .map(|(env, policy)| (env, policy.allow))
            .collect();
        Ok(Self { environments })
    }

    /// What agents may do with `env`.
    pub fn allow(&self, env: &str) -> Allow {
        self.environments
            .get(env)
            .copied()
            .unwrap_or_else(|| default_allow(env))
    }
}

/// Why agents may use an environment right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// The policy allows it without asking.
    Auto,
    /// A person granted it until the grant expires.
    Granted(Grant),
}

/// Why agents may not use an environment right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The policy denies it.
    Denied,
    /// The policy needs a grant and none is active.
    NeedsGrant,
}

impl Refusal {
    /// Short name for the audit log.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::NeedsGrant => "needs-grant",
        }
    }

    /// Message for the user or the agent.
    pub fn message(self, env: &str) -> String {
        match self {
            Self::Denied => format!(
                "{}/{FILE} does not let agents use the {env} environment",
                team::DIR
            ),
            Self::NeedsGrant => format!(
                "the {env} environment needs a grant: a person has to run \
                 `envsift agent grant {env}` in their own terminal first"
            ),
        }
    }

    /// The error `envsift exec` stops with.
    pub fn into_error(self, env: &str) -> CliError {
        let kind = match self {
            Self::Denied => "agent_denied",
            Self::NeedsGrant => "agent_not_granted",
        };
        failed(kind, self.message(env))
    }
}

/// Checks whether agents may use `env` now.
pub fn authorize(policy: &Policy, grants: &Grants, env: &str, now: i64) -> Result<Access, Refusal> {
    match policy.allow(env) {
        Allow::Auto => Ok(Access::Auto),
        Allow::Deny => Err(Refusal::Denied),
        Allow::Grant => grants
            .active(env, now)
            .map(Access::Granted)
            .ok_or(Refusal::NeedsGrant),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DENY_PRODUCTION: &str = "[environments.production]\nallow = \"deny\"\n";

    #[test]
    fn defaults_to_auto_for_development_only() {
        let policy = Policy::default();
        assert_eq!(policy.allow("development"), Allow::Auto);
        assert_eq!(policy.allow("production"), Allow::Grant);
        assert_eq!(policy.allow("staging"), Allow::Grant);
    }

    #[test]
    fn reads_the_policy_file() {
        let text = "[environments.development]\nallow = \"deny\"\n\n\
                    [environments.preview]\nallow = \"auto\"\n";
        let policy = Policy::parse(text).unwrap();
        assert_eq!(policy.allow("development"), Allow::Deny);
        assert_eq!(policy.allow("preview"), Allow::Auto);
        assert_eq!(policy.allow("production"), Allow::Grant);
        let invalid = Policy::parse("[environments.x]\nallow = \"maybe\"\n");
        assert!(invalid.is_err());
        assert_eq!(Policy::parse("").unwrap(), Policy::default());
    }

    #[test]
    fn authorizes_with_grants() {
        let state = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let grants = Grants::for_project(state.path(), project.path());
        let policy = Policy::default();
        let now = 1_900_000_000;
        assert_eq!(
            authorize(&policy, &grants, "development", now),
            Ok(Access::Auto)
        );
        assert_eq!(
            authorize(&policy, &grants, "production", now),
            Err(Refusal::NeedsGrant)
        );
        let grant = grants.grant("production", 10, now).unwrap();
        assert_eq!(
            authorize(&policy, &grants, "production", now + 60),
            Ok(Access::Granted(grant))
        );
        assert_eq!(
            authorize(&policy, &grants, "production", now + 601),
            Err(Refusal::NeedsGrant)
        );
        let denied = Policy::parse(DENY_PRODUCTION).unwrap();
        assert_eq!(
            authorize(&denied, &grants, "production", now + 60),
            Err(Refusal::Denied)
        );
        let message = Refusal::NeedsGrant.message("production");
        assert!(message.contains("agent grant production"));
    }
}
