//! `envsift setup --check`: do the databases and services in the env file answer?
//!
//! Only addresses on this machine are tried, with one TCP connection each. Nothing is sent, no
//! credentials are used, and remote hosts are never contacted.

use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use envsift_core::compose::names_a_service;
use envsift_core::loader;
use envsift_core::parser::{Document, parse};
use envsift_core::schema::{is_loopback, split_url};
use serde::Serialize;
use zeroize::Zeroizing;

use super::plan::{ComposeFile, Plan};
use crate::config::process_env;
use crate::error::CliError;
use crate::share::files::read_optional;

/// How long a local service may take to accept a connection.
const TIMEOUT: Duration = Duration::from_millis(500);

/// Default ports by URL scheme.
const SCHEME_PORTS: &[(&str, u16)] = &[
    ("amqp", 5672),
    ("clickhouse", 9000),
    ("mariadb", 3306),
    ("mongodb", 27017),
    ("mysql", 3306),
    ("nats", 4222),
    ("postgres", 5432),
    ("postgresql", 5432),
    ("redis", 6379),
    ("smtp", 25),
    ("valkey", 6379),
];

/// Endings of variables with only a host name; the port is in the variable next to them.
const HOST_ENDINGS: &[&str] = &["_HOST", "_HOSTNAME", "_SERVER"];

/// Whether something accepts connections on a host and port.
type Connect<'a> = &'a dyn Fn(&str, u16) -> bool;

/// Whether an address answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// Something accepts connections there.
    Answers,
    /// Nothing does.
    Silent,
    /// Another machine, which is never contacted.
    NotLocal,
}

/// The result for one address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    /// `host:port`.
    pub address: String,
    /// Variables with this address.
    pub names: Vec<String>,
    /// What happened.
    pub status: Status,
    /// Command that starts the service, when a compose file has it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
}

/// Checks the addresses in the env file and the files loaded over it.
pub fn check(plan: &Plan) -> Result<Vec<Check>, CliError> {
    checks(plan, &answers)
}

/// Whether there is a service on this machine to check. Connects to nothing.
pub fn has_local(plan: &Plan) -> Result<bool, CliError> {
    let found = checks(plan, &|_, _| true)?;
    Ok(found.iter().any(|check| check.status == Status::Answers))
}

fn checks(plan: &Plan, answers: Connect<'_>) -> Result<Vec<Check>, CliError> {
    let mut files = Vec::new();
    for path in &plan.loaded {
        if let Some(text) = read_optional(path)? {
            files.push(parse(&Zeroizing::new(text)));
        }
    }
    let files: Vec<&Document> = files.iter().collect();
    let mut values = loader::values(plan.loader, &files, &process_env);
    // In the order of the files.
    let names = files.iter().flat_map(|file| file.keys());
    let values: Vec<(String, Zeroizing<String>)> = names
        .filter_map(|name| values.remove_entry(name))
        .filter(|(_, value)| !value.is_empty())
        .collect();
    Ok(check_values(&values, &plan.composes, answers))
}

fn check_values(
    values: &[(String, Zeroizing<String>)],
    composes: &[ComposeFile],
    answers: Connect<'_>,
) -> Vec<Check> {
    let mut checks: Vec<Check> = Vec::new();
    for (name, value) in values {
        let Some((host, port)) = address(name, value, values, composes) else {
            continue;
        };
        let address = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        if let Some(known) = checks.iter_mut().find(|check| check.address == address) {
            known.names.push(name.clone());
            continue;
        }
        let status = if !is_loopback(host) {
            Status::NotLocal
        } else if answers(host, port) {
            Status::Answers
        } else {
            Status::Silent
        };
        checks.push(Check {
            address,
            names: vec![name.clone()],
            status,
            start: (status == Status::Silent)
                .then(|| start_command(port, composes))
                .flatten(),
        });
    }
    checks
}

