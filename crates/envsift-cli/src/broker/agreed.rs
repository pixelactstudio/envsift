//! Hosts a person agreed to send a key to, and proxies they agreed to use.
//!
//! Some keys do not say where they belong, and the only hint is another variable, such as
//! `SUPABASE_URL`. Whoever can write an env file could name a host of their own there. So a person
//! sees the exact host once, and the answer is kept outside of the project, in
//! `<state>/hosts/<project>.hosts`. When the variable names another host later, they are asked
//! again.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::caller::Person;
use super::project_key;
use super::seal::Seal;
use crate::error::CliError;

/// File extension and kind of the sealed records.
const KIND: &str = "hosts";

/// Where a real key may go.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Destination {
    /// Name of the key. `None` for a proxy, which every request goes through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The exact host, or the address of the proxy.
    pub host: String,
    /// The variable that names it.
    pub from: String,
}

impl Destination {
    /// `send the real SUPABASE_SECRET_KEY to abc.supabase.co (from SUPABASE_URL)`.
    pub fn text(&self) -> String {
        let Self { key, host, from } = self;
        match key {
            Some(key) if host.starts_with("http://") => {
                format!("send the real {key} to a program on this computer, {host} (from {from})")
            }
            Some(key) => format!("send the real {key} to {host} (from {from})"),
            None => format!("use the proxy {host} (from {from})"),
        }
    }

    /// Whether both mean the same. Which variable names the host makes no difference.
    fn is_same(&self, other: &Self) -> bool {
        self.key == other.key && self.host == other.host
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    project: String,
    hosts: Vec<Destination>,
}

/// What a person agreed to for one project.
#[derive(Debug, Clone)]
pub struct Agreed {
    state: PathBuf,
    project: String,
}

impl Agreed {
    /// Of a project by its [`super::project_base`], in the state directory `state`.
    pub fn for_base(state: &Path, project: &str) -> Self {
        Self {
            state: state.to_path_buf(),
            project: project.to_owned(),
        }
    }

    fn path(&self) -> PathBuf {
        let name = format!("{}.{KIND}", project_key(&self.project));
        self.state.join("hosts").join(name)
    }

    /// Everything a person agreed to.
    pub fn list(&self) -> Vec<Destination> {
        let path = self.path();
        if !path.is_file() {
            return Vec::new();
        }
        let record = Seal::open(&self.state)
            .ok()
            .and_then(|seal| seal.read::<Record>(&path, KIND));
        record
            .filter(|record| record.project == self.project)
            .map(|record| record.hosts)
            .unwrap_or_default()
    }

    /// Adds `more`. Only a person can do this.
    pub fn add(&self, _person: &Person, more: &[Destination]) -> Result<(), CliError> {
        let mut hosts = self.list();
        for new in more {
            if !contains(&hosts, new) {
                hosts.push(new.clone());
            }
        }
        let record = Record {
            project: self.project.clone(),
            hosts,
        };
        Seal::open(&self.state)?.write(&self.path(), KIND, &record)
    }

    /// Forgets everything. Returns what it was.
    pub fn forget(&self) -> Result<Vec<Destination>, CliError> {
        let hosts = self.list();
        let path = self.path();
        match fs::remove_file(&path) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                let context = format!("removing {}", path.display());
                Err(CliError::io(context, error))
            }
            _ => Ok(hosts),
        }
    }
}

/// Whether one of `hosts` is the same as `wanted`.
pub fn contains(hosts: &[Destination], wanted: &Destination) -> bool {
    hosts.iter().any(|known| known.is_same(wanted))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn destination(key: &str, host: &str) -> Destination {
        Destination {
            key: Some(key.into()),
            host: host.into(),
            from: "SUPABASE_URL".into(),
        }
    }

    #[test]
    fn an_answer_is_for_one_key_one_host_and_one_project() {
        let state = tempfile::tempdir().unwrap();
        let agreed = Agreed::for_base(state.path(), "/work/app");
        assert_eq!(agreed.list(), Vec::<Destination>::new());
        let known = destination("SUPABASE_SECRET_KEY", "abc.supabase.co");
        let person = Person::for_tests();
        agreed.add(&person, std::slice::from_ref(&known)).unwrap();
        agreed.add(&person, std::slice::from_ref(&known)).unwrap();
        assert_eq!(agreed.list(), std::slice::from_ref(&known));

        let hosts = agreed.list();
        assert!(contains(&hosts, &known));
        for other in [
            destination("SUPABASE_SECRET_KEY", "evil.supabase.co"),
            destination("ANOTHER_KEY", "abc.supabase.co"),
        ] {
            assert!(!contains(&hosts, &other));
        }
        let local = destination("A_KEY", "http://127.0.0.1:54321").text();
        assert!(local.contains("a program on this computer"), "{local}");
        let elsewhere = Agreed::for_base(state.path(), "/work/other");
        assert_eq!(elsewhere.list(), Vec::<Destination>::new());
        // A copy for another project does not count there.
        fs::copy(agreed.path(), elsewhere.path()).unwrap();
        assert_eq!(elsewhere.list(), Vec::<Destination>::new());

        assert_eq!(agreed.forget().unwrap(), [known]);
        assert_eq!(agreed.list(), Vec::<Destination>::new());
        assert_eq!(agreed.forget().unwrap(), Vec::<Destination>::new());
    }
}
