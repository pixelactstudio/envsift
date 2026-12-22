//! Docker Compose services as a source of local values.
//!
//! [`parse`] reads the services of a compose file (image, `environment:` and published ports),
//! recognises well known images (Postgres, `MySQL`/`MariaDB`, Redis/Valkey, `MongoDB`,
//! `RabbitMQ`, `MinIO`, Mailpit) and [`propose`] suggests values such as
//! `DATABASE_URL=postgres://app:app@localhost:5432/app` for variables that point at them.
//!
//! Everything here is pure: the caller reads the file and supplies the values used for `${VAR}`
//! interpolation.

use std::collections::BTreeMap;
use std::fmt;

use serde::Serialize;
use yaml_rust2::{Yaml, YamlLoader};

use crate::schema::split_url;

/// Compose file names. Files made for local development come first, then the names Docker Compose
/// looks for, in its order.
pub const COMPOSE_FILES: &[&str] = &[
    "compose.dev.yaml",
    "compose.dev.yml",
    "docker-compose.dev.yaml",
    "docker-compose.dev.yml",
    "compose.yaml",
    "compose.yml",
    "docker-compose.yaml",
    "docker-compose.yml",
];

/// A compose file that is not valid YAML.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid compose file: {0}")]
pub struct ComposeError(String);

/// A well known service envsift can build connection values for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceKind {
    /// `PostgreSQL` (and `PostGIS`, `TimescaleDB`).
    Postgres,
    /// `MySQL` or `MariaDB`.
    Mysql,
    /// Redis, Valkey, `KeyDB` or Dragonfly.
    Redis,
    /// `MongoDB`.
    Mongo,
    /// `RabbitMQ`.
    Rabbitmq,
    /// `MinIO` (S3 compatible storage).
    Minio,
    /// Mailpit or `MailHog` (local SMTP).
    Mailpit,
}

impl ServiceKind {
    /// The kind of an image (`postgres:17`, `bitnami/redis`, `axllent/mailpit`, ...).
    pub fn from_image(image: &str) -> Option<Self> {
        let name = image.rsplit('/').next().unwrap_or(image);
        let name = name.split([':', '@']).next().unwrap_or(name);
        Self::from_word(&name.to_ascii_lowercase())
    }

    fn from_word(word: &str) -> Option<Self> {
        const WORDS: &[(&str, ServiceKind)] = &[
            ("postgres", ServiceKind::Postgres),
            ("postgis", ServiceKind::Postgres),
            ("timescale", ServiceKind::Postgres),
            ("mysql", ServiceKind::Mysql),
            ("mariadb", ServiceKind::Mysql),
            ("redis", ServiceKind::Redis),
            ("valkey", ServiceKind::Redis),
            ("keydb", ServiceKind::Redis),
            ("dragonfly", ServiceKind::Redis),
            ("mongo", ServiceKind::Mongo),
            ("rabbitmq", ServiceKind::Rabbitmq),
            ("minio", ServiceKind::Minio),
            ("mailpit", ServiceKind::Mailpit),
            ("mailhog", ServiceKind::Mailpit),
        ];
        WORDS
            .iter()
            .find(|(needle, _)| word.contains(needle))
            .map(|(_, kind)| *kind)
    }

    /// Port the service listens on inside its container.
    pub fn default_port(self) -> u16 {
        match self {
            Self::Postgres => 5432,
            Self::Mysql => 3306,
            Self::Redis => 6379,
            Self::Mongo => 27017,
            Self::Rabbitmq => 5672,
            Self::Minio => 9000,
            Self::Mailpit => 1025,
        }
    }

    /// Lowercase name, as in JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Mysql => "mysql",
            Self::Redis => "redis",
            Self::Mongo => "mongo",
            Self::Rabbitmq => "rabbitmq",
            Self::Minio => "minio",
            Self::Mailpit => "mailpit",
        }
    }
}

impl fmt::Display for ServiceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A published port: `host:container`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PortMapping {
    /// Port on the host, when published.
    pub host: Option<u16>,
    /// Port inside the container.
    pub container: u16,
}

