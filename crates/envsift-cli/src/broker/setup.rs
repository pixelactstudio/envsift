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

/// Claude Code permission rules that keep agents away from secrets. The order matters: a rule that
/// starts with `!` takes files out of the rules before it, so templates stay readable. Names
/// without a slash match in every folder. `//**` also covers folders above the one Claude Code
/// was started in, but nothing can be taken out of it, so it only lists exact names.
pub const DENY_RULES: &[&str] = &[
    "Read(.env)",
    "Read(.env.*)",
    "Read(.envrc)",
    "Read(!.env.example)",
    "Read(!.env.*.example)",
    "Read(!.env.sample)",
    "Read(!.env.template)",
    "Read(!.env.dist)",
    "Read(//**/.env)",
    "Read(//**/.env.local)",
    "Read(//**/.env.production)",
    "Read(~/.ssh/**)",
    "Read(~/.aws/**)",
    "Read(~/.config/envsift/**)",
    "Read(~/Library/Application Support/envsift/**)",
    "Edit(**/.envsift/agent.toml)",
    "Edit(~/.local/state/envsift/**)",
    "Bash(printenv*)",
    "Bash(envsift agent approve*)",
    "Bash(envsift agent grant*)",
    "Bash(envsift agent trust*)",
    "Bash(envsift agent unattended*)",
    "Bash(envsift agent resume*)",
];

/// Rules of earlier versions. They only covered the top folder, and they blocked templates.
const OLD_RULES: &[&str] = &["Read(./.env*)", "Bash(cat .env*)"];

/// First line of the envsift block in `AGENTS.md`.
pub const BLOCK_START: &str = "<!-- envsift:start -->";
/// Last line of the envsift block in `AGENTS.md`.
pub const BLOCK_END: &str = "<!-- envsift:end -->";

const BLOCK_BODY: &str = "\
## Secrets and env files

This project keeps secret values away from agents with [EnvSift](https://envsift.damnlabs.com).

- Do not read `.env*` files and do not print environment variables.
- `.env.example` and other templates are fine to read. They hold names, not secrets.
- Run commands that need env values with `envsift exec -- <command>`. Values reach the command,
  and secret values are replaced with `[NAME]` in its output.
- Prefer the `envsift` MCP tools: `env_describe` (names and shapes), `env_missing` (variables the
  code uses but nobody defined), `run_with_env` (run a command with values) and `request_value`
  (ask the user to enter a value; you never see it).
- Live keys, production and other protected environments need a person's approval. When a command
  says so, ask the person to run the `envsift agent approve` line it prints in their own terminal,
  then run the same command again. You cannot approve it yourself.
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

/// Puts the [`DENY_RULES`] into `permissions.deny`, in their order and after the user's own rules,
/// and removes [`OLD_RULES`]. `None` when nothing has to change.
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
    let present = deny.iter().filter(|item| is_one_of(item, DENY_RULES));
    let in_order = present
        .filter_map(Json::as_str)
        .eq(DENY_RULES.iter().copied());
    if in_order && !deny.iter().any(|item| is_one_of(item, OLD_RULES)) {
        return Ok(None);
    }
    deny.retain(|item| !is_one_of(item, DENY_RULES) && !is_one_of(item, OLD_RULES));
    deny.extend(
        DENY_RULES
            .iter()
            .map(|rule| Json::String((*rule).to_owned())),
    );
    Ok(Some(root.to_pretty()?))
}

fn is_one_of(item: &Json, rules: &[&str]) -> bool {
    item.as_str().is_some_and(|rule| rules.contains(&rule))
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

    fn deny_rules(settings: &str) -> Vec<String> {
        let value: serde_json::Value = serde_json::from_str(settings).unwrap();
        serde_json::from_value(value["permissions"]["deny"].clone()).unwrap()
    }

    #[test]
    fn adds_deny_rules_after_the_users_own() {
        let existing = r#"{"model": "x", "permissions": {"allow": ["Bash(ls)"],
            "deny": ["Read(./secrets/**)", "Bash(printenv*)", "Read(./.env*)"]}}"#;
        let merged = merge_claude_settings(Some(existing)).unwrap().unwrap();
        let mut expected = vec!["Read(./secrets/**)"];
        expected.extend(DENY_RULES);
        assert_eq!(deny_rules(&merged), expected);
        let position = |key: &str| merged.find(&format!("\"{key}\"")).unwrap();
        assert!(position("model") < position("permissions"));
        assert!(position("allow") < position("deny"));
        assert_eq!(merge_claude_settings(Some(&merged)).unwrap(), None);

        // An exception before the rule it belongs to has no effect, so the order is repaired.
        let wrong_order = merged
            .replace("Read(!.env.example)", "x")
            .replace("Read(./secrets/**)", "Read(!.env.example)");
        let repaired = merge_claude_settings(Some(&wrong_order)).unwrap().unwrap();
        assert_eq!(deny_rules(&repaired)[1..], *DENY_RULES);
    }

    /// What Claude Code does with file rules: gitignore patterns, where the last match counts.
    /// Only knows the pattern shapes that are used here.
    fn is_denied(path: &str) -> bool {
        let name = path.rsplit('/').next().unwrap();
        let glob = |pattern: &str| match pattern.split_once('*') {
            None => name == pattern,
            Some((start, end)) => {
                name.len() >= start.len() + end.len()
                    && name.starts_with(start)
                    && name.ends_with(end)
            }
        };
        let rules = DENY_RULES
            .iter()
            .filter_map(|rule| rule.strip_prefix("Read(")?.strip_suffix(')'))
            .filter(|pattern| !pattern.starts_with('~'));
        let (everywhere, relative): (Vec<&str>, Vec<&str>) =
            rules.partition(|pattern| pattern.starts_with("//**/"));
        let mut denied = false;
        for pattern in relative {
            if let Some(exception) = pattern.strip_prefix('!') {
                denied &= !glob(exception);
            } else {
                denied |= glob(pattern);
            }
        }
        denied
            || everywhere
                .iter()
                .any(|pattern| glob(&pattern["//**/".len()..]))
    }

    #[test]
    fn env_files_are_denied_and_templates_are_not() {
        for path in [
            ".env",
            ".env.local",
            "apps/api/v2/.env",
            "apps/web/.env.production.local",
            ".env.appStore",
            "packages/db/.envrc",
        ] {
            assert!(is_denied(path), "{path}");
        }
        for path in [
            ".env.example",
            "apps/api/v2/.env.example",
            ".env.appStore.example",
            "apps/web/.env.sample",
            "src/environment.ts",
            ".envsift/agent.toml",
        ] {
            assert!(!is_denied(path), "{path}");
        }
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
