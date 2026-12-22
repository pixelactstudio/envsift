//! Example values that only stand in for a key of one's own, such as
//! `RESEND_API_KEY=resend-api-key`. The app starts with them, so they are written, but the feature
//! behind them does not work before somebody replaces them. A password that everybody knows is one
//! too: it works, and nobody should keep it.

use envsift_core::rules::{known_var, rules};
use envsift_core::schema::{SchemaItem, is_private_host, split_url};
use regex::Regex;

use super::plan::ComposeFile;

/// Name endings of what a service hands out. People choose names, ports and regions themselves.
const HANDED_OUT: &[&str] = &[
    "_DSN",
    "_ID",
    "_KEY",
    "_REST_API_URL",
    "_REST_URL",
    "_SECRET",
    "_SID",
    "_TOKEN",
    "_WEBHOOK_URL",
    "SUPABASE_URL",
];

/// The same for variables that nobody knows. A secret with another name can be any text.
const KEYS: &[&str] = &[
    "ACCESS_KEY",
    "ACCESS_KEY_ID",
    "ACCESS_TOKEN",
    "API_KEY",
    "API_SECRET",
    "API_TOKEN",
    "BOT_TOKEN",
    "CLIENT_SECRET",
];

/// The Compose files without the values that are in use, which prove nothing: `${API_KEY}` hands on
/// whatever is there.
#[derive(Default)]
pub struct Local {
    /// With only the values that the files have themselves.
    pub fixed: Vec<ComposeFile>,
    /// With the values from the example for `${NAME}`.
    pub filled: Vec<ComposeFile>,
}

/// Whether `value` is the example's and only stands in for one that everybody has to get for
/// themselves. What a service on this machine takes is real, also when it looks like `minioadmin`.
pub fn is_stand_in(item: &SchemaItem, value: &str, local: &Local) -> bool {
    if item.default_value() != Some(value) {
        return false;
    }
    let ends_with = |endings: &[&str]| endings.iter().any(|ending| item.name.ends_with(ending));
    let known = known_var(&item.name);
    let looks_wrong = match known.and_then(|known| known.format.as_deref()) {
        // A random text of one's own works for the ones with a generator.
        Some(format) => {
            let is_own = known.is_some_and(|known| known.generate.is_some());
            let fits = Regex::new(format).is_ok_and(|format| format.is_match(value));
            ends_with(HANDED_OUT) && !is_own && !fits
        }
        None => ends_with(KEYS) && is_words(value),
    };
    is_weak_secret(item, value, local) || (looks_wrong && !is_local(&item.name, value, local))
}

/// Whether `value` is a secret that everybody knows, such as `password`, and no service on this
/// machine takes it. The first password of a local database is often one.
fn is_weak_secret(item: &SchemaItem, value: &str, local: &Local) -> bool {
    let is_chosen_here = known_var(&item.name).is_some_and(|known| known.generate.is_some());
    rules().is_weak_value(value)
        && rules().is_secret_name(&item.name)
        && !is_chosen_here
        && !is_taken(&local.fixed, value, &|_| true)
        && !is_taken(&local.filled, value, &|_| true)
}

/// Letters only, which no random key has. `ENABLE_ACCESS_TOKEN=false` is a switch.
fn is_words(value: &str) -> bool {
    let is_switch = ["true", "false"].contains(&value.to_ascii_lowercase().as_str());
    let mut chars = value.chars();
    !is_switch && chars.all(|c| c.is_ascii_alphabetic() || matches!(c, ' ' | '-' | '.' | '_'))
}

/// Whether a service on this machine takes the value: it is the address of one, or a Compose file
/// has it too, or gives it to a service under another name.
fn is_local(name: &str, value: &str, local: &Local) -> bool {
    split_url(value).is_some_and(|url| is_private_host(url.host))
        || is_taken(&local.fixed, value, &|_| true)
        || is_taken(&local.filled, value, &|key| key != name)
}

/// Whether a service in one of the files gets `value` under a name that `counts`.
fn is_taken(files: &[ComposeFile], value: &str, counts: &dyn Fn(&str) -> bool) -> bool {
    let services = files.iter().flat_map(|file| &file.services);
    let mut values = services.flat_map(|service| &service.environment);
    values.any(|(key, known)| known.as_deref() == Some(value) && counts(key))
}

#[cfg(test)]
mod tests {
    use envsift_core::{compose, schema};

    use super::*;

    #[test]
    fn knows_passwords_that_only_a_local_service_takes() {
        let is_weak = |line: &str| {
            let item = schema::parse(line).items.remove(0);
            is_stand_in(&item, &item.example, &Local::default())
        };
        assert!(is_weak("E2E_QA_PASSWORD=password"));
        for line in [
            "POSTGRES_PASSWORD=password",
            "E2E_QA_PASSWORD=correct-horse",
            "APP_MODE=test",
        ] {
            assert!(!is_weak(line), "{line}");
        }
    }

    #[test]
    fn knows_values_that_only_stand_in_for_a_key() {
        let text = "services:\n  storage:\n    environment:\n      MINIO_ROOT_USER: minio\n      \
                    MINIO_ROOT_PASSWORD: ${S3_ACCESS_KEY}\n  app:\n    environment:\n      \
                    RESEND_API_KEY: ${RESEND_API_KEY}\n      QUEUE_ACCESS_KEY: worker\n";
        let is_stand_in = |line: &str| {
            let item = schema::parse(line).items.remove(0);
            let example = |name: &str| (name == item.name).then(|| item.example.clone());
            let read = |lookup: &dyn Fn(&str) -> Option<String>| ComposeFile {
                name: "compose.yaml".to_owned(),
                services: compose::parse(text, &lookup).unwrap(),
            };
            let local = Local {
                fixed: vec![read(&|_| None)],
                filled: vec![read(&example)],
            };
            is_stand_in(&item, &item.example, &local)
        };
        for line in [
            "RESEND_API_KEY=resend-api-key",
            "UPSTASH_REDIS_REST_URL=test",
            "AWS_ACCESS_KEY_ID=A123456789",
            "OPENPANEL_CLIENT_SECRET=something",
        ] {
            assert!(is_stand_in(line), "{line}");
        }
        for line in [
            "AWS_ACCESS_KEY_ID=minio",
            "S3_ACCESS_KEY=storage",
            "QUEUE_ACCESS_KEY=worker",
            "SUPABASE_URL=http://localhost:54321",
            "AWS_REGION=auto",
            "LOG_LEVEL=DEBUG",
            "REDIS_URL=localhost:6379",
            "APP_NAME=something",
            "ENABLE_ACCESS_TOKEN=false",
            "QDRANT_API_KEY=difyai123456",
            // No value of its own, so it is not used at all.
            "RESEND_API_KEY=your-api-key",
        ] {
            assert!(!is_stand_in(line), "{line}");
        }
    }
}