/// One service from the compose file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Service {
    /// Service name (the key under `services:`).
    pub name: String,
    /// Image, when set.
    pub image: Option<String>,
    /// Recognised kind, from the image (or the service name when there is no image).
    pub kind: Option<ServiceKind>,
    /// `environment:` with interpolation applied; `None` when a value cannot be resolved.
    #[serde(skip)]
    pub environment: BTreeMap<String, Option<String>>,
    /// Ports from `ports:`.
    pub ports: Vec<PortMapping>,
}

impl Service {
    /// A resolved environment value.
    pub fn env(&self, name: &str) -> Option<&str> {
        self.environment
            .get(name)
            .and_then(Option::as_deref)
            .filter(|value| !value.is_empty())
    }

    fn env_any(&self, names: &[&str]) -> Option<&str> {
        names.iter().find_map(|name| self.env(name))
    }

    /// Port on this machine that reaches `container`, when the service publishes it.
    pub fn published_port(&self, container: u16) -> Option<u16> {
        self.ports
            .iter()
            .find(|port| port.container == container)
            .and_then(|port| port.host)
    }

    /// Host port that reaches `container`: the published port, else `container` itself.
    pub fn host_port(&self, container: u16) -> u16 {
        self.published_port(container).unwrap_or(container)
    }

    /// Whether the service or its database is named after `word`, such as `analytics-db` for
    /// `ANALYTICS`.
    fn is_named(&self, word: &str) -> bool {
        let database = ["POSTGRES_DB", "MYSQL_DATABASE", "MARIADB_DATABASE"];
        std::iter::once(self.name.as_str())
            .chain(self.env_any(&database))
            .flat_map(|name| name.split(|c: char| !c.is_ascii_alphanumeric()))
            .any(|part| part.eq_ignore_ascii_case(word))
    }

    /// How to reach the service from the host, for recognised services.
    pub fn connection(&self) -> Option<Connection> {
        let kind = self.kind?;
        let port = self.host_port(kind.default_port());
        let mut connection = Connection {
            kind,
            host: "localhost".to_owned(),
            port,
            user: None,
            password: None,
            database: None,
        };
        match kind {
            ServiceKind::Postgres => {
                let user = self
                    .env_any(&["POSTGRES_USER", "POSTGRESQL_USERNAME"])
                    .unwrap_or("postgres");
                connection.password = self
                    .env_any(&["POSTGRES_PASSWORD", "POSTGRESQL_PASSWORD"])
                    .map(str::to_owned);
                connection.database = Some(
                    self.env_any(&["POSTGRES_DB", "POSTGRESQL_DATABASE"])
                        .unwrap_or(user)
                        .to_owned(),
                );
                connection.user = Some(user.to_owned());
            }
            ServiceKind::Mysql => {
                let user = self.env_any(&["MYSQL_USER", "MARIADB_USER"]);
                let password = if user.is_some() {
                    self.env_any(&["MYSQL_PASSWORD", "MARIADB_PASSWORD"])
                } else {
                    self.env_any(&["MYSQL_ROOT_PASSWORD", "MARIADB_ROOT_PASSWORD"])
                };
                connection.user = Some(user.unwrap_or("root").to_owned());
                connection.password = password.map(str::to_owned);
                connection.database = self
                    .env_any(&["MYSQL_DATABASE", "MARIADB_DATABASE"])
                    .map(str::to_owned);
            }
            ServiceKind::Redis => {
                connection.password = self
                    .env_any(&["REDIS_PASSWORD", "VALKEY_PASSWORD"])
                    .map(str::to_owned);
            }
            ServiceKind::Mongo => {
                connection.user = self.env("MONGO_INITDB_ROOT_USERNAME").map(str::to_owned);
                connection.password = self.env("MONGO_INITDB_ROOT_PASSWORD").map(str::to_owned);
                connection.database = self.env("MONGO_INITDB_DATABASE").map(str::to_owned);
            }
            ServiceKind::Rabbitmq => {
                let user = self.env("RABBITMQ_DEFAULT_USER").unwrap_or("guest");
                let password = self.env("RABBITMQ_DEFAULT_PASS").unwrap_or("guest");
                connection.user = Some(user.to_owned());
                connection.password = Some(password.to_owned());
                connection.database = self.env("RABBITMQ_DEFAULT_VHOST").map(str::to_owned);
            }
            ServiceKind::Minio => {
                let user = self
                    .env_any(&["MINIO_ROOT_USER", "MINIO_ACCESS_KEY"])
                    .unwrap_or("minioadmin");
                let password = self
                    .env_any(&["MINIO_ROOT_PASSWORD", "MINIO_SECRET_KEY"])
                    .unwrap_or("minioadmin");
                connection.user = Some(user.to_owned());
                connection.password = Some(password.to_owned());
            }
            ServiceKind::Mailpit => {}
        }
        Some(connection)
    }
}

