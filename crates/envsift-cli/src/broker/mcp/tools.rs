//! The broker's MCP tools: `env_describe`, `env_missing`, `run_with_env` and `request_value`.
//!
//! Every result holds names, shapes, file names and scrubbed command output, never a value.

use std::collections::BTreeSet;
use std::io::{BufRead, Write};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use envsift_core::envfiles;
use envsift_core::parser::is_env_name;
use envsift_core::rules;
use envsift_core::scanner::{self, ScanOptions};
use envsift_core::shape::{ShapeKind, shape};
use envsift_core::time::now_unix;
use envsift_crypto::team::{self, Team};
use serde_json::{Map, Value, json};
use zeroize::Zeroizing;

use super::{Elicited, INVALID_PARAMS, RpcError, Server};
use crate::broker::audit::{Entry, Outcome};
use crate::broker::grants::Grants;
use crate::broker::policy::{Allow, Policy, Refusal, authorize};
use crate::broker::{log_run, process, values};
use crate::commands::Context;
use crate::commands::team::resolve_env;
use crate::error::CliError;
use crate::share::files::{read_optional, write_private};
use crate::share::{failed, gitignore, merge, team_env};

/// Most output kept per stream of `run_with_env`.
const OUTPUT_LIMIT: usize = 64 * 1024;
/// Default and longest run time of `run_with_env`.
const DEFAULT_TIMEOUT_SECONDS: u64 = 120;
const MAX_TIMEOUT_SECONDS: u64 = 600;
/// Usages listed per missing variable.
const USAGES_SHOWN: usize = 5;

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
        let env = values::env_name(string_arg(arguments, "env")?)?;
        refuse_if_denied(self.ctx, &env)?;
        let loaded = values::load(self.ctx, &env, None)?;
        let rules = rules::rules();
        let variables: Vec<Value> = loaded
            .variables
            .iter()
            .map(|variable| {
                let shape = shape(&variable.name, &variable.value);
                let secret_like = shape.kind == ShapeKind::Secret
                    || rules.is_secret_name(&variable.name)
                    || rules.is_secret_value(&variable.name, &variable.value);
                json!({
                    "name": variable.name,
                    "shape": shape,
                    "definedIn": variable.defined_in,
                    "secretLike": secret_like,
                })
            })
            .collect();
        Ok(structured_result(&json!({
            "env": env,
            "source": loaded.source,
            "variables": variables,
        })))
    }

    fn env_missing(&mut self, arguments: &Map<String, Value>) -> Result<Value, CliError> {
        let env = values::env_name(string_arg(arguments, "env")?)?;
        refuse_if_denied(self.ctx, &env)?;
        let root = &self.ctx.root;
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
        let env = values::env_name(string_arg(arguments, "env")?)?;
        let request = CommandRequest::parse(arguments.get("command"))?;
        let timeout = timeout_arg(arguments)?;
        let policy = Policy::load(&self.ctx.root)?;
        let grants = Grants::for_project(&self.ctx.paths.state, &self.ctx.root);
        match authorize(&policy, &grants, &env, now_unix()) {
            Ok(_) => {}
            Err(Refusal::NeedsGrant) if self.elicitation => {
                if !self.approve(&env, &request.display)? {
                    self.log(&env, &request.program, Outcome::NotGranted);
                    return Err(failed(
                        "agent_not_granted",
                        format!("the user did not approve running this with {env} values"),
                    ));
                }
            }
            Err(refusal) => {
                let outcome = match refusal {
                    Refusal::Denied => Outcome::Denied,
                    Refusal::NeedsGrant => Outcome::NotGranted,
                };
                self.log(&env, &request.program, outcome);
                return Err(refusal.into_error(&env));
            }
        }

        let loaded = values::load(self.ctx, &env, None)?;
        let scrubber = loaded.scrubber()?;
        let mut command = request.command();
        command.current_dir(&self.ctx.root);
        for variable in &loaded.variables {
            command.env(&variable.name, variable.value.as_str());
        }
        let captured = process::run_captured(
            &mut command,
            &request.program,
            &scrubber,
            OUTPUT_LIMIT,
            timeout,
        )?;
        let mut entry = Entry::new("mcp", &self.ctx.root, &env, &request.program, Outcome::Ran);
        entry.variables = loaded.names();
        entry.exit_code = Some(captured.exit_code);
        log_run(self.ctx, &entry);

        let note = if captured.timed_out {
            " (stopped after the timeout)"
        } else {
            ""
        };
        let text = format!(
            "exit code {}{note}\n\n--- stdout ---\n{}\n--- stderr ---\n{}",
            captured.exit_code, captured.stdout, captured.stderr
        );
        let structured = json!({
            "env": env,
            "exitCode": captured.exit_code,
            "stdout": captured.stdout,
            "stderr": captured.stderr,
            "truncated": captured.truncated,
            "timedOut": captured.timed_out,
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
        if let Some(env) = env {
            let env = values::env_name(Some(env))?;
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
            .map(|reason| format!(" Reason given: {reason}"))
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

    /// Asks the user to approve one run with a protected environment.
    fn approve(&mut self, env: &str, command: &str) -> Result<bool, CliError> {
        let message = format!(
            "An agent wants to run `{command}` with the values of the {env} environment. \
             Secret values are hidden in its output. Allow this run?"
        );
        let schema = json!({
            "type": "object",
            "properties": {
                "approve": { "type": "boolean", "title": "Allow this run", "default": false },
            },
            "required": ["approve"],
        });
        let answer = self.elicit(&message, &schema)?;
        Ok(match answer {
            Elicited::Accepted(content) => content
                .get("approve")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            Elicited::Declined | Elicited::Cancelled => false,
        })
    }

    fn log(&self, env: &str, program: &str, outcome: Outcome) {
        let entry = Entry::new("mcp", &self.ctx.root, env, program, outcome);
        log_run(self.ctx, &entry);
    }
}

/// The command of a `run_with_env` call.
struct CommandRequest {
    /// argv\[0\], or the shell for a command line.
    program: String,
    arguments: Vec<String>,
    /// The command as the user should see it when asked to approve it.
    display: String,
}

impl CommandRequest {
    fn parse(value: Option<&Value>) -> Result<Self, CliError> {
        let usage = || CliError::Usage(COMMAND_USAGE.into());
        match value {
            Some(Value::Array(items)) => {
                let words: Vec<String> = items
                    .iter()
                    .map(|item| item.as_str().map(str::to_owned))
                    .collect::<Option<_>>()
                    .ok_or_else(usage)?;
                let Some((program, arguments)) = words.split_first() else {
                    return Err(usage());
                };
                Ok(Self {
                    program: program.clone(),
                    arguments: arguments.to_vec(),
                    display: words.join(" "),
                })
            }
            Some(Value::String(line)) if !line.trim().is_empty() => Ok(Self::shell(line)),
            _ => Err(usage()),
        }
    }

    #[cfg(windows)]
    fn shell(line: &str) -> Self {
        Self {
            program: "cmd".into(),
            arguments: vec!["/C".into(), line.to_owned()],
            display: line.to_owned(),
        }
    }

    #[cfg(not(windows))]
    fn shell(line: &str) -> Self {
        Self {
            program: "sh".into(),
            arguments: vec!["-c".into(), line.to_owned()],
            display: line.to_owned(),
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.arguments);
        command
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

fn refuse_if_denied(ctx: &Context, env: &str) -> Result<(), CliError> {
    if Policy::load(&ctx.root)?.allow(env) == Allow::Deny {
        return Err(Refusal::Denied.into_error(env));
    }
    Ok(())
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
    gitignore::ensure_ignored(&ctx.root, &file_name)?;
    let path = ctx.root.join(&file_name);
    let existing = read_optional(&path)?.unwrap_or_default();
    let incoming: team_env::Values = vec![(name.to_owned(), value.clone())];
    let merged = merge::apply(&existing, &incoming)?;
    write_private(&path, merged.as_bytes())?;
    Ok(file_name)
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
        let request = CommandRequest::parse(Some(&list)).unwrap();
        assert_eq!(request.program, "npm");
        assert_eq!(request.arguments, ["run", "test"]);
        assert_eq!(request.display, "npm run test");
        let line = json!("echo hi");
        let shell = CommandRequest::parse(Some(&line)).unwrap();
        assert_eq!(shell.display, "echo hi");
        for bad in [json!([]), json!([1]), json!(""), json!({})] {
            assert!(CommandRequest::parse(Some(&bad)).is_err(), "{bad}");
        }
        assert!(CommandRequest::parse(None).is_err());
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
