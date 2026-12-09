//! Schemas of the variables an app needs, and invalid values for `--break`.

use std::fmt::Write as _;

use envsift_core::shape::ShapeKind;
use serde_json::{Map, Value, json};

/// An invalid value of the same kind, used by `--break`. `None` when there is nothing useful
/// to break (empty values).
pub fn broken_value(kind: ShapeKind) -> Option<&'static str> {
    let value = match kind {
        ShapeKind::Url
        | ShapeKind::PostgresUrl
        | ShapeKind::MysqlUrl
        | ShapeKind::RedisUrl
        | ShapeKind::MongoUrl => "not-a-url",
        ShapeKind::Number => "not-a-number",
        ShapeKind::Boolean => "maybe",
        ShapeKind::Json => "{not json",
        ShapeKind::Email => "not-an-email",
        ShapeKind::Uuid => "not-a-uuid",
        ShapeKind::Jwt => "invalid.jwt.token",
        ShapeKind::PemPrivateKey | ShapeKind::PemCertificate => "-----BEGIN INVALID-----",
        ShapeKind::Base64 | ShapeKind::Hex | ShapeKind::Secret => "x",
        ShapeKind::Text => "\u{1}invalid",
        ShapeKind::Empty => return None,
    };
    Some(value)
}

fn zod_type(kind: ShapeKind) -> &'static str {
    match kind {
        ShapeKind::Url
        | ShapeKind::PostgresUrl
        | ShapeKind::MysqlUrl
        | ShapeKind::RedisUrl
        | ShapeKind::MongoUrl => "z.string().url()",
        ShapeKind::Email => "z.string().email()",
        ShapeKind::Uuid => "z.string().uuid()",
        ShapeKind::Number => "z.coerce.number()",
        ShapeKind::Boolean => "z.enum([\"true\", \"false\", \"1\", \"0\"])",
        _ => "z.string().min(1)",
    }
}

/// A zod object of the required variables.
pub fn zod(required: &[(String, ShapeKind)]) -> String {
    let mut text =
        String::from("import { z } from \"zod\";\n\nexport const envSchema = z.object({\n");
    for (name, kind) in required {
        let _ = writeln!(text, "  {name}: {},", zod_type(*kind));
    }
    text.push_str("});\n");
    text
}

/// A JSON Schema (draft 2020-12) of the required variables.
pub fn json_schema(required: &[(String, ShapeKind)]) -> Value {
    let mut properties = Map::new();
    for (name, kind) in required {
        let mut property = json!({ "type": "string", "minLength": 1 });
        let format = match kind {
            ShapeKind::Url
            | ShapeKind::PostgresUrl
            | ShapeKind::MysqlUrl
            | ShapeKind::RedisUrl
            | ShapeKind::MongoUrl => Some("uri"),
            ShapeKind::Email => Some("email"),
            ShapeKind::Uuid => Some("uuid"),
            _ => None,
        };
        if let Some(format) = format {
            property["format"] = json!(format);
        }
        if *kind == ShapeKind::Number {
            property["pattern"] = json!("^-?[0-9]+(\\.[0-9]+)?$");
        }
        properties.insert(name.clone(), property);
    }
    let names: Vec<&str> = required.iter().map(|(name, _)| name.as_str()).collect();
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Environment variables",
        "type": "object",
        "required": names,
        "properties": properties,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn required() -> Vec<(String, ShapeKind)> {
        vec![
            ("DATABASE_URL".to_owned(), ShapeKind::PostgresUrl),
            ("PORT".to_owned(), ShapeKind::Number),
            ("API_KEY".to_owned(), ShapeKind::Secret),
        ]
    }

    #[test]
    fn writes_zod() {
        assert_eq!(
            zod(&required()),
            "import { z } from \"zod\";\n\nexport const envSchema = z.object({\n  \
             DATABASE_URL: z.string().url(),\n  PORT: z.coerce.number(),\n  \
             API_KEY: z.string().min(1),\n});\n"
        );
    }

    #[test]
    fn writes_json_schema() {
        let schema = json_schema(&required());
        assert_eq!(
            schema["required"],
            json!(["DATABASE_URL", "PORT", "API_KEY"])
        );
        assert_eq!(schema["properties"]["DATABASE_URL"]["format"], "uri");
        assert_eq!(schema["properties"]["API_KEY"]["minLength"], 1);
        assert!(schema["properties"]["PORT"]["pattern"].is_string());
    }

    #[test]
    fn breaks_values_by_kind() {
        assert_eq!(broken_value(ShapeKind::RedisUrl), Some("not-a-url"));
        assert_eq!(broken_value(ShapeKind::Number), Some("not-a-number"));
        assert_eq!(broken_value(ShapeKind::Empty), None);
    }
}
