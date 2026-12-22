//! The allow file: which package may read which variable.
//!
//! `envsift trace --save` writes it and `--check` fails on anything it does not list, so a
//! dependency update that starts reading more shows up in CI.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

use envsift_core::trace::{Access, Runtime};
use serde::{Deserialize, Serialize};

use crate::error::CliError;
use crate::share::files::write_public;

/// Where the allow file lives unless a path is given.
pub const DEFAULT_ALLOW_FILE: &str = ".envsift/packages.toml";

/// Entry that lets a package see every variable: list them, or open an env file.
const ANY: &str = "*";

/// Prefix of an entry that lets a package start a program with secrets.
const RUN: &str = "run:";

/// Version of the file format.
const VERSION: u32 = 1;

const HEADER: &str = "\
# Which package may read which variable. `envsift trace --check` fails on anything
# else; `--save` adds what a run did. \"*\" lets a package see them all, and
# \"run:NAME\" lets it start the program NAME with secrets.
# Saving rewrites this file, so comments are not kept.
";

/// Package name to the variables it may read.
type Packages = BTreeMap<String, BTreeSet<String>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllowFile {
    version: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    npm: Packages,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    python: Packages,
}

impl Default for AllowFile {
    fn default() -> Self {
        Self {
            version: VERSION,
            npm: Packages::new(),
            python: Packages::new(),
        }
    }
}

impl AllowFile {
    /// Reads the file at `path`; none when there is no such file.
    pub fn read(path: &Path) -> Result<Option<Self>, CliError> {
        let shown = path.display();
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(CliError::io(format!("could not read {shown}"), error)),
        };
        match Self::parse(&text) {
            Ok(file) => Ok(Some(file)),
            Err(problem) => Err(CliError::Usage(format!("{shown} {problem}"))),
        }
    }

    fn parse(text: &str) -> Result<Self, String> {
        let file: Self = match toml::from_str(text) {
            Ok(file) => file,
            Err(error) => {
                // The whole error quotes the line, which must not show when the file is not what it
                // should be and holds values.
                let before = error.span().and_then(|span| text.get(..span.start));
                let line = before.map_or(0, |before| before.matches('\n').count()) + 1;
                let problem = error.message();
                return Err(format!("is not a valid allow file: line {line}: {problem}"));
            }
        };
        if file.version == VERSION {
            Ok(file)
        } else {
            let found = file.version;
            Err(format!(
                "has version {found}; this envsift reads version {VERSION}"
            ))
        }
    }

    /// Writes the file, creating its folder.
    pub fn write(&self, path: &Path) -> Result<(), CliError> {
        let body = toml::to_string(self).map_err(|error| CliError::Failed {
            kind: "allow_file",
            message: format!("could not write the allow file: {error}"),
        })?;
        write_public(path, format!("{HEADER}\n{body}").as_bytes())
    }

    fn packages(&self, runtime: Runtime) -> &Packages {
        if runtime == Runtime::Python {
            &self.python
        } else {
            &self.npm
        }
    }

    /// Whether the file allows what `access` did.
    pub fn allows(&self, access: &Access) -> bool {
        let names = self.packages(access.runtime).get(&access.package);
        names.is_some_and(|names| names.contains(ANY) || names.contains(&entry_for(access)))
    }

    /// Allows what `access` did from now on.
    pub fn add(&mut self, access: &Access) {
        let packages = if access.runtime == Runtime::Python {
            &mut self.python
        } else {
            &mut self.npm
        };
        let names = packages.entry(access.package.clone()).or_default();
        let entry = entry_for(access);
        if entry == ANY {
            *names = BTreeSet::from([entry]);
        } else if !names.contains(ANY) {
            names.insert(entry);
        }
    }

    /// Entries that none of `accesses` used: stale, or a part of the run that was not traced.
    pub fn unused_entries(&self, accesses: &[Access]) -> usize {
        let mut unused = 0;
        for (python, packages) in [(false, &self.npm), (true, &self.python)] {
            for (package, names) in packages {
                // `[npm]` covers what Node.js and Deno run.
                let seen: BTreeSet<String> = accesses
                    .iter()
                    .filter(|access| (access.runtime == Runtime::Python) == python)
                    .filter(|access| &access.package == package)
                    .map(entry_for)
                    .collect();
                unused += names.difference(&seen).count();
            }
        }
        unused
    }
}