/// Connection details of a recognised service, as seen from the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    /// Kind of service.
    pub kind: ServiceKind,
    /// Always `localhost`.
    pub host: String,
    /// Published port.
    pub port: u16,
    /// User name.
    pub user: Option<String>,
    /// Password.
    pub password: Option<String>,
    /// Database name (`RabbitMQ`: virtual host).
    pub database: Option<String>,
}

impl Connection {
    /// The connection URL, for example `postgres://app:secret@localhost:5432/app`.
    pub fn url(&self) -> String {
        let address = format!("{}:{}", self.host, self.port);
        let user_info = self.user_info();
        match self.kind {
            ServiceKind::Postgres | ServiceKind::Mysql => {
                let scheme = if self.kind == ServiceKind::Postgres {
                    "postgres"
                } else {
                    "mysql"
                };
                let database = self.database.as_deref().map(encode).unwrap_or_default();
                format!("{scheme}://{user_info}{address}/{database}")
            }
            ServiceKind::Redis => match &self.password {
                Some(password) => format!("redis://:{}@{address}", encode(password)),
                None => format!("redis://{address}"),
            },
            ServiceKind::Mongo => {
                let database = self.database.as_deref().map(encode).unwrap_or_default();
                let query = if self.user.is_some() {
                    "?authSource=admin"
                } else {
                    ""
                };
                format!("mongodb://{user_info}{address}/{database}{query}")
            }
            ServiceKind::Rabbitmq => {
                let vhost = self
                    .database
                    .as_deref()
                    .map(|vhost| format!("/{}", encode(vhost)))
                    .unwrap_or_default();
                format!("amqp://{user_info}{address}{vhost}")
            }
            ServiceKind::Minio => format!("http://{address}"),
            ServiceKind::Mailpit => format!("smtp://{address}"),
        }
    }

    fn part(&self, part: Part) -> Option<String> {
        match part {
            Part::Url => Some(self.url()),
            Part::Host => Some(self.host.clone()),
            Part::Port => Some(self.port.to_string()),
            Part::User => self.user.clone(),
            Part::Password => self.password.clone(),
            Part::Database => self.database.clone(),
        }
    }

    /// `user:password@`, `user@` or nothing.
    fn user_info(&self) -> String {
        match (&self.user, &self.password) {
            (Some(user), Some(password)) => format!("{}:{}@", encode(user), encode(password)),
            (Some(user), None) => format!("{}@", encode(user)),
            _ => String::new(),
        }
    }
}

/// Percent-encodes everything except unreserved URL characters.
pub fn encode(text: &str) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(DIGITS[usize::from(byte >> 4)]));
            encoded.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

/// Parses the services of a compose file. `lookup` resolves `${VAR}` like Docker Compose does
/// with the shell and the project's `.env`.
pub fn parse<F>(text: &str, lookup: &F) -> Result<Vec<Service>, ComposeError>
where
    F: Fn(&str) -> Option<String>,
{
    let documents =
        YamlLoader::load_from_str(text).map_err(|error| ComposeError(error.to_string()))?;
    let Some(document) = documents.first() else {
        return Ok(Vec::new());
    };
    let Some(services) = document["services"].as_hash() else {
        return Ok(Vec::new());
    };
    let mut parsed = Vec::new();
    for (name, service) in services {
        let Some(name) = scalar(name) else {
            continue;
        };
        let image = scalar(&service["image"]).and_then(|image| interpolate(&image, lookup));
        let kind = image
            .as_deref()
            .and_then(ServiceKind::from_image)
            .or_else(|| ServiceKind::from_word(&name.to_ascii_lowercase()));
        parsed.push(Service {
            environment: environment(&service["environment"], lookup),
            ports: ports(&service["ports"], lookup),
            name,
            image,
            kind,
        });
    }
    Ok(parsed)
}

