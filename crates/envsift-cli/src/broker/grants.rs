//! Time-limited grants that let agents use an environment whose policy is `grant`.
//!
//! A person runs `envsift agent grant production --minutes 15` in their own terminal, or picks
//! "for 15 minutes" when a command asks. That writes a sealed record with an RFC 3339 expiry to
//! `<state>/grants/<project>/production.grant`. Grants are per project: `<project>` is a hash of
//! the path of the repository.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use envsift_core::time::iso_from_unix;
use serde::{Deserialize, Serialize};

use super::caller::Person;
use super::policy::canonical_env;
use super::seal::Seal;
use super::{project_base, project_key};
use crate::error::CliError;

/// Longest grant, in minutes (one day).
pub const MAX_MINUTES: u32 = 24 * 60;

/// File extension and kind of the sealed records.
const KIND: &str = "grant";

/// One grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    /// Environment the grant is for.
    pub env: String,
    /// Absolute path of the project.
    pub project: String,
    /// When the grant was made (RFC 3339, UTC).
    pub granted_at: String,
    /// When the grant ends (RFC 3339, UTC).
    pub expires_at: String,
}

impl Grant {
    /// Whether the grant is still valid at `now` (Unix seconds).
    pub fn is_active(&self, now: i64) -> bool {
        unix_from_iso(&self.expires_at).is_some_and(|expires| now < expires)
    }
}

/// The grants of one project.
#[derive(Debug, Clone)]
pub struct Grants {
    state: PathBuf,
    dir: PathBuf,
    project: String,
}

impl Grants {
    /// Grants of the project around `root`, stored under the state directory `state`.
    pub fn for_project(state: &Path, root: &Path) -> Self {
        Self::for_base(state, &project_base(root).to_string_lossy())
    }

    /// Grants of a project by its [`project_base`].
    pub fn for_base(state: &Path, project: &str) -> Self {
        Self {
            state: state.to_path_buf(),
            dir: state.join("grants").join(project_key(project)),
            project: project.to_owned(),
        }
    }

    /// Path of the grant file of `env`. `prod` and `production` are one environment.
    pub fn path(&self, env: &str) -> PathBuf {
        self.dir.join(format!("{}.{KIND}", canonical_env(env)))
    }

    /// Grants `env` for `minutes` from `now` (Unix seconds), replacing an earlier grant. Only a
    /// person can do this.
    pub fn grant(
        &self,
        _person: &Person,
        env: &str,
        minutes: u32,
        now: i64,
    ) -> Result<Grant, CliError> {
        let grant = Grant {
            env: canonical_env(env),
            project: self.project.clone(),
            granted_at: iso_from_unix(now),
            expires_at: iso_from_unix(now + i64::from(minutes) * 60),
        };
        Seal::open(&self.state)?.write(&self.path(env), KIND, &grant)?;
        Ok(grant)
    }

    /// The grant of `env` when envsift wrote it, it is for this project and it has not expired
    /// at `now`.
    pub fn active(&self, env: &str, now: i64) -> Option<Grant> {
        let path = self.path(env);
        if !path.is_file() {
            return None;
        }
        let grant: Grant = Seal::open(&self.state).ok()?.read(&path, KIND)?;
        let is_asked = grant.env == canonical_env(env) && grant.project == self.project;
        let valid = is_asked && grant.is_active(now);
        valid.then_some(grant)
    }

    /// Active grants, sorted by environment.
    pub fn list(&self, now: i64) -> Vec<Grant> {
        let envs = self.stored().into_iter().map(|name| canonical_env(&name));
        let envs: BTreeSet<String> = envs.collect();
        envs.iter()
            .filter_map(|env| self.active(env, now))
            .collect()
    }

    /// Removes the grant of `env`, or every grant of the project. Returns the environments
    /// whose grant files were removed.
    pub fn revoke(&self, env: Option<&str>) -> Result<Vec<String>, CliError> {
        let wanted = env.map(canonical_env);
        let mut removed = Vec::new();
        for name in self.stored() {
            let env = canonical_env(&name);
            if wanted.as_ref().is_some_and(|wanted| *wanted != env) {
                continue;
            }
            let path = self.dir.join(format!("{name}.{KIND}"));
            match fs::remove_file(&path) {
                Ok(()) => removed.push(env),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    let context = format!("removing {}", path.display());
                    return Err(CliError::io(context, error));
                }
            }
        }
        removed.sort();
        removed.dedup();
        Ok(removed)
    }

    /// The names of the grant files. Older versions have written `prod.grant` too.
    fn stored(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let env = name.strip_suffix(KIND)?.strip_suffix('.')?;
                Some(env.to_owned())
            })
            .collect()
    }
}

/// Minutes until `end` (RFC 3339, UTC). Not above 0 when that is over.
pub fn minutes_left(end: &str, now: i64) -> i64 {
    (unix_from_iso(end).map_or(0, |end| end - now) + 59) / 60
}

