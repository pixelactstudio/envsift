//! The broker's MCP tools: `env_describe`, `env_missing`, `run_with_env` and `request_value`.
//!
//! Every result holds names, shapes, file names and scrubbed command output, never a value.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, Write};
use std::path::Path;
use std::time::Duration;

use envsift_core::envfiles::{self, environment_of, is_env_file_name};
use envsift_core::parser::is_env_name;
use envsift_core::rules;
use envsift_core::scanner::{self, ScanOptions};
use envsift_core::shape::ShapeKind;
use envsift_crypto::team::{self, Team};
use serde_json::{Map, Value, json};
use zeroize::Zeroizing;

use super::{Elicited, INVALID_PARAMS, RpcError, Server};
use crate::broker::approvals::Question;
use crate::broker::caller::client_can_answer;
use crate::broker::display::{printable, shorten};
use crate::broker::gate::{self, refuse_if_denied};
use crate::broker::process::{self, Finished};
use crate::broker::{lock, values};
use crate::commands::Context;
use crate::commands::team::resolve_env;
use crate::error::CliError;
use crate::share::{failed, gitignore, merge, team_env};

/// Most output kept per stream of `run_with_env`.
const OUTPUT_LIMIT: usize = 64 * 1024;
/// Default and longest run time of `run_with_env`.
const DEFAULT_TIMEOUT_SECONDS: u64 = 120;
const MAX_TIMEOUT_SECONDS: u64 = 600;
/// Usages listed per missing variable.
const USAGES_SHOWN: usize = 5;
/// Longest reason an agent can give when it asks for a value.
const MAX_REASON: usize = 200;

const COMMAND_USAGE: &str =
    "`command` must be a non-empty list of strings, for example [\"npm\", \"test\"]";
const TIMEOUT_USAGE: &str = "`timeoutSeconds` must be a positive integer";

/// The `tools/list` entries.
pub(super) fn definitions() -> Value {
    json!([
        env_describe_definition(),
        env_missing_definition(),
        run_with_env_definition(),
        request_value_definition(),
    ])
}

fn env_property() -> Value {
    json!({
        "type": "string",
        "description": "Environment name, for example development or production. Default: development.",
    })
}

fn env_describe_definition() -> Value {
    json!({
        "name": "env_describe",
        "title": "Describe env variables",
        "description": "List the variables of an environment with the shape of each value (kind, provider, length, URL host) and the files that define it. Never returns values.",
        "inputSchema": {
            "type": "object",
            "properties": { "env": env_property() },
            "additionalProperties": false,
        },
        "annotations": { "readOnlyHint": true, "openWorldHint": false },
    })
}

fn env_missing_definition() -> Value {
    json!({
        "name": "env_missing",
        "title": "Find missing env variables",
        "description": "Find variables that the code reads or .env.example lists but that the environment does not define.",
        "inputSchema": {
            "type": "object",
            "properties": { "env": env_property() },
            "additionalProperties": false,
        },
        "annotations": { "readOnlyHint": true, "openWorldHint": false },
    })
}

fn run_with_env_definition() -> Value {
    json!({
        "name": "run_with_env",
        "title": "Run a command with env values",
        "description": "Run a command in the project root with the environment's values in its environment. Secret values in the output are replaced with [NAME]. Protected environments (production by default) need the user's approval.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "command": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": 1,
                    "description": "Program and arguments, for example [\"npm\", \"test\"]. A single string runs in the shell.",
                },
                "env": env_property(),
                "timeoutSeconds": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_TIMEOUT_SECONDS,
                    "description": "Stop the command after this many seconds. Default: 120.",
                },
            },
            "required": ["command"],
            "additionalProperties": false,
        },
        "annotations": { "destructiveHint": true, "openWorldHint": true },
    })
}

