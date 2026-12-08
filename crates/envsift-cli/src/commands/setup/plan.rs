//! Proposals for `envsift setup`: where a value for each variable can come from.
//!
//! Order: team mode, compose services, `@generate` (or the known variable's generator), then the
//! example file's default. Proposals that fail the variable's `@type`/`@pattern` are skipped.

use envsift_core::compose::{self, Service};
use envsift_core::rules::known_var;
use envsift_core::schema::{Generate, GenerateError, SchemaItem};
use zeroize::Zeroizing;

/// Where a value came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Team mode (`.envsift/<env>.env`).
    Team,
    /// A compose service.
    Compose(String),
    /// Generated with `@generate`.
    Generated,
    /// The value in `.env.example`.
    Default,
    /// Typed by the user.
    Input,
}

impl Source {
    /// Short label, for example `compose:db`.
    pub fn label(&self) -> String {
        match self {
            Self::Team => "team".to_owned(),
            Self::Compose(service) => format!("compose:{service}"),
            Self::Generated => "generated".to_owned(),
            Self::Default => "default".to_owned(),
            Self::Input => "input".to_owned(),
        }
    }
}

/// A suggested value.
pub struct Proposal {
    /// The value. Never printed.
    pub value: Zeroizing<String>,
    /// Where it came from.
    pub source: Source,
}

/// Everything proposals are made from.
pub struct Sources<'a> {
    /// Decrypted team values, when team mode is set up and readable.
    pub team: Option<&'a [(String, Zeroizing<String>)]>,
    /// Services from the compose file.
    pub services: &'a [Service],
}

/// How to make a value for `@generate`.
pub type Generator<'a> = &'a dyn Fn(Generate) -> Result<String, GenerateError>;

/// The best proposal for `item`, if any.
pub fn propose(
    item: &SchemaItem,
    sources: &Sources<'_>,
    generate: Generator<'_>,
) -> Result<Option<Proposal>, GenerateError> {
    let team_value = sources.team.and_then(|values| {
        values
            .iter()
            .find(|(name, value)| *name == item.name && !value.is_empty())
    });
    if let Some((_, value)) = team_value {
        return Ok(Some(Proposal {
            value: value.clone(),
            source: Source::Team,
        }));
    }
    let from = item.from_compose.as_deref();
    if let Some(found) = compose::propose(&item.name, sources.services, from) {
        if item.validate(&found.value).is_ok() {
            return Ok(Some(Proposal {
                value: Zeroizing::new(found.value),
                source: Source::Compose(found.service),
            }));
        }
    }
    if let Some(spec) = generator_for(item) {
        return Ok(Some(Proposal {
            value: Zeroizing::new(generate(spec)?),
            source: Source::Generated,
        }));
    }
    let default = item
        .default_value()
        .filter(|value| item.validate(value).is_ok());
    Ok(default.map(|value| Proposal {
        value: Zeroizing::new(value.to_owned()),
        source: Source::Default,
    }))
}

/// `@generate`, else the generator of the known variable with this name.
pub fn generator_for(item: &SchemaItem) -> Option<Generate> {
    item.generate.or_else(|| {
        known_var(&item.name)
            .and_then(|known| known.generate.as_deref())
            .and_then(Generate::parse)
    })
}

/// Docs link: `@docs`, else the known variable's docs.
pub fn docs_for(item: &SchemaItem) -> Option<&str> {
    item.docs
        .as_deref()
        .or_else(|| known_var(&item.name).and_then(|known| known.docs_url.as_deref()))
}

/// Description: the comment above the variable, else the known variable's description.
pub fn description_for(item: &SchemaItem) -> Option<&str> {
    item.description
        .as_deref()
        .or_else(|| known_var(&item.name).map(|known| known.description.as_str()))
}

/// Whether `name` has no value yet in the existing `.env` (missing or empty).
pub fn needs_value(existing: &[(String, Zeroizing<String>)], name: &str) -> bool {
    existing
        .iter()
        .rev()
        .find(|(key, _)| key == name)
        .is_none_or(|(_, value)| value.is_empty())
}

#[cfg(test)]
mod tests {
    use envsift_core::schema;

    use super::*;

    const COMPOSE: &str = "services:\n  db:\n    image: postgres:17\n    environment:\n      \
                           POSTGRES_PASSWORD: app\n    ports: ['5433:5432']\n";

    fn fixed(spec: Generate) -> Result<String, GenerateError> {
        Ok(spec.generate_with(|bytes| bytes.fill(1)))
    }

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, Zeroizing<String>)> {
        items
            .iter()
            .map(|(name, value)| ((*name).to_owned(), Zeroizing::new((*value).to_owned())))
            .collect()
    }

    fn proposals(example: &str, team: Option<&[(String, Zeroizing<String>)]>) -> Vec<String> {
        let schema = schema::parse(example);
        let services = compose::parse(COMPOSE, &|_: &str| None).unwrap();
        let sources = Sources {
            team,
            services: &services,
        };
        schema
            .items
            .iter()
            .map(|item| match propose(item, &sources, &fixed).unwrap() {
                Some(proposal) => format!(
                    "{}={} ({})",
                    item.name,
                    proposal.value.as_str(),
                    proposal.source.label()
                ),
                None => format!("{}: none", item.name),
            })
            .collect()
    }

    #[test]
    fn proposes_from_each_source() {
        let example = "DATABASE_URL=\n# @generate hex:2\nSESSION_SECRET=\nPORT=3000\n\
                       API_KEY=your-key\n# @from compose:db\nPRIMARY=\n";
        assert_eq!(
            proposals(example, None),
            [
                "DATABASE_URL=postgres://postgres:app@localhost:5433/postgres (compose:db)",
                "SESSION_SECRET=0101 (generated)",
                "PORT=3000 (default)",
                "API_KEY: none",
                "PRIMARY=postgres://postgres:app@localhost:5433/postgres (compose:db)",
            ]
        );
    }

    #[test]
    fn team_values_win() {
        let team = pairs(&[("DATABASE_URL", "from-team"), ("PORT", "")]);
        let result = proposals("DATABASE_URL=\nPORT=3000\n", Some(team.as_slice()));
        assert_eq!(
            result,
            ["DATABASE_URL=from-team (team)", "PORT=3000 (default)"]
        );
    }

    #[test]
    fn skips_proposals_that_fail_validation() {
        let result = proposals(
            "# @type=email\nDATABASE_URL=\n# @type=port\nPORT=abc\n",
            None,
        );
        assert_eq!(result, ["DATABASE_URL: none", "PORT: none"]);
    }

    #[test]
    fn finds_missing_and_empty_values() {
        let existing = pairs(&[("A", "1"), ("B", ""), ("C", "x"), ("C", "")]);
        assert!(!needs_value(&existing, "A"));
        assert!(needs_value(&existing, "B"));
        assert!(needs_value(&existing, "C"), "the last assignment wins");
        assert!(needs_value(&existing, "D"));
    }

    #[test]
    fn labels_sources() {
        let labels: Vec<String> = [
            Source::Team,
            Source::Compose("db".into()),
            Source::Generated,
            Source::Default,
            Source::Input,
        ]
        .iter()
        .map(Source::label)
        .collect();
        assert_eq!(
            labels,
            ["team", "compose:db", "generated", "default", "input"]
        );
    }
}