/// Parses `YYYY-MM-DDTHH:MM:SSZ` (UTC) into Unix seconds.
pub fn unix_from_iso(text: &str) -> Option<i64> {
    const TEMPLATE: &[u8] = b"0000-00-00T00:00:00Z";
    let bytes = text.as_bytes();
    let well_formed = bytes.len() == TEMPLATE.len()
        && bytes.iter().zip(TEMPLATE).all(|(&byte, &expected)| {
            if expected == b'0' {
                byte.is_ascii_digit()
            } else {
                byte == expected
            }
        });
    if !well_formed {
        return None;
    }
    let number = |start: usize, end: usize| text.get(start..end)?.parse::<i64>().ok();
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    let valid = (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour < 24
        && minute < 60
        && second < 60;
    if !valid {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_what_it_formats() {
        for unix in [0, 951_782_400, 1_700_000_000, 1_893_456_000, 4_102_444_799] {
            assert_eq!(unix_from_iso(&iso_from_unix(unix)), Some(unix));
        }
        assert_eq!(unix_from_iso("2026-13-01T00:00:00Z"), None);
        assert_eq!(unix_from_iso("2026-01-01 00:00:00Z"), None);
        assert_eq!(unix_from_iso("soon"), None);
        for (seconds, minutes) in [(900, 15), (841, 15), (1, 1), (0, 0), (-600, -9)] {
            let end = iso_from_unix(1_700_000_000 + seconds);
            assert_eq!(minutes_left(&end, 1_700_000_000), minutes, "{seconds}");
        }
    }

    #[test]
    fn grants_expire_and_can_be_revoked() {
        let state = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let grants = Grants::for_project(state.path(), project.path());
        let now = 1_900_000_000;
        assert_eq!(grants.active("production", now), None);

        let person = Person::for_tests();
        let grant = grants.grant(&person, "production", 15, now).unwrap();
        assert_eq!(grant.expires_at, iso_from_unix(now + 900));
        assert_eq!(grants.active("production", now + 899), Some(grant.clone()));
        assert_eq!(grants.active("production", now + 900), None);
        assert_eq!(grants.list(now), [grant]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(grants.path("production")).unwrap();
            assert_eq!(mode.permissions().mode() & 0o777, 0o600);
        }

        grants.grant(&person, "staging", 5, now).unwrap();
        assert_eq!(grants.revoke(Some("production")).unwrap(), ["production"]);
        let none: Vec<String> = grants.revoke(Some("production")).unwrap();
        assert_eq!(none, Vec::<String>::new());
        assert_eq!(grants.revoke(None).unwrap(), ["staging"]);
        assert_eq!(grants.list(now), Vec::<Grant>::new());
    }

    #[test]
    fn short_and_long_names_are_one_environment() {
        let state = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let grants = Grants::for_project(state.path(), project.path());
        let now = 1_900_000_000;
        grants.grant(&Person::for_tests(), "prod", 15, now).unwrap();
        // An older version wrote the short name.
        let file = grants.path("production");
        fs::copy(&file, file.with_file_name("prod.grant")).unwrap();

        for name in ["prod", "production"] {
            assert!(grants.active(name, now).is_some(), "{name}");
        }
        assert_eq!(grants.list(now).len(), 1);
        assert_eq!(grants.revoke(Some("staging")).unwrap(), [""; 0]);
        assert_eq!(grants.revoke(Some("prod")).unwrap(), ["production"]);
        assert_eq!(grants.stored(), Vec::<String>::new());
    }

    #[test]
    fn grants_are_per_project() {
        let state = tempfile::tempdir().unwrap();
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let now = 1_900_000_000;
        Grants::for_project(state.path(), first.path())
            .grant(&Person::for_tests(), "production", 15, now)
            .unwrap();
        let other = Grants::for_project(state.path(), second.path());
        assert_eq!(other.active("production", now), None);
    }

    #[test]
    fn ignores_grants_that_envsift_did_not_write() {
        let state = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let now = 1_900_000_000;
        let grants = Grants::for_project(state.path(), project.path());
        let person = Person::for_tests();
        let grant = grants.grant(&person, "staging", 15, now).unwrap();

        let by_hand = Grant {
            env: "production".into(),
            ..grant
        };
        let by_hand = serde_json::to_string(&by_hand).unwrap();
        let sealed = fs::read_to_string(grants.path("staging")).unwrap();
        let seal = sealed.lines().next().unwrap();
        for forged in [
            "{not json".to_owned(),
            by_hand.clone(),
            format!("{seal}\n{by_hand}\n"),
            // A real grant for another environment.
            sealed.clone(),
        ] {
            fs::write(grants.path("production"), &forged).unwrap();
            assert_eq!(grants.active("production", now), None, "{forged}");
        }
    }
}