fn scalar(value: &Yaml) -> Option<String> {
    match value {
        Yaml::String(text) | Yaml::Real(text) => Some(text.clone()),
        Yaml::Integer(number) => Some(number.to_string()),
        Yaml::Boolean(flag) => Some(flag.to_string()),
        _ => None,
    }
}

fn environment<F>(value: &Yaml, lookup: &F) -> BTreeMap<String, Option<String>>
where
    F: Fn(&str) -> Option<String>,
{
    let mut environment = BTreeMap::new();
    if let Some(map) = value.as_hash() {
        for (key, value) in map {
            if let Some(key) = scalar(key) {
                let value = if value.is_null() {
                    lookup(&key)
                } else {
                    scalar(value).and_then(|value| interpolate(&value, lookup))
                };
                environment.insert(key, value);
            }
        }
    } else if let Some(list) = value.as_vec() {
        for item in list.iter().filter_map(scalar) {
            let (key, value) = if let Some((key, value)) = item.split_once('=') {
                (key.trim().to_owned(), interpolate(value, lookup))
            } else {
                let key = item.trim().to_owned();
                let value = lookup(&key);
                (key, value)
            };
            environment.insert(key, value);
        }
    }
    environment
}

fn ports<F>(value: &Yaml, lookup: &F) -> Vec<PortMapping>
where
    F: Fn(&str) -> Option<String>,
{
    let Some(list) = value.as_vec() else {
        return Vec::new();
    };
    let mut mappings = Vec::new();
    for item in list {
        let mapping = if item.as_hash().is_some() {
            let container = scalar(&item["target"]).and_then(|port| parse_port(&port, lookup));
            let host = scalar(&item["published"]).and_then(|port| parse_port(&port, lookup));
            container.map(|container| PortMapping { host, container })
        } else {
            scalar(item).and_then(|text| short_port(&text, lookup))
        };
        mappings.extend(mapping);
    }
    mappings
}

/// `5432`, `5433:5432`, `127.0.0.1:5433:5432` or `5433:5432/tcp`.
fn short_port<F>(text: &str, lookup: &F) -> Option<PortMapping>
where
    F: Fn(&str) -> Option<String>,
{
    let text = interpolate(text, lookup)?;
    let text = text.split('/').next().unwrap_or(&text);
    let parts: Vec<&str> = text.split(':').collect();
    let container = parse_port(parts.last()?, lookup)?;
    let host = match parts.len() {
        0 | 1 => None,
        len => parse_port(parts[len - 2], lookup),
    };
    Some(PortMapping { host, container })
}

fn parse_port<F>(text: &str, lookup: &F) -> Option<u16>
where
    F: Fn(&str) -> Option<String>,
{
    let text = interpolate(text, lookup)?;
    text.trim().parse::<u16>().ok().filter(|port| *port > 0)
}

/// Applies `${VAR}`, `${VAR:-default}`, `${VAR-default}`, `$VAR` and `$$`. Returns `None` when a
/// variable has no value and no default.
pub fn interpolate<F>(text: &str, lookup: &F) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        result.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        if let Some(tail) = after.strip_prefix('$') {
            result.push('$');
            rest = tail;
        } else if let Some(body) = after.strip_prefix('{') {
            let close = matching_brace(body)?;
            result.push_str(&braced(&body[..close], lookup)?);
            rest = &body[close + 1..];
        } else {
            let len = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            if len == 0 {
                result.push('$');
            } else {
                result.push_str(&lookup(&after[..len])?);
            }
            rest = &after[len..];
        }
    }
    result.push_str(rest);
    Some(result)
}

