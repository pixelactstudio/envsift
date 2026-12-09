//! What `envsift agent init` writes: the MCP server in `.mcp.json`, deny rules in
//! `.claude/settings.json` and a marked block in `AGENTS.md`.
//!
//! Existing JSON keeps its keys, their order and its other content; envsift only adds what is
//! missing. The `AGENTS.md` block is replaced in place on later runs, so running init twice
//! changes nothing.

use std::path::Path;

use super::json::{Json, field_or_insert};
use crate::error::CliError;
use crate::share::failed;
use crate::share::files::read_optional;

/// MCP config file, relative to the project root.
pub const MCP_JSON: &str = ".mcp.json";
/// Claude Code project settings, relative to the project root.
pub const CLAUDE_SETTINGS: &str = ".claude/settings.json";
/// Agent instructions, relative to the project root.
pub const AGENTS_MD: &str = "AGENTS.md";

/// Name of the MCP server in `.mcp.json`.
pub const SERVER_NAME: &str = "envsift";

/// Claude Code permission rules that keep agents away from secrets.
pub const DENY_RULES: &[&str] = &[
    "Read(./.env*)",
    "Read(~/.ssh/**)",
    "Read(~/.aws/**)",
    "Bash(cat .env*)",
    "Bash(printenv*)",
    "Bash(envsift agent grant*)",
];

/// First line of the envsift block in `AGENTS.md`.
pub const BLOCK_START: &str = "<!-- envsift:start -->";
/// Last line of the envsift block in `AGENTS.md`.
pub const BLOCK_END: &str = "<!-- envsift:end -->";

const BLOCK_BODY: &str = "\
## Secrets and env files

This project keeps secret values away from agents with [EnvSift](https://envsift.damnlabs.com).

- Do not read `.env*` files and do not print environment variables.
- Run commands that need env values with `envsift exec -- <command>`. Values reach the command,
  and secret values are replaced with `[NAME]` in its output.
- Prefer the `envsift` MCP tools: `env_describe` (names and shapes), `env_missing` (variables the
  code uses but nobody defined), `run_with_env` (run a command with values) and `request_value`
  (ask the user to enter a value; you never see it).
- Production and other protected environments need a person's approval: they run
  `envsift agent grant <env>` in their own terminal. Never run it yourself.
- Never ask for secret values in chat.
";

/// One file `agent init` creates or changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// Path relative to the project root, with `/` separators.
    pub path: &'static str,
    /// Current content, `None` when the file does not exist.
    pub before: Option<String>,
    /// New content.
    pub after: String,
}

/// Merges envsift's part into a file's current content; `None` when it is already there.
type Merge = fn(Option<&str>) -> Result<Option<String>, CliError>;