/// Host and port of a service. Web addresses only count when a compose service publishes the
/// port; `http://localhost:3000` is the app itself, which does not run during setup.
fn address<'a>(
    name: &str,
    value: &'a str,
    values: &[(String, Zeroizing<String>)],
    composes: &[ComposeFile],
) -> Option<(&'a str, u16)> {
    if let Some(url) = split_url(value) {
        // `postgresql+asyncpg://` names the driver after the plus.
        let scheme = url.scheme.split('+').next().unwrap_or(url.scheme);
        let known = SCHEME_PORTS.iter().find(|(name, _)| *name == scheme);
        let port = url.port.or(known.map(|(_, port)| *port))?;
        let service = known.is_some() || start_command(port, composes).is_some();
        return service.then_some((url.host, port));
    }
    let start = HOST_ENDINGS
        .iter()
        .find_map(|ending| name.strip_suffix(ending))?;
    if !names_a_service(name) || value.contains([' ', '/', ':']) {
        return None;
    }
    let wanted = format!("{start}_PORT");
    let (_, port) = values.iter().find(|(name, _)| *name == wanted)?;
    Some((value, port.trim().parse().ok()?))
}

fn answers(host: &str, port: u16) -> bool {
    let host = if host == "0.0.0.0" { "127.0.0.1" } else { host };
    (host, port).to_socket_addrs().is_ok_and(|mut addresses| {
        addresses.any(|address| TcpStream::connect_timeout(&address, TIMEOUT).is_ok())
    })
}

/// `docker compose up -d db` for the service that publishes `port`.
fn start_command(port: u16, composes: &[ComposeFile]) -> Option<String> {
    composes.iter().find_map(|file| {
        let service = file.services.iter().find(|service| {
            service
                .ports
                .iter()
                .any(|mapping| mapping.host == Some(port))
        })?;
        // Docker finds the files of this folder without `.dev` itself.
        let flag = if file.name.contains(".dev.") || file.name.contains('/') {
            format!("-f {} ", file.name)
        } else {
            String::new()
        };
        Some(format!("docker compose {flag}up -d {}", service.name))
    })
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use envsift_core::compose;

    use super::*;

    fn values(items: &[(&str, String)]) -> Vec<(String, Zeroizing<String>)> {
        items
            .iter()
            .map(|(name, value)| ((*name).to_owned(), Zeroizing::new(value.clone())))
            .collect()
    }

    #[test]
    fn finds_services_that_do_not_answer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let open = listener.local_addr().unwrap().port();
        let closed = {
            let unused = TcpListener::bind("127.0.0.1:0").unwrap();
            unused.local_addr().unwrap().port()
        };
        let text = format!("services:\n  db:\n    image: postgres\n    ports: ['{closed}:5432']\n");
        let composes = [ComposeFile {
            name: "compose.dev.yaml".to_owned(),
            services: compose::parse(&text, &|_: &str| None).unwrap(),
        }];
        let values = values(&[
            (
                "DATABASE_URL",
                format!("postgres://app:pw@127.0.0.1:{closed}/app"),
            ),
            (
                "DIRECT_URL",
                format!("postgresql+asyncpg://127.0.0.1:{closed}/app"),
            ),
            ("REDIS_HOST", "127.0.0.1".to_owned()),
            ("REDIS_PORT", open.to_string()),
            ("QUEUE_URL", "amqp://queue.example.com".to_owned()),
            ("APP_URL", "http://localhost:3000".to_owned()),
        ]);
        assert_eq!(
            check_values(&values, &composes, &answers),
            [
                Check {
                    address: format!("127.0.0.1:{closed}"),
                    names: vec!["DATABASE_URL".into(), "DIRECT_URL".into()],
                    status: Status::Silent,
                    start: Some("docker compose -f compose.dev.yaml up -d db".into()),
                },
                Check {
                    address: format!("127.0.0.1:{open}"),
                    names: vec!["REDIS_HOST".into()],
                    status: Status::Answers,
                    start: None,
                },
                Check {
                    address: "queue.example.com:5672".into(),
                    names: vec!["QUEUE_URL".into()],
                    status: Status::NotLocal,
                    start: None,
                },
            ]
        );
        assert!(!format!("{:?}", check_values(&values, &composes, &answers)).contains("pw"));
    }
}
