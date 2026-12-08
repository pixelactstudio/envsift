//! `.envsift/team.toml`: who can read which environment.
//!
//! ```toml
//! version = 1
//!
//! [members]
//! alice = ["development", "production"]
//! ci = { envs = ["production"], age = "age1...", github = false }
//! ```
//!
//! A member is a GitHub user unless `github = false` (for example a CI machine with only an age
//! recipient). Keys live in `keys.lock`, not here.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::Deserialize;

use crate::error::{Error, Result};

/// File name inside `.envsift`.
pub const FILE: &str = "team.toml";

/// Format version written to the file.
pub const VERSION: u32 = 1;

/// One member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// GitHub username, or a free name for non-GitHub members.
    pub name: String,
    /// Environments the member can read, sorted.
    pub envs: Vec<String>,
    /// Extra age recipient given with `team add --age`.
    pub age: Option<String>,
    /// Whether the member's keys come from GitHub.
    pub github: bool,
}

impl Member {
    /// Whether the member can read `env`.
    pub fn can_read(&self, env: &str) -> bool {
        self.envs.iter().any(|name| name == env)
    }
}

/// The parsed file. Members are sorted by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TeamConfig {
    members: Vec<Member>,
}

#[derive(Deserialize)]
struct RawConfig {
    #[serde(default)]
    version: Option<u32>,
    #[serde(default)]
    members: BTreeMap<String, RawMember>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawMember {
    Envs(Vec<String>),
    Detailed(RawDetails),
}

#[derive(Deserialize)]
struct RawDetails {
    #[serde(default)]
    envs: Vec<String>,
    #[serde(default)]
    age: Option<String>,
    #[serde(default)]
    github: Option<bool>,
}

/// Whether `name` can be a member name: 1 to 39 of `[A-Za-z0-9_-]`, not starting with `-`.
pub fn is_valid_member_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 39
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Whether `name` can be an environment name: 1 to 32 of `[A-Za-z0-9_-]`, starting with a
/// letter or digit.
pub fn is_valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl TeamConfig {
    /// Parses `team.toml`. `file` names the file in errors.
    pub fn parse(text: &str, file: &str) -> Result<Self> {
        let invalid = |reason: String| Error::InvalidTeamFile {
            file: file.to_owned(),
            reason,
        };
        let raw: RawConfig = toml::from_str(text).map_err(|error| invalid(error.to_string()))?;
        if let Some(version) = raw.version.filter(|version| *version != VERSION) {
            return Err(invalid(format!("unsupported version {version}")));
        }
        let mut config = Self::default();
        for (name, raw_member) in raw.members {
            if !is_valid_member_name(&name) {
                return Err(invalid(format!("invalid member name `{name}`")));
            }
            let member = match raw_member {
                RawMember::Envs(envs) => Member {
                    name,
                    envs,
                    age: None,
                    github: true,
                },
                RawMember::Detailed(details) => Member {
                    name,
                    envs: details.envs,
                    age: details.age,
                    github: details.github.unwrap_or(true),
                },
            };
            if let Some(env) = member.envs.iter().find(|env| !is_valid_env_name(env)) {
                return Err(invalid(format!("invalid environment name `{env}`")));
            }
            config.upsert(member);
        }
        Ok(config)
    }

    /// The file text.
    pub fn render(&self) -> String {
        let mut text = String::from(
            "# EnvSift team mode: who can read which environment.\n\
             # Keys are pinned in keys.lock. Change members with `envsift team add|remove`.\n",
        );
        let _ = writeln!(text, "version = {VERSION}\n\n[members]");
        for member in &self.members {
            let envs = toml_array(&member.envs);
            if member.age.is_none() && member.github {
                let _ = writeln!(text, "{} = {envs}", member.name);
                continue;
            }
            let mut fields = vec![format!("envs = {envs}")];
            if let Some(age) = &member.age {
                fields.push(format!("age = {}", toml_string(age)));
            }
            if !member.github {
                fields.push("github = false".to_owned());
            }
            let _ = writeln!(text, "{} = {{ {} }}", member.name, fields.join(", "));
        }
        text
    }

    /// All members, sorted by name.
    pub fn members(&self) -> &[Member] {
        &self.members
    }

    /// The member called `name`.
    pub fn member(&self, name: &str) -> Option<&Member> {
        self.members.iter().find(|member| member.name == name)
    }

    /// Adds or replaces a member. Environments are sorted and deduplicated.
    pub fn upsert(&mut self, mut member: Member) {
        member.envs.sort();
        member.envs.dedup();
        match self
            .members
            .binary_search_by(|existing| existing.name.cmp(&member.name))
        {
            Ok(index) => self.members[index] = member,
            Err(index) => self.members.insert(index, member),
        }
    }

    /// Removes a member and returns it.
    pub fn remove(&mut self, name: &str) -> Option<Member> {
        let index = self.members.iter().position(|member| member.name == name)?;
        Some(self.members.remove(index))
    }

    /// Members who can read `env`.
    pub fn readers(&self, env: &str) -> Vec<&Member> {
        self.members
            .iter()
            .filter(|member| member.can_read(env))
            .collect()
    }
}

/// A TOML basic string.
pub(crate) fn toml_string(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for c in value.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(quoted, "\\u{:04X}", u32::from(c));
            }
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

fn toml_array(values: &[String]) -> String {
    let items: Vec<String> = values.iter().map(|value| toml_string(value)).collect();
    format!("[{}]", items.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(name: &str, envs: &[&str]) -> Member {
        Member {
            name: name.to_owned(),
            envs: envs.iter().map(|env| (*env).to_owned()).collect(),
            age: None,
            github: true,
        }
    }

    #[test]
    fn parses_both_member_forms() {
        let text = r#"
version = 1

[members]
alice = ["production", "development"]
ci = { envs = ["production"], age = "age1xyz", github = false }
"#;
        let config = TeamConfig::parse(text, "team.toml").unwrap();
        let alice = config.member("alice").unwrap();
        assert_eq!(alice.envs, ["development", "production"]);
        assert!(alice.github);
        let ci = config.member("ci").unwrap();
        assert_eq!(ci.age.as_deref(), Some("age1xyz"));
        assert!(!ci.github);
        assert_eq!(config.readers("production").len(), 2);
        assert_eq!(config.readers("development").len(), 1);
    }

    #[test]
    fn render_round_trips() {
        let mut config = TeamConfig::default();
        config.upsert(member("bob", &["development"]));
        config.upsert(Member {
            name: "ci".into(),
            envs: vec!["production".into()],
            age: Some("age1\"odd\\".into()),
            github: false,
        });
        config.upsert(member(
            "alice",
            &["production", "development", "production"],
        ));
        let text = config.render();
        assert!(text.contains("alice = [\"development\", \"production\"]"));
        assert_eq!(TeamConfig::parse(&text, "team.toml").unwrap(), config);
        let names: Vec<&str> = config.members().iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["alice", "bob", "ci"]);
    }

    #[test]
    fn rejects_bad_files() {
        for bad in [
            "version = 2",
            "[members]\n\"a b\" = [\"development\"]",
            "[members]\nalice = [\"../x\"]",
            "[members]\nalice = 3",
            "not toml",
        ] {
            assert!(TeamConfig::parse(bad, "team.toml").is_err(), "{bad}");
        }
        let empty = TeamConfig::parse("", "team.toml").unwrap();
        assert_eq!(empty.members(), &[] as &[Member]);
    }

    #[test]
    fn removes_members() {
        let mut config = TeamConfig::default();
        config.upsert(member("alice", &["development"]));
        assert!(config.remove("alice").is_some());
        assert!(config.remove("alice").is_none());
    }

    #[test]
    fn validates_names() {
        assert!(is_valid_env_name("development"));
        assert!(is_valid_env_name("staging-2"));
        assert!(!is_valid_env_name("-x"));
        assert!(!is_valid_env_name("a.b"));
        assert!(!is_valid_env_name("a:b"));
        assert!(is_valid_member_name("ci_bot"));
        assert!(!is_valid_member_name("a b"));
    }
}