fn request_value_definition() -> Value {
    json!({
        "name": "request_value",
        "title": "Ask the user for a value",
        "description": "Ask the user to enter the value of a variable. The value is saved to the team files or .env and is never returned to you.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "pattern": "^[A-Za-z_][A-Za-z0-9_]*$",
                    "description": "Variable name, for example STRIPE_SECRET_KEY.",
                },
                "env": env_property(),
                "reason": {
                    "type": "string",
                    "description": "Why the value is needed, shown to the user.",
                },
            },
            "required": ["name"],
            "additionalProperties": false,
        },
        "annotations": { "readOnlyHint": false, "openWorldHint": false },
    })
}

impl<R: BufRead, W: Write> Server<'_, R, W> {
    /// Answers `tools/call`. Tool failures become results with `isError`.
    pub(super) fn call_tool(&mut self, params: &Value) -> Result<Value, RpcError> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::new(INVALID_PARAMS, "tools/call needs a tool name"))?;
        let empty = Map::new();
        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => &empty,
            Some(Value::Object(arguments)) => arguments,
            Some(_) => {
                return Err(RpcError::new(INVALID_PARAMS, "arguments must be an object"));
            }
        };
        // The gate says the same for `run_with_env`, and writes it to the log.
        if name != "run_with_env" {
            if let Err(error) = gate::refuse_when_paused(self.ctx) {
                return Ok(text_result(&error.to_string(), true));
            }
        }
        let outcome = match name {
            "env_describe" => self.env_describe(arguments),
            "env_missing" => self.env_missing(arguments),
            "run_with_env" => self.run_with_env(arguments),
            "request_value" => self.request_value(arguments),
            _ => {
                return Err(RpcError::new(
                    INVALID_PARAMS,
                    format!("Unknown tool: {name}"),
                ));
            }
        };
        Ok(outcome.unwrap_or_else(|error| text_result(&error.to_string(), true)))
    }

    fn env_describe(&mut self, arguments: &Map<String, Value>) -> Result<Value, CliError> {
        let env = values::env_name(&self.ctx.root, string_arg(arguments, "env")?)?;
        refuse_if_denied(self.ctx, &env)?;
        let (loaded, _) = values::load(self.ctx, &env, None)?;
        let rules = rules::rules();
        let variables: Vec<Value> = loaded
            .variables
            .iter()
            .map(|variable| {
                let shape = variable.shape();
                let held = variable.secrets_from();
                let secret_like = !held.is_empty()
                    || shape.kind == ShapeKind::Secret
                    || rules.is_secret_name(&variable.name)
                    || rules.is_secret_value(&variable.name, &variable.value);
                let mut described = json!({
                    "name": variable.name,
                    "shape": shape,
                    "definedIn": variable.defined_in,
                    "secretLike": secret_like,
                });
                if !held.is_empty() {
                    described["secretsFrom"] = json!(held);
                }
                described
            })
            .collect();
        Ok(structured_result(&json!({
            "env": env,
            "source": loaded.source,
            "variables": variables,
        })))
    }

    fn env_missing(&mut self, arguments: &Map<String, Value>) -> Result<Value, CliError> {
        let root = &self.ctx.root;
        let env = values::env_name(root, string_arg(arguments, "env")?)?;
        refuse_if_denied(self.ctx, &env)?;
        let (source, defined) = values::defined_names(root, &env)?;
        let scan = scanner::scan(root, &ScanOptions::default())
            .map_err(|error| failed("scan", error.to_string()))?;
        let examples = example_names(root)?;
        let mut wanted: BTreeSet<&str> = scan.variables().into_iter().collect();
        wanted.extend(examples.iter().map(String::as_str));
        let missing: Vec<Value> = wanted
            .into_iter()
            .filter(|name| !defined.iter().any(|known| known == name))
            .map(|name| {
                let usages: Vec<String> = scan
                    .usages_of(name)
                    .take(USAGES_SHOWN)
                    .map(|usage| format!("{}:{}", usage.file, usage.line))
                    .collect();
                json!({
                    "name": name,
                    "usedIn": usages,
                    "usages": scan.usages_of(name).count(),
                    "inExample": examples.contains(name),
                    "setInShell": values::in_process_env(name),
                })
            })
            .collect();
        Ok(structured_result(&json!({
            "env": env,
            "source": source,
            "defined": defined.len(),
            "missing": missing,
        })))
    }

    fn run_with_env(&mut self, arguments: &Map<String, Value>) -> Result<Value, CliError> {
        let ctx = self.ctx;
        let env = values::env_name(&ctx.root, string_arg(arguments, "env")?)?;
        let argv = command_arg(arguments.get("command"))?;
        let timeout = timeout_arg(arguments)?;
        let request = gate::Request {
            via: "mcp",
            env: &env,
            argv: &argv,
            identity: None,
            fake_keys: true,
        };
        let mut ask = |question: &Question| self.approve(question);
        let mut release = gate::release(ctx, &request, Some(&mut ask))?;
        let mut notes = release.notes();

        let program = &argv[0];
        let mut launch = lock::launch(program, &argv[1..], &ctx.root)?;
        release.apply(ctx, &mut launch)?;
        let captured = process::run_captured(
            &mut launch,
            program,
            &release.scrubber,
            OUTPUT_LIMIT,
            timeout,
        )?;
        let finished = Finished {
            exit_code: captured.exit_code,
            hidden: captured.passed.hidden,
            looks_refused: captured.passed.looks_refused,
        };
        notes.extend(release.finish(ctx, &finished));

        let timeout = if captured.timed_out {
            " (stopped after the timeout)"
        } else {
            ""
        };
        let about_keys = notes
            .iter()
            .fold(String::new(), |all, note| all + "\n" + note);
        let text = format!(
            "exit code {}{timeout}{about_keys}\n\n--- stdout ---\n{}\n--- stderr ---\n{}",
            captured.exit_code, captured.stdout, captured.stderr
        );
        let structured = json!({
            "env": env,
            "exitCode": captured.exit_code,
            "stdout": captured.stdout,
            "stderr": captured.stderr,
            "truncated": captured.truncated,
            "timedOut": captured.timed_out,
            "notes": notes,
        });
        Ok(json!({
            "content": [{ "type": "text", "text": text }],
            "structuredContent": structured,
            "isError": false,
        }))
    }

    fn request_value(&mut self, arguments: &Map<String, Value>) -> Result<Value, CliError> {
        let Some(name) = string_arg(arguments, "name")? else {
            return Err(CliError::Usage("`name` is required".into()));
        };
        if !is_env_name(name) {
            return Err(CliError::Usage(format!(
                "`{name}` is not a valid variable name"
            )));
        }
        let env = string_arg(arguments, "env")?;
        if env.is_some() {
            let env = values::env_name(&self.ctx.root, env)?;
            refuse_if_denied(self.ctx, &env)?;
        }
        if !self.elicitation {
            return Err(failed(
                "no_elicitation",
                format!(
                    "this MCP client cannot ask the user for input; ask the user to add {name} \
                     with `envsift team set {name}` or to edit their .env file"
                ),
            ));
        }
        let destination = destination(&self.ctx.root, env)?;
        let reason = string_arg(arguments, "reason")?
            .map(|reason| shorten(&printable(reason), MAX_REASON))
            .map(|reason| format!(" Reason the agent gives: {reason}"))
            .unwrap_or_default();
        let message = format!(
            "An agent asks for the value of {name}. It is saved to {destination} and is not \
             shown to the agent.{reason}"
        );
        let schema = json!({
            "type": "object",
            "properties": {
                "value": { "type": "string", "title": name, "description": "The value to save." },
            },
            "required": ["value"],
        });
        match self.elicit(&message, &schema)? {
            Elicited::Accepted(content) => {
                let value = content.get("value").and_then(Value::as_str).unwrap_or("");
                if value.is_empty() {
                    return Err(failed(
                        "no_value",
                        format!("no value was entered for {name}"),
                    ));
                }
                let value = Zeroizing::new(value.to_owned());
                let saved = store_value(self.ctx, env, name, &value)?;
                Ok(text_result(
                    &format!(
                        "Saved {name} to {saved}. The value is not shown to you; \
                         run_with_env passes it to commands."
                    ),
                    false,
                ))
            }
            Elicited::Declined => Err(failed(
                "declined",
                format!("the user declined to enter {name}"),
            )),
            Elicited::Cancelled => Err(failed(
                "cancelled",
                format!("the user did not enter {name}"),
            )),
        }
    }

    /// Asks the user, through the client, to approve one run. `None` when the client cannot ask,
    /// or when something else than the user could answer.
    fn approve(&mut self, question: &Question) -> Result<Option<bool>, CliError> {
        if !self.elicitation || !client_can_answer(&self.ctx.root) {
            return Ok(None);
        }
        let message = format!(
            "{}\n\nSecrets are hidden in its output. Allow this run?",
            question.text()
        );
        let schema = json!({
            "type": "object",
            "properties": {
                "approve": { "type": "boolean", "title": "Allow this run", "default": false },
            },
            "required": ["approve"],
        });
        let answer = self.elicit(&message, &schema)?;
        Ok(Some(match answer {
            Elicited::Accepted(content) => content
                .get("approve")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            Elicited::Declined | Elicited::Cancelled => false,
        }))
    }
}

