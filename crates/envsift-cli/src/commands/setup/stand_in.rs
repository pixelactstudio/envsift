//! Example values that only stand in for a key of one's own, such as
//! `RESEND_API_KEY=resend-api-key`. The app starts with them, so they are written, but the feature
//! behind them does not work before somebody replaces them.

use envsift_core::rules::known_var;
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

/// Whether `value` is the example's and only stands in for one that everybody has to get for
/// themselves. What a service on this machine takes is real, also when it looks like `minioadmin`.
pub fn is_stand_in(item: &SchemaItem, value: &str, composes: &[ComposeFile]) -> bool {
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
    looks_wrong && !is_local(value, composes)
}

/// Letters only, which no random key has. `ENABLE_ACCESS_TOKEN=false` is a switch.
fn is_words(value: &str) -> bool {
    let is_switch = ["true", "false"].contains(&value.to_ascii_lowercase().as_str());
    let mut chars = value.chars();
    !is_switch && chars.all(|c| c.is_ascii_alphabetic() || matches!(c, ' ' | '-' | '.' | '_'))
}

/// Whether a service on this machine takes the value: it is the address of one, or a Compose file
/// has it too.
fn is_local(value: &str, composes: &[ComposeFile]) -> bool {
    let mut services = composes.iter().flat_map(|file| &file.services);
    split_url(value).is_some_and(|url| is_private_host(url.host))
        || services.any(|service| {
            let mut values = service.environment.values().flatten();
            values.any(|known| known == value)
        })
}

#[cfg(test)]
mod tests {
    use envsift_core::{compose, schema};

    use super::*;

    #[test]
    fn knows_values_that_only_stand_in_for_a_key() {
        let text = "services:\n  storage:\n    environment:\n      MINIO_ROOT_USER: minio\n";
        let composes = [ComposeFile {
            name: "compose.yaml".to_owned(),
            services: compose::parse(text, &|_: &str| None).unwrap(),
        }];
        let is_stand_in = |line: &str| {
            let item = schema::parse(line).items.remove(0);
            is_stand_in(&item, &item.example, &composes)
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