/// The entry that allows `access`: a program, a variable, or all of them.
fn entry_for(access: &Access) -> String {
    match (&access.program, &access.variable) {
        (Some(program), _) => format!("{RUN}{program}"),
        (None, Some(variable)) => variable.clone(),
        (None, None) => ANY.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access(package: &str, variable: Option<&str>) -> Access {
        Access {
            package: package.to_owned(),
            runtime: Runtime::Node,
            variable: variable.map(str::to_owned),
            env_file: None,
            program: None,
            unexpected: false,
            count: 1,
            file: None,
            line: None,
            version: None,
        }
    }

    #[test]
    fn saves_a_small_reviewable_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".envsift/packages.toml");
        assert_eq!(AllowFile::read(&path).unwrap(), None);
        let mut file = AllowFile::default();
        file.add(&access("debug", Some("DEBUG")));
        file.add(&access("debug", None));
        file.add(&access("debug", Some("DEBUG_COLORS")));
        file.add(&access("@prisma/client", Some("DATABASE_URL")));
        file.write(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let body = "version = 1\n\n[npm]\n\
                    \"@prisma/client\" = [\"DATABASE_URL\"]\ndebug = [\"*\"]\n";
        assert!(text.ends_with(body), "{text}");
        assert_eq!(AllowFile::read(&path).unwrap(), Some(file));
    }

    #[test]
    fn allows_only_what_it_lists() {
        let mut file = AllowFile::default();
        file.add(&access("stripe", Some("STRIPE_SECRET_KEY")));
        assert!(file.allows(&access("stripe", Some("STRIPE_SECRET_KEY"))));
        assert!(!file.allows(&access("stripe", Some("DATABASE_URL"))));
        assert!(!file.allows(&access("stripe", None)));
        assert!(!file.allows(&access("other", Some("STRIPE_SECRET_KEY"))));
        let python = Access {
            runtime: Runtime::Python,
            ..access("stripe", Some("STRIPE_SECRET_KEY"))
        };
        assert!(!file.allows(&python));
        file.add(&access("debug", None));
        assert!(file.allows(&access("debug", Some("ANY_NAME"))));
        assert_eq!(file.unused_entries(&[access("debug", None)]), 1);
    }

    #[test]
    fn allows_programs_by_name() {
        let starts = |program: &str| Access {
            program: Some(program.to_owned()),
            ..access("esbuild", None)
        };
        let mut file = AllowFile::default();
        file.add(&starts("esbuild"));
        assert!(file.allows(&starts("esbuild")));
        assert!(!file.allows(&starts("sh")));
        assert!(!file.allows(&access("esbuild", None)));
        assert_eq!(file.unused_entries(&[starts("esbuild")]), 0);
        // Seeing every variable covers what a program would get.
        file.add(&access("esbuild", None));
        assert!(file.allows(&starts("sh")));
    }

    #[test]
    fn rejects_files_it_cannot_trust() {
        assert!(AllowFile::parse("version = 2\n").is_err());
        assert!(AllowFile::parse("version = 1\n[npmm]\n").is_err());
        assert!(AllowFile::parse("nonsense").is_err());
    }

    #[test]
    fn does_not_quote_a_file_that_is_no_allow_file() {
        let value = "v".repeat(24);
        let text = format!("version = 1\nAPI_TOKEN={value}\n");
        let problem = AllowFile::parse(&text).unwrap_err();
        assert!(problem.contains("line 2"), "{problem}");
        assert!(!problem.contains(&value), "{problem}");
    }
}