/// Program and arguments of a `run_with_env` call. A single string runs in the shell.
fn command_arg(value: Option<&Value>) -> Result<Vec<String>, CliError> {
    let usage = || CliError::Usage(COMMAND_USAGE.into());
    match value {
        Some(Value::Array(items)) if !items.is_empty() => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect::<Option<_>>()
            .ok_or_else(usage),
        Some(Value::String(line)) if !line.trim().is_empty() => {
            let shell = if cfg!(windows) {
                ["cmd", "/C"]
            } else {
                ["sh", "-c"]
            };
            Ok(shell
                .into_iter()
                .chain([line.as_str()])
                .map(str::to_owned)
                .collect())
        }
        _ => Err(usage()),
    }
}

fn string_arg<'a>(
    arguments: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, CliError> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(CliError::Usage(format!("`{key}` must be a string"))),
    }
}

fn timeout_arg(arguments: &Map<String, Value>) -> Result<Duration, CliError> {
    let seconds = match arguments.get("timeoutSeconds") {
        None | Some(Value::Null) => DEFAULT_TIMEOUT_SECONDS,
        Some(value) => value
            .as_u64()
            .filter(|seconds| *seconds > 0)
            .ok_or_else(|| CliError::Usage(TIMEOUT_USAGE.into()))?,
    };
    Ok(Duration::from_secs(seconds.min(MAX_TIMEOUT_SECONDS)))
}

