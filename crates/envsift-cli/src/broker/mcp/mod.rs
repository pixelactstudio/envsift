//! `envsift mcp`: a Model Context Protocol server over stdio.
//!
//! JSON-RPC 2.0 messages, one per line, protocol revision 2025-06-18. The server answers
//! `initialize`, `ping`, `tools/list` and `tools/call`; notifications need no answer, unknown
//! methods get -32601 and lines that are not JSON get -32700. When the client declares the
//! `elicitation` capability, tools can ask the user a question (`elicitation/create`) while a
//! call is running; other messages that arrive meanwhile are handled afterwards.
//!
//! Nothing but protocol messages is written to stdout. Tool results never contain values.

mod answers;
mod tools;

use std::collections::VecDeque;
use std::io::{BufRead, Write};

use serde_json::{Map, Value, json};

use crate::commands::Context;
use crate::error::CliError;
use crate::share::failed;

/// The protocol revision this server implements.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// Revisions a client may ask for; anything else gets [`PROTOCOL_VERSION`].
const KNOWN_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

const PARSE_ERROR: i64 = -32_700;
const INVALID_REQUEST: i64 = -32_600;
const METHOD_NOT_FOUND: i64 = -32_601;
const INVALID_PARAMS: i64 = -32_602;

const INSTRUCTIONS: &str = "EnvSift keeps this project's secret values away from you. Use \
    env_describe to see variable names and what the values look like, env_missing to find \
    variables the code uses but nobody defined, run_with_env to run a command with the values \
    (output is scrubbed), and request_value to ask the user for a value you never see. In a \
    monorepo, name the `app`. Do not read .env files. Live keys and protected environments need a \
    person's approval; only a person can give it.";

/// A JSON-RPC error answer.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RpcError {
    code: i64,
    message: String,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// The user's answer to an elicitation.
#[derive(Debug, Clone, PartialEq)]
enum Elicited {
    /// The user submitted the form.
    Accepted(Map<String, Value>),
    /// The user said no.
    Declined,
    /// The user dismissed the question, or the client failed to ask.
    Cancelled,
}

/// An MCP server reading requests from `reader` and writing answers to `writer`.
pub struct Server<'a, R, W> {
    ctx: &'a Context,
    reader: R,
    writer: W,
    /// Messages that arrived while the server waited for an elicitation answer.
    queue: VecDeque<Value>,
    /// Whether the client can answer `elicitation/create`.
    elicitation: bool,
    next_request: u64,
}

impl<'a, R: BufRead, W: Write> Server<'a, R, W> {
    /// A server for the project in `ctx`.
    pub fn new(ctx: &'a Context, reader: R, writer: W) -> Self {
        Self {
            ctx,
            reader,
            writer,
            queue: VecDeque::new(),
            elicitation: false,
            next_request: 0,
        }
    }

    /// Answers messages until the client closes its end.
    pub fn serve(&mut self) -> Result<(), CliError> {
        while let Some(message) = self.next_message()? {
            self.handle(&message)?;
        }
        Ok(())
    }

    fn next_message(&mut self) -> Result<Option<Value>, CliError> {
        if let Some(message) = self.queue.pop_front() {
            return Ok(Some(message));
        }
        self.read_message()
    }

    /// Reads the next JSON message. Lines that are not JSON get a parse error answer.
    fn read_message(&mut self) -> Result<Option<Value>, CliError> {
        loop {
            let mut line = Vec::new();
            let read = self
                .reader
                .read_until(b'\n', &mut line)
                .map_err(|error| CliError::io("reading from the MCP client", error))?;
            if read == 0 {
                return Ok(None);
            }
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            match serde_json::from_slice::<Value>(&line) {
                Ok(message) => return Ok(Some(message)),
                Err(_) => self.send_error(&Value::Null, PARSE_ERROR, "Parse error")?,
            }
        }
    }

    fn handle(&mut self, message: &Value) -> Result<(), CliError> {
        let Value::Object(object) = message else {
            return self.send_error(&Value::Null, INVALID_REQUEST, "Invalid Request");
        };
        let id = object.get("id").cloned();
        let method = object.get("method").and_then(Value::as_str);
        let valid = object.get("jsonrpc").and_then(Value::as_str) == Some("2.0");
        let is_response = object.contains_key("result") || object.contains_key("error");
        // Notifications (initialized, cancelled, ...) and late answers to our own requests get no
        // answer.
        let notification = method.is_some() && id.is_none();
        let late_answer = method.is_none() && id.is_some() && is_response;
        if notification || late_answer {
            return Ok(());
        }
        match (method, id) {
            (Some(method), Some(id)) if valid => {
                let params = object.get("params").cloned().unwrap_or(Value::Null);
                let response = match self.dispatch(method, &params) {
                    Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    Err(error) => error_message(&id, error.code, &error.message),
                };
                self.send(&response)
            }
            (_, id) => self.send_error(
                &id.unwrap_or(Value::Null),
                INVALID_REQUEST,
                "Invalid Request",
            ),
        }
    }

