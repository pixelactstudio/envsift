//! Passwords that only repeat a word next to them.
//!
//! Local setups are full of `CLICKHOUSE_PASSWORD=clickhouse` and `postgres://app:app@localhost`.
//! Hiding such a password protects nothing, and it takes an ordinary word out of all output. It
//! stays readable when it has nothing but letters, repeats the user name next to it or a word of
//! its own name, and nothing says that it opens something outside this computer.

use super::select::{Url, secrets_in};
use crate::schema::{is_private_host, split_url};

/// Environments that run on the computer of a developer.
pub const LOCAL_ENVIRONMENTS: &[&str] = &["default", "development", "local", "test"];
/// Values that say otherwise, as in `NODE_ENV=production`.
const DEPLOYED: &[&str] = &["live", "preview", "prod", "production", "stage", "staging"];
const PASSWORD_ENDINGS: &[&str] = &["PASSWORD", "PASSWD", "PASS", "PWD"];
const USER_ENDINGS: &[&str] = &["USER", "USERNAME", "LOGIN"];
const HOST_ENDINGS: &[&str] = &[
    "ADDR", "ADDRESS", "ENDPOINT", "HOST", "HOSTNAME", "HOSTS", "SERVER", "SERVERS",
];
/// How the name parts of one and the same database can start.
const DATABASES: &[&str] = &[
    "DATABASE", "DB", "MARIADB", "MYSQL", "PG", "POSTGRES", "SQL",
];

/// Variables that stand together, such as those of the local env files in a folder. They hold
/// secrets, so there is no `Debug`.
pub struct Together<'a> {
    /// The environment they are for, as `envfiles::environment_of` calls it. `None` when nobody
    /// knows.
    pub environment: Option<&'a str>,
    /// Names and values. A name can be there more than once.
    pub variables: Vec<(&'a str, &'a str)>,
}

impl<'a> Together<'a> {
    /// Every variable that is not such a password, by name, with the texts to hide for it.
    pub(super) fn secrets(&self) -> Vec<(&'a str, Vec<String>)> {
        let is_local = self.is_local();
        let variables = self.variables.iter();
        variables
            .filter(|(name, value)| !(is_local && self.repeats_a_word(name, value)))
            .map(|&(name, value)| (name, secrets_in(name, value)))
            .collect()
    }

    fn is_local(&self) -> bool {
        let is_deployed = |value: &str| {
            let mut deployed = DEPLOYED.iter();
            deployed.any(|word| word.eq_ignore_ascii_case(value.trim()))
        };
        self.environment
            .is_some_and(|environment| LOCAL_ENVIRONMENTS.contains(&environment))
            && !self.variables.iter().any(|(_, value)| is_deployed(value))
    }

    /// Whether the password in `value` says no more than the text around it.
    fn repeats_a_word(&self, name: &str, value: &str) -> bool {
        let value = value.trim();
        if let Some(url) = Url::parse(value) {
            let is_known = url.password.is_some_and(|password| {
                is_plain(password) && (url.user == Some(password) || has_word(name, password))
            });
            let mut others = url;
            others.password = None;
            return is_known && is_local_url(value) && !others.holds_secret(name);
        }
        is_plain(value)
            && (has_word(name, value) || self.is_user_next_to(name, value))
            && !self.is_elsewhere(name)
    }

    /// Whether `value` is the user name for the password `name`: `DB_USER` for `DB_PASSWORD`.
    fn is_user_next_to(&self, name: &str, value: &str) -> bool {
        let name = name.to_ascii_uppercase();
        let endings = PASSWORD_ENDINGS.iter();
        let starts = endings.filter_map(|end| name.strip_suffix(end));
        let is_user = |other: &str| {
            let other = other.to_ascii_uppercase();
            let mut ends = starts.clone().filter_map(|start| other.strip_prefix(start));
            ends.any(|end| USER_ENDINGS.contains(&end))
        };
        let mut variables = self.variables.iter();
        variables.any(|(other, user)| user.trim() == value && is_user(other))
    }

    /// Whether a variable of the same service has a host that is not this computer.
    fn is_elsewhere(&self, name: &str) -> bool {
        let own = service(name);
        let mut same = self.variables.iter().filter(|(it, _)| service(it) == own);
        same.any(|(it, value)| points_elsewhere(it, value))
    }
}

fn is_plain(password: &str) -> bool {
    !password.is_empty() && password.bytes().all(|byte| byte.is_ascii_alphabetic())
}

fn parts(name: &str) -> impl Iterator<Item = &str> {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
}

fn has_word(name: &str, word: &str) -> bool {
    parts(name).any(|part| part.eq_ignore_ascii_case(word))
}

/// What a variable is about: `SMTP` for `SMTP_PASS`, and the same for all names of a database.
fn service(name: &str) -> String {
    let upper = name.to_ascii_uppercase();
    let is_database = |part: &str| DATABASES.iter().any(|start| part.starts_with(start));
    if parts(&upper).any(is_database) {
        "DATABASE".to_owned()
    } else {
        parts(&upper).next().unwrap_or_default().to_owned()
    }
}