/// Index of the `}` that closes a `${` whose body starts `body`.
pub(crate) fn matching_brace(body: &str) -> Option<usize> {
    let mut depth = 1_usize;
    for (index, c) in body.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// The inside of `${...}`: a name, optionally followed by `:-`, `-`, `:?`, `?`, `:+` or `+`.
fn braced<F>(body: &str, lookup: &F) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    let name_len = body
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(body.len());
    let (name, operator) = body.split_at(name_len);
    let value = lookup(name);
    let set = value.as_ref().is_some_and(|value| !value.is_empty());
    if let Some(default) = operator.strip_prefix(":-") {
        return if set {
            value
        } else {
            interpolate(default, lookup)
        };
    }
    if let Some(default) = operator.strip_prefix('-') {
        return value.or_else(|| interpolate(default, lookup));
    }
    if let Some(alternative) = operator.strip_prefix(":+") {
        return if set {
            interpolate(alternative, lookup)
        } else {
            Some(String::new())
        };
    }
    if let Some(alternative) = operator.strip_prefix('+') {
        return if value.is_some() {
            interpolate(alternative, lookup)
        } else {
            Some(String::new())
        };
    }
    // `${VAR}`, `${VAR:?message}` and `${VAR?message}` all need the variable.
    value
}

/// A value suggested for a variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    /// The value.
    pub value: String,
    /// Service it came from.
    pub service: String,
}

impl Proposal {
    fn new(value: String, service: &Service) -> Self {
        Self {
            value,
            service: service.name.clone(),
        }
    }
}

/// Which part of a connection a variable name asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Url,
    Host,
    Port,
    User,
    Password,
    Database,
}

/// Suggests a value for `name` from the services.
///
/// With `from` (`@from compose:<service>`) only that service is used. Otherwise this is a guess
/// from the words in the name (`DATABASE`, `REDIS`, `SMTP`, ...), so it is strict: every word has
/// to fit the service (`INSIGHTS_DATABASE_URL` is some other database), and an address is only
/// suggested when the service publishes its port, because the app cannot reach it otherwise.
pub fn propose(name: &str, services: &[Service], from: Option<&str>) -> Option<Proposal> {
    let upper = name.to_ascii_uppercase();
    if let Some(wanted) = from {
        let service = services.iter().find(|service| service.name == wanted)?;
        let value = service.env(&upper).map(str::to_owned);
        let value = value.or_else(|| {
            let part = part_for(&upper).unwrap_or(Part::Url);
            service.connection()?.part(part)
        });
        return value.map(|value| Proposal::new(value, service));
    }
    // A variable with the same name as a service setting, for example POSTGRES_PASSWORD.
    let setting = services.iter().find_map(|service| {
        let value = service.env(&upper)?;
        (!is_network_address(value, services)).then(|| Proposal::new(value.to_owned(), service))
    });
    if setting.is_some() {
        return setting;
    }
    let part = part_for(&upper)?;
    let service = guess_service(&upper, services)?;
    let connection = service.connection()?;
    let needs_port = matches!(part, Part::Url | Part::Host | Part::Port);
    if needs_port {
        service.published_port(connection.kind.default_port())?;
    }
    connection
        .part(part)
        .map(|value| Proposal::new(value, service))
}

/// Whether a setting is the address of another service, as only other containers can use it
/// (`DATABASE_URL: postgres://db:5432/app`).
fn is_network_address(value: &str, services: &[Service]) -> bool {
    let host = split_url(value).map_or(value, |url| url.host);
    services.iter().any(|service| service.name == host)
}

/// The service a variable name points at: the first one of the right kind where every other word
/// of the name is generic or part of the service's own name.
fn guess_service<'a>(name: &str, services: &'a [Service]) -> Option<&'a Service> {
    let special: Vec<&str> = name
        .split('_')
        .filter(|word| !word.is_empty() && !GENERIC_WORDS.contains(word))
        .collect();
    kinds_for(name).into_iter().find_map(|kind| {
        services
            .iter()
            .filter(|service| service.kind == Some(kind))
            .find(|service| special.iter().all(|word| service.is_named(word)))
    })
}