    fn dispatch(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
        match method {
            "initialize" => Ok(self.initialize(params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools::definitions() })),
            "tools/call" => self.call_tool(params),
            _ => Err(RpcError::new(
                METHOD_NOT_FOUND,
                format!("Method not found: {method}"),
            )),
        }
    }

    fn initialize(&mut self, params: &Value) -> Value {
        self.elicitation = params
            .pointer("/capabilities/elicitation")
            .is_some_and(Value::is_object);
        let version = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .filter(|version| KNOWN_VERSIONS.contains(version))
            .unwrap_or(PROTOCOL_VERSION);
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": {
                "name": "envsift",
                "title": "EnvSift secret broker",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "instructions": INSTRUCTIONS,
        })
    }

    /// Asks the user a question through the client and waits for the answer.
    fn elicit(&mut self, message: &str, schema: &Value) -> Result<Elicited, CliError> {
        self.next_request += 1;
        let id = format!("envsift-{}", self.next_request);
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "elicitation/create",
            "params": { "message": message, "requestedSchema": schema },
        }))?;
        loop {
            let Some(reply) = self.read_message()? else {
                return Err(failed("mcp_closed", "the MCP client closed the connection"));
            };
            if reply.get("method").is_some() {
                self.queue.push_back(reply);
                continue;
            }
            if reply.get("id").and_then(Value::as_str) != Some(id.as_str()) {
                continue;
            }
            let result = reply.get("result").cloned().unwrap_or(Value::Null);
            let answer = match result.get("action").and_then(Value::as_str) {
                Some("accept") => {
                    let content = result.get("content").and_then(Value::as_object);
                    Elicited::Accepted(content.cloned().unwrap_or_default())
                }
                Some("decline") => Elicited::Declined,
                _ => Elicited::Cancelled,
            };
            return Ok(answer);
        }
    }

    fn send(&mut self, message: &Value) -> Result<(), CliError> {
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        self.writer
            .write_all(&line)
            .and_then(|()| self.writer.flush())
            .map_err(|error| CliError::io("writing to the MCP client", error))
    }

    fn send_error(&mut self, id: &Value, code: i64, message: &str) -> Result<(), CliError> {
        self.send(&error_message(id, code, message))
    }
}

fn error_message(id: &Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::path::Path;

    use super::*;
    use crate::config::Paths;
    use crate::output::Output;

    fn context(root: &Path) -> Context {
        Context {
            output: Output::plain(),
            paths: Paths {
                config: root.join("config"),
                state: root.join("state"),
            },
            root: root.to_path_buf(),
        }
    }

    /// Feeds `input` lines to a server and returns the answers.
    fn exchange(ctx: &Context, input: &str) -> Vec<Value> {
        let mut output = Vec::new();
        Server::new(ctx, Cursor::new(input.as_bytes()), &mut output)
            .serve()
            .unwrap();
        String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn speaks_json_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path());
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{"elicitation":{}},"clientInfo":{"name":"t","version":"1"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n\nnot json\n",
            r#"{"jsonrpc":"2.0","id":"p","method":"ping"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"resources/list"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/list"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"nope"}}"#,
            "\n[1, 2]\n",
        );
        let answers = exchange(&ctx, input);
        assert_eq!(answers.len(), 7, "{answers:?}");
        assert_eq!(answers[0]["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(answers[0]["result"]["serverInfo"]["name"], "envsift");
        assert!(answers[0]["result"]["capabilities"]["tools"].is_object());
        assert_eq!(answers[1]["error"]["code"], PARSE_ERROR);
        let pong = json!({ "jsonrpc": "2.0", "id": "p", "result": {} });
        assert_eq!(answers[2], pong);
        assert_eq!(answers[3]["error"]["code"], METHOD_NOT_FOUND);
        let tools: Vec<&str> = answers[4]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            tools.join(","),
            "env_describe,env_missing,run_with_env,request_value"
        );
        assert_eq!(answers[5]["error"]["code"], INVALID_PARAMS);
        assert_eq!(answers[6]["error"]["code"], INVALID_REQUEST);
    }

    #[test]
    fn falls_back_to_its_own_protocol_version() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path());
        let input = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"1999-01-01","capabilities":{}}}"#;
        let answers = exchange(&ctx, &format!("{input}\n"));
        assert_eq!(answers[0]["result"]["protocolVersion"], PROTOCOL_VERSION);
    }
}