fn points_elsewhere(name: &str, value: &str) -> bool {
    let value = value.trim();
    if value.contains("://") {
        return !is_local_url(value);
    }
    let name = name.to_ascii_uppercase();
    let is_host = HOST_ENDINGS.iter().any(|end| name.ends_with(end));
    let mut hosts = value
        .split(',')
        .map(|host| host.split(':').next().unwrap_or(host));
    is_host && !value.is_empty() && hosts.any(|host| !is_local_host(host.trim()))
}

/// Whether nothing in the URL can lead to another computer. When in doubt, it can.
fn is_local_url(value: &str) -> bool {
    let value = value.strip_prefix("jdbc:").unwrap_or(value);
    // More than one host, or one in the query as in `?host=/cloudsql/...`.
    let has_others = value.contains(',') || value.contains("host=");
    !has_others && split_url(value).is_some_and(|url| is_local_host(url.host))
}

/// This computer, or a name in a Docker network (`db`). Not a reference such as `${DB_HOST}` and
/// not the path of a socket.
fn is_local_host(host: &str) -> bool {
    let is_name = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte);
    !host.is_empty() && host.bytes().all(is_name) && is_private_host(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secrets(environment: Option<&str>, variables: &[(&str, &str)]) -> Vec<String> {
        let variables = variables.to_vec();
        let together = Together {
            environment,
            variables,
        };
        let secrets = together.secrets().into_iter();
        secrets.flat_map(|(_, secrets)| secrets).collect()
    }

    #[test]
    fn local_passwords_that_repeat_a_word_stay_readable() {
        let cases: &[&[(&str, &str)]] = &[
            &[("CLICKHOUSE_PASSWORD", "clickhouse")],
            &[("CLICKHOUSE_PASSWORD", " ClickHouse ")],
            &[
                ("CLICKHOUSE_PASSWORD", "clickhouse"),
                ("CLICKHOUSE_URL", "http://clickhouse:8123"),
                ("SMTP_HOST", "smtp.example.com"),
            ],
            &[("DB_USER", "langfuse"), ("DB_PASSWORD", "langfuse")],
            &[
                ("PGHOST", "127.0.0.1"),
                ("PGUSER", "langfuse"),
                ("PGPASSWORD", "langfuse"),
            ],
            &[("DATABASE_URL", "postgres://langfuse:langfuse@localhost/app")],
            &[("DATABASE_URL", "postgres://langfuse:langfuse@db:5432/app")],
            &[("RABBIT_URL", "amqp://guest:rabbit@127.0.0.1:5672")],
        ];
        for variables in cases {
            for &environment in LOCAL_ENVIRONMENTS {
                let found = secrets(Some(environment), variables);
                assert_eq!(found, [""; 0], "{variables:?}");
            }
            // Nobody knows where these are from, or somebody else uses them.
            for environment in [None, Some("production"), Some("staging"), Some("customer")] {
                let found = secrets(environment, variables);
                assert!(!found.is_empty(), "{environment:?} {variables:?}");
            }
        }
    }

    #[test]
    fn every_other_password_is_hidden() {
        let password = ("CLICKHOUSE_PASSWORD", "clickhouse");
        let user = ("DB_USER", "langfuse");
        let same = ("DB_PASSWORD", "langfuse");
        let cases: &[&[(&str, &str)]] = &[
            // Not only letters, and not the same word.
            &[("CLICKHOUSE_PASSWORD", "clickhouse1")],
            &[("CLICKHOUSE_PASSWORD", "click-house")],
            &[("CLICKHOUSE_PASSWORD", "warehouse")],
            &[("CACHE_USER", "langfuse"), same],
            &[("DB_USER", "somebody"), same],
            // Not on this computer.
            &[password, ("CLICKHOUSE_HOST", "ch.example.com")],
            &[
                password,
                ("CLICKHOUSE_HOSTS", "ch:9000,ch.example.com:9000"),
            ],
            &[password, ("CLICKHOUSE_HOST", "${REMOTE}")],
            &[password, ("CLICKHOUSE_URL", "https://ch.example.com:8443")],
            &[user, same, ("DATABASE_HOST", "10.0.0.5")],
            &[user, same, ("PGHOST", "db.example.com")],
            &[
                user,
                same,
                ("APP_DB_URL", "jdbc:mysql://db.example.com/app"),
            ],
            // The same for people who use it.
            &[password, ("NODE_ENV", "production")],
            &[password, ("DEPLOY_ENV", "PROD")],
        ];
        for variables in cases {
            let found = secrets(Some("default"), variables);
            assert_eq!(found.len(), 1, "{variables:?}");
        }
        for url in [
            "postgres://langfuse:langfuse@db.example.com/app",
            "postgres://langfuse:langfuse@localhost,db.example.com/app",
            "postgres://langfuse:langfuse@localhost/app?host=db.example.com",
            "postgres://langfuse:langfuse@%2Fcloudsql%2Fapp/app",
            "postgres://langfuse:langfuse@${DB_HOST}/app",
            "postgres://langfuse:langfuse@/app",
            "postgres://langfuse:langfuse2@localhost/app",
            "postgres://somebody:langfuse@localhost/app",
            "https://langfuse:langfuse@localhost/app?token=hunter2hunter2",
        ] {
            let found = secrets(Some("local"), &[("DATABASE_URL", url)]);
            assert!(found.iter().any(|it| it == url), "{url}");
        }
    }
}