/// Words in a variable name that say what it is, not which service it is for.
const GENERIC_WORDS: &[&str] = &[
    "ACCESS",
    "AMQP",
    "BROKER",
    "CACHE",
    "CONNECTION",
    "DATABASE",
    "DB",
    "DBNAME",
    "DEFAULT",
    "DEV",
    "DIRECT",
    "DSN",
    "EMAIL",
    "ENDPOINT",
    "HOST",
    "HOSTNAME",
    "ID",
    "KEY",
    "LOCAL",
    "MAIL",
    "MAILER",
    "MAIN",
    "MARIADB",
    "MINIO",
    "MONGO",
    "MONGODB",
    "MYSQL",
    "NAME",
    "PASS",
    "PASSWORD",
    "PG",
    "PGSQL",
    "POOLED",
    "PORT",
    "POSTGRES",
    "POSTGRESQL",
    "PRIMARY",
    "PRISMA",
    "QUEUE",
    "RABBIT",
    "RABBITMQ",
    "REDIS",
    "ROOT",
    "S3",
    "SECRET",
    "SERVER",
    "SMTP",
    "STRING",
    "URI",
    "URL",
    "USER",
    "USERNAME",
    "VALKEY",
];

/// Whether a variable name points at a database, cache, queue, storage or mail service.
pub fn names_a_service(name: &str) -> bool {
    !kinds_for(&name.to_ascii_uppercase()).is_empty()
}

/// Service kinds a variable name points at, best match first.
fn kinds_for(name: &str) -> Vec<ServiceKind> {
    let segments: Vec<&str> = name.split('_').collect();
    let has = |word: &str| segments.contains(&word);
    let contains = |word: &str| name.contains(word);
    let mut kinds = Vec::new();
    if contains("MYSQL") || contains("MARIADB") {
        kinds.push(ServiceKind::Mysql);
    }
    if contains("POSTGRES") || has("PG") || has("PGSQL") {
        kinds.push(ServiceKind::Postgres);
    }
    if contains("DATABASE") || has("DB") {
        kinds.extend([
            ServiceKind::Postgres,
            ServiceKind::Mysql,
            ServiceKind::Mongo,
        ]);
    }
    if contains("REDIS") || contains("VALKEY") {
        kinds.push(ServiceKind::Redis);
    }
    if contains("MONGO") {
        kinds.push(ServiceKind::Mongo);
    }
    if contains("RABBIT") || contains("AMQP") {
        kinds.push(ServiceKind::Rabbitmq);
    }
    if contains("MINIO") || has("S3") {
        kinds.push(ServiceKind::Minio);
    }
    if contains("SMTP") || contains("MAIL") {
        kinds.push(ServiceKind::Mailpit);
    }
    kinds
}