/// The changes `agent init` would make in the project at `root`. Files that are already set up
/// are left out.
pub fn plan(root: &Path) -> Result<Vec<FileChange>, CliError> {
    let mut changes = Vec::new();
    let steps: [(&'static str, Merge); 3] = [
        (MCP_JSON, merge_mcp_json),
        (CLAUDE_SETTINGS, merge_claude_settings),
        (AGENTS_MD, merge_agents_md),
    ];
    for (path, merge) in steps {
        let before = read_optional(&root.join(path))?;
        if let Some(after) = merge(before.as_deref())? {
            changes.push(FileChange {
                path,
                before,
                after,
            });
        }
    }
    Ok(changes)
}

/// Adds the envsift server to `.mcp.json`. `None` when it is already there.
pub fn merge_mcp_json(existing: Option<&str>) -> Result<Option<String>, CliError> {
    let mut root = parse_object(existing, MCP_JSON)?;
    let fields = root
        .as_object_mut()
        .ok_or_else(|| not_an_object(MCP_JSON))?;
    let servers = field_or_insert(fields, "mcpServers", Json::Object(Vec::new()));
    let servers = servers
        .as_object_mut()
        .ok_or_else(|| not_an_object("mcpServers in .mcp.json"))?;
    if servers.iter().any(|(name, _)| name == SERVER_NAME) {
        return Ok(None);
    }
    let server = Json::Object(vec![
        ("command".into(), Json::String("envsift".into())),
        ("args".into(), Json::Array(vec![Json::String("mcp".into())])),
    ]);
    servers.push((SERVER_NAME.to_owned(), server));
    Ok(Some(root.to_pretty()?))
}

/// Adds the missing [`DENY_RULES`] to `permissions.deny`. `None` when all are there.
pub fn merge_claude_settings(existing: Option<&str>) -> Result<Option<String>, CliError> {
    let mut root = parse_object(existing, CLAUDE_SETTINGS)?;
    let fields = root
        .as_object_mut()
        .ok_or_else(|| not_an_object(CLAUDE_SETTINGS))?;
    let permissions = field_or_insert(fields, "permissions", Json::Object(Vec::new()));
    let permissions = permissions
        .as_object_mut()
        .ok_or_else(|| not_an_object("permissions in .claude/settings.json"))?;
    let deny = field_or_insert(permissions, "deny", Json::Array(Vec::new()));
    let Some(deny) = deny.as_array_mut() else {
        return Err(failed(
            "agent_init",
            "permissions.deny in .claude/settings.json is not a list",
        ));
    };
    let mut added = false;
    for rule in DENY_RULES {
        if !deny.iter().any(|item| item.as_str() == Some(*rule)) {
            deny.push(Json::String((*rule).to_owned()));
            added = true;
        }
    }
    if !added {
        return Ok(None);
    }
    Ok(Some(root.to_pretty()?))
}

/// The envsift block with its markers and a final line break.
pub fn agents_block() -> String {
    format!("{BLOCK_START}\n{BLOCK_BODY}{BLOCK_END}\n")
}

/// Writes or refreshes the envsift block in `AGENTS.md`. `None` when it is up to date.
pub fn merge_agents_md(existing: Option<&str>) -> Result<Option<String>, CliError> {
    let block = agents_block();
    let Some(text) = existing else {
        return Ok(Some(format!("# Agent instructions\n\n{block}")));
    };
    let marked = text.find(BLOCK_START).and_then(|start| {
        let end = text[start..].find(BLOCK_END)? + start + BLOCK_END.len();
        Some((start, end))
    });
    let updated = if let Some((start, end)) = marked {
        let rest = &text[end..];
        let rest = rest
            .strip_prefix("\r\n")
            .or_else(|| rest.strip_prefix('\n'))
            .unwrap_or(rest);
        format!("{}{block}{rest}", &text[..start])
    } else {
        let mut updated = text.to_owned();
        if !updated.is_empty() {
            if !updated.ends_with('\n') {
                updated.push('\n');
            }
            updated.push('\n');
        }
        updated.push_str(&block);
        updated
    };
    Ok((updated != text).then_some(updated))
}

fn parse_object(existing: Option<&str>, file: &str) -> Result<Json, CliError> {
    let Some(text) = existing.filter(|text| !text.trim().is_empty()) else {
        return Ok(Json::Object(Vec::new()));
    };
    Json::parse(text).map_err(|error| {
        failed(
            "agent_init",
            format!("{file} is not valid JSON ({error}); fix it and run again"),
        )
    })
}

fn not_an_object(what: &str) -> CliError {
    failed("agent_init", format!("{what} is not a JSON object"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_the_mcp_server_once() {
        let created = merge_mcp_json(None).unwrap().unwrap();
        assert_eq!(
            created,
            "{\n  \"mcpServers\": {\n    \"envsift\": {\n      \"command\": \"envsift\",\n      \
             \"args\": [\n        \"mcp\"\n      ]\n    }\n  }\n}\n"
        );
        assert_eq!(merge_mcp_json(Some(&created)).unwrap(), None);

        let existing = r#"{"mcpServers": {"other": {"command": "x"}}, "extra": 1}"#;
        let merged = merge_mcp_json(Some(existing)).unwrap().unwrap();
        let other = merged.find("\"other\"").unwrap();
        let envsift = merged.find("\"envsift\"").unwrap();
        let extra = merged.find("\"extra\"").unwrap();
        assert!(other < envsift && envsift < extra, "{merged}");
        assert!(merge_mcp_json(Some("[1]")).is_err());
        assert!(merge_mcp_json(Some("{nope")).is_err());
    }

    #[test]
    fn adds_missing_deny_rules_in_order() {
        let existing = r#"{"model": "x", "permissions": {"allow": ["Bash(ls)"],
            "deny": ["Read(./secrets/**)", "Bash(printenv*)"]}}"#;
        let merged = merge_claude_settings(Some(existing)).unwrap().unwrap();
        let value: serde_json::Value = serde_json::from_str(&merged).unwrap();
        let deny: Vec<&str> = value["permissions"]["deny"]
            .as_array()
            .unwrap()
            .iter()
            .map(|rule| rule.as_str().unwrap())
            .collect();
        assert_eq!(deny[..2], ["Read(./secrets/**)", "Bash(printenv*)"]);
        assert_eq!(deny.len(), 2 + DENY_RULES.len() - 1);
        let position = |key: &str| merged.find(&format!("\"{key}\"")).unwrap();
        assert!(position("model") < position("permissions"));
        assert!(position("allow") < position("deny"));
        assert_eq!(merge_claude_settings(Some(&merged)).unwrap(), None);
    }

    #[test]
    fn keeps_one_block_in_agents_md() {
        let created = merge_agents_md(None).unwrap().unwrap();
        assert!(created.starts_with("# Agent instructions\n\n<!-- envsift:start -->\n"));
        assert_eq!(merge_agents_md(Some(&created)).unwrap(), None);

        let existing = "# Rules\n\nBe nice.";
        let appended = merge_agents_md(Some(existing)).unwrap().unwrap();
        assert!(appended.starts_with("# Rules\n\nBe nice.\n\n<!-- envsift:start -->\n"));
        assert_eq!(merge_agents_md(Some(&appended)).unwrap(), None);

        let outdated = format!("intro\n{BLOCK_START}\nold text\n{BLOCK_END}\nafter\n");
        let refreshed = merge_agents_md(Some(&outdated)).unwrap().unwrap();
        assert_eq!(refreshed, format!("intro\n{}after\n", agents_block()));
        assert_eq!(refreshed.matches(BLOCK_START).count(), 1);
    }
}