/// Names listed in the `.env.example` style templates at the project root.
fn example_names(root: &Path) -> Result<BTreeSet<String>, CliError> {
    let files = envfiles::discover(root).map_err(|error| failed("env_files", error.to_string()))?;
    Ok(files
        .iter()
        .filter(|file| file.is_example() && file.directory().is_empty())
        .flat_map(|file| file.document.keys())
        .map(str::to_owned)
        .collect())
}

/// Where `request_value` saves a value: the team file of the environment in team mode, else
/// `.env` (or `.env.<env>` for another environment).
fn destination(root: &Path, env: Option<&str>) -> Result<String, CliError> {
    if Team::exists(root) {
        let team = Team::load(root)?;
        let env = resolve_env(&team, env)?;
        return Ok(format!("{}/{env}.env", team::DIR));
    }
    Ok(plain_file(env))
}

fn plain_file(env: Option<&str>) -> String {
    match env {
        None | Some(team::DEFAULT_ENV) => ".env".to_owned(),
        Some(env) => format!(".env.{env}"),
    }
}

/// Saves `value` for `name`: encrypted in team mode, else merged into the plain env file after
/// making sure git ignores it. Returns the file it went to.
fn store_value(
    ctx: &Context,
    env: Option<&str>,
    name: &str,
    value: &Zeroizing<String>,
) -> Result<String, CliError> {
    if Team::exists(&ctx.root) {
        let team = Team::load(&ctx.root)?;
        let env = resolve_env(&team, env)?;
        let mut file = team.read_env(&env)?;
        let identities = crate::share::identities::load(ctx, None)?;
        let key = file.unlock(&identities)?;
        file.set_value(&key, name, value)?;
        team.write_env(&file)?;
        return Ok(format!("{}/{env}.env", team::DIR));
    }
    let file_name = plain_file(env);
    if ctx.root.join(".gitignore").is_symlink() {
        // Git does not read it then, and envsift would write into the file behind it.
        return Err(failed("strange_link", "`.gitignore` is a link"));
    }
    gitignore::ensure_ignored(&ctx.root, &file_name)?;
    let path = ctx.root.join(&file_name);
    refuse_strange_link(&path)?;
    let incoming: team_env::Values = vec![(name.to_owned(), value.clone())];
    lock::change_env_file(&path, |text| Ok(merge::apply(text, &incoming)?))?;
    Ok(file_name)
}