/// The connection part a variable name asks for, from its last words.
fn part_for(name: &str) -> Option<Part> {
    const SUFFIXES: &[(&str, Part)] = &[
        ("_CONNECTION_STRING", Part::Url),
        ("_URL", Part::Url),
        ("_URI", Part::Url),
        ("_DSN", Part::Url),
        ("_ENDPOINT", Part::Url),
        ("_HOSTNAME", Part::Host),
        ("_HOST", Part::Host),
        ("_SERVER", Part::Host),
        ("_PORT", Part::Port),
        ("_SECRET_ACCESS_KEY", Part::Password),
        ("_SECRET_KEY", Part::Password),
        ("_PASSWORD", Part::Password),
        ("_PASS", Part::Password),
        ("_USERNAME", Part::User),
        ("_USER", Part::User),
        ("_ACCESS_KEY_ID", Part::User),
        ("_ACCESS_KEY", Part::User),
        ("_DATABASE", Part::Database),
        ("_DB_NAME", Part::Database),
        ("_DBNAME", Part::Database),
        ("_NAME", Part::Database),
        ("_DB", Part::Database),
    ];
    if matches!(
        name,
        "DATABASE_URL" | "DB_URL" | "REDIS_URL" | "MONGODB_URI"
    ) {
        return Some(Part::Url);
    }
    SUFFIXES
        .iter()
        .find(|(suffix, _)| name.ends_with(suffix))
        .map(|(_, part)| *part)
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPOSE: &str = r#"
services:
  db:
    image: postgres:17
    environment:
      POSTGRES_USER: app
      POSTGRES_PASSWORD: "p@ss:word"
      POSTGRES_DB: shop
    ports:
      - "${DB_PORT:-5433}:5432"
  cache:
    image: valkey/valkey:8
    ports:
      - 6380:6379
  mysql:
    image: mariadb:11
    environment:
      - MARIADB_ROOT_PASSWORD=root
      - MARIADB_DATABASE=legacy
    ports: ["3306:3306"]
  queue:
    image: rabbitmq:3-management
    ports:
      - target: 5672
        published: "5673"
  storage:
    image: minio/minio
    command: server /data
    environment:
      MINIO_ROOT_USER: ${MINIO_USER}
    ports: ["9000:9000"]
  mail:
    image: axllent/mailpit
    ports:
      - "127.0.0.1:1026:1025/tcp"
  mongo:
    image: mongo:7
    environment:
      MONGO_INITDB_ROOT_USERNAME: root
      MONGO_INITDB_ROOT_PASSWORD: example
  web:
    build: .
"#;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn services() -> Vec<Service> {
        parse(COMPOSE, &no_env).unwrap()
    }

    fn proposed(name: &str, from: Option<&str>) -> Option<String> {
        propose(name, &services(), from).map(|proposal| proposal.value)
    }

    #[test]
    fn parses_services() {
        let services = services();
        let names: Vec<&str> = services.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "db", "cache", "mysql", "queue", "storage", "mail", "mongo", "web"
            ]
        );
        let kinds: Vec<Option<ServiceKind>> = services.iter().map(|s| s.kind).collect();
        assert_eq!(
            kinds,
            [
                Some(ServiceKind::Postgres),
                Some(ServiceKind::Redis),
                Some(ServiceKind::Mysql),
                Some(ServiceKind::Rabbitmq),
                Some(ServiceKind::Minio),
                Some(ServiceKind::Mailpit),
                Some(ServiceKind::Mongo),
                None,
            ]
        );
        assert_eq!(
            services[0].ports,
            [PortMapping {
                host: Some(5433),
                container: 5432
            }]
        );
        assert_eq!(services[3].host_port(5672), 5673);
        assert_eq!(services[5].host_port(1025), 1026);
        assert_eq!(services[4].env("MINIO_ROOT_USER"), None, "unresolved");
    }

    #[test]
    fn builds_connection_urls() {
        let services = services();
        let urls: Vec<String> = services
            .iter()
            .filter_map(Service::connection)
            .map(|connection| connection.url())
            .collect();
        assert_eq!(
            urls,
            [
                "postgres://app:p%40ss%3Aword@localhost:5433/shop",
                "redis://localhost:6380",
                "mysql://root:root@localhost:3306/legacy",
                "amqp://guest:guest@localhost:5673",
                "http://localhost:9000",
                "smtp://localhost:1026",
                "mongodb://root:example@localhost:27017/?authSource=admin",
            ]
        );
    }

    #[test]
    fn proposes_values_by_name() {
        let db = "postgres://app:p%40ss%3Aword@localhost:5433/shop";
        assert_eq!(proposed("DATABASE_URL", None).as_deref(), Some(db));
        assert_eq!(proposed("POSTGRES_URL", None).as_deref(), Some(db));
        assert_eq!(proposed("DB_HOST", None).as_deref(), Some("localhost"));
        assert_eq!(proposed("DB_PORT", None).as_deref(), Some("5433"));
        assert_eq!(proposed("DB_NAME", None).as_deref(), Some("shop"));
        assert_eq!(
            proposed("POSTGRES_PASSWORD", None).as_deref(),
            Some("p@ss:word")
        );
        assert_eq!(
            proposed("MYSQL_URL", None).as_deref(),
            Some("mysql://root:root@localhost:3306/legacy")
        );
        assert_eq!(
            proposed("REDIS_URL", None).as_deref(),
            Some("redis://localhost:6380")
        );
        assert_eq!(
            proposed("AMQP_URL", None).as_deref(),
            Some("amqp://guest:guest@localhost:5673")
        );
        assert_eq!(
            proposed("S3_ENDPOINT", None).as_deref(),
            Some("http://localhost:9000")
        );
        assert_eq!(
            proposed("S3_ACCESS_KEY_ID", None).as_deref(),
            Some("minioadmin")
        );
        assert_eq!(proposed("SMTP_HOST", None).as_deref(), Some("localhost"));
        assert_eq!(proposed("SMTP_PORT", None).as_deref(), Some("1026"));
        assert_eq!(proposed("STRIPE_SECRET_KEY", None), None);
        assert_eq!(proposed("DB_SSL", None), None);
    }

    #[test]
    fn guesses_only_what_fits() {
        // Other databases, not the one in the compose file.
        for name in [
            "INSIGHTS_DATABASE_URL",
            "SAML_DATABASE_URL",
            "TEST_DATABASE_URL",
        ] {
            assert_eq!(proposed(name, None), None, "{name}");
        }
        // Not a connection setting at all.
        for name in ["MAIL_FROM_NAME", "S3_BUCKET_NAME", "DATABASE_CHUNK_SIZE"] {
            assert_eq!(proposed(name, None), None, "{name}");
        }
        assert!(proposed("DATABASE_DIRECT_URL", None).is_some());
        // The words that are left over name the service or its database.
        assert!(proposed("SHOP_DATABASE_URL", None).is_some());
        assert_eq!(
            proposed("LEGACY_MYSQL_URL", None).as_deref(),
            Some("mysql://root:root@localhost:3306/legacy")
        );
        // `mongo` publishes no port, so an app outside Docker cannot reach it.
        assert_eq!(proposed("MONGO_URL", None), None);
        assert_eq!(proposed("MONGO_USER", None).as_deref(), Some("root"));
    }

    #[test]
    fn ignores_addresses_inside_the_docker_network() {
        let text = "services:\n  web:\n    build: .\n    environment:\n      \
                    DATABASE_URL: postgres://app@db:5432/app\n      DB_HOST: db\n      \
                    LOG_LEVEL: debug\n  db:\n    image: postgres:17\n    ports: ['5433:5432']\n";
        let services = parse(text, &no_env).unwrap();
        let value = |name| propose(name, &services, None).map(|proposal| proposal.value);
        let database = value("DATABASE_URL");
        assert_eq!(
            database.as_deref(),
            Some("postgres://postgres@localhost:5433/postgres")
        );
        assert_eq!(value("DB_HOST").as_deref(), Some("localhost"));
        assert_eq!(value("LOG_LEVEL").as_deref(), Some("debug"));
    }

    #[test]
    fn from_decorator_picks_the_service() {
        assert_eq!(
            proposed("PRIMARY", Some("mongo")).as_deref(),
            Some("mongodb://root:example@localhost:27017/?authSource=admin")
        );
        assert_eq!(
            proposed("CACHE_URL", Some("cache")).as_deref(),
            Some("redis://localhost:6380")
        );
        assert_eq!(proposed("DATABASE_URL", Some("missing")), None);
        let proposal = propose("DATABASE_URL", &services(), Some("db")).unwrap();
        assert_eq!(proposal.service, "db");
    }

    #[test]
    fn interpolates_like_compose() {
        let lookup = |name: &str| match name {
            "SET" => Some("value".to_owned()),
            "EMPTY" => Some(String::new()),
            _ => None,
        };
        let cases = [
            ("${SET}", Some("value")),
            ("$SET/x", Some("value/x")),
            ("${MISSING:-fallback}", Some("fallback")),
            ("${EMPTY:-fallback}", Some("fallback")),
            ("${EMPTY-fallback}", Some("")),
            ("${MISSING-${SET}}", Some("value")),
            ("$$SET", Some("$SET")),
            ("cost: 5$", Some("cost: 5$")),
            ("${MISSING}", None),
            ("${MISSING:?required}", None),
        ];
        for (text, expected) in cases {
            assert_eq!(interpolate(text, &lookup).as_deref(), expected, "{text}");
        }
    }

    #[test]
    fn uses_lookup_values() {
        let lookup = |name: &str| (name == "MINIO_USER").then(|| "local".to_owned());
        let services = parse(COMPOSE, &lookup).unwrap();
        let proposal = propose("MINIO_ROOT_USER", &services, None).unwrap();
        assert_eq!(proposal.value, "local");
    }

    #[test]
    fn handles_odd_files() {
        assert_eq!(parse("", &no_env).unwrap(), Vec::<Service>::new());
        assert_eq!(
            parse("version: '3'\n", &no_env).unwrap(),
            Vec::<Service>::new()
        );
        assert!(parse("services: [unclosed", &no_env).is_err());
        assert_eq!(encode("a b/é"), "a%20b%2F%C3%A9");
    }
}