/// An env file may be a link to another env file. A link to anything else would put the value in
/// a file that agents can read.
fn refuse_strange_link(path: &Path) -> Result<(), CliError> {
    let link = fs::symlink_metadata(path).is_ok_and(|file| file.is_symlink());
    if !link {
        return Ok(());
    }
    let target = fs::canonicalize(path).ok();
    let name = target
        .as_deref()
        .and_then(Path::file_name)
        .and_then(OsStr::to_str);
    if name.is_some_and(|name| is_env_file_name(name) && environment_of(name) != "example") {
        return Ok(());
    }
    Err(failed(
        "strange_link",
        format!(
            "{} is a link to something else than an env file",
            path.display()
        ),
    ))
}

/// A result whose text is the pretty-printed structured content.
fn structured_result(structured: &Value) -> Value {
    let text = serde_json::to_string_pretty(structured).unwrap_or_default();
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": structured,
        "isError": false,
    })
}

fn text_result(text: &str, is_error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands() {
        let list = json!(["npm", "run", "test"]);
        assert_eq!(command_arg(Some(&list)).unwrap(), ["npm", "run", "test"]);
        let line = command_arg(Some(&json!("echo hi"))).unwrap();
        assert_eq!((line.len(), line[2].as_str()), (3, "echo hi"));
        for bad in [json!([]), json!([1]), json!(""), json!({})] {
            assert!(command_arg(Some(&bad)).is_err(), "{bad}");
        }
        assert!(command_arg(None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn values_only_go_to_env_files() {
        let dir = tempfile::tempdir().unwrap();
        let link = |name: &str, target: &str| {
            let path = dir.path().join(name);
            std::os::unix::fs::symlink(dir.path().join(target), &path).unwrap();
            path
        };
        for target in ["notes.txt", ".env.shared", ".env.example"] {
            fs::write(dir.path().join(target), "").unwrap();
        }
        assert!(refuse_strange_link(&dir.path().join(".env")).is_ok());
        assert!(refuse_strange_link(&link("a", ".env.shared")).is_ok());
        assert!(refuse_strange_link(&link("b", "notes.txt")).is_err());
        assert!(refuse_strange_link(&link("c", ".env.example")).is_err());
        assert!(refuse_strange_link(&link("d", "missing")).is_err());
    }

    #[test]
    fn reads_timeouts() {
        let mut arguments = Map::new();
        assert_eq!(timeout_arg(&arguments).unwrap(), Duration::from_secs(120));
        arguments.insert("timeoutSeconds".into(), json!(5000));
        assert_eq!(timeout_arg(&arguments).unwrap(), Duration::from_secs(600));
        arguments.insert("timeoutSeconds".into(), json!(0));
        assert!(timeout_arg(&arguments).is_err());
    }

    #[test]
    fn picks_plain_env_files() {
        assert_eq!(plain_file(None), ".env");
        assert_eq!(plain_file(Some("development")), ".env");
        assert_eq!(plain_file(Some("staging")), ".env.staging");
    }
}
