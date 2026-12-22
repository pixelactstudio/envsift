//! AI coding tools: where they keep chats, approvals, file copies and MCP configs, and what is
//! in them. Clipboard histories are read the same way.
//!
//! Paths are relative to the home folder and cover Linux, macOS and Windows, so a copied home
//! reads the same everywhere. Tools change their formats often: finding nothing never means
//! that nothing was seen.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::io::{BufRead, BufReader, Read};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use aho_corasick::AhoCorasick;
use envsift_core::time::iso_from_unix;
use serde::Serialize;
use serde_json::{Map, Value};

use super::detect::{self, Found, Jwt, Names};
use super::exposed::LeftOut;
use super::known::Searcher;

/// Files listed before discovery stops.
const MAX_FILES: usize = 100_000;

/// Folders entered below a listed folder.
const MAX_DEPTH: usize = 8;

/// Longest transcript line read at once.
const MAX_LINE: u64 = 64 * 1024 * 1024;

/// JSON documents larger than this are searched as bytes.
const MAX_JSON: u64 = 64 * 1024 * 1024;

/// Text files larger than this are read line by line.
const MAX_WHOLE: u64 = 8 * 1024 * 1024;

/// Bytes read from a database at a time.
const CHUNK: usize = 1 << 20;

/// Longest run of printable bytes of a database searched at once, and what two runs share.
const MAX_RUN: usize = 16 * 1024;
const OVERLAP: usize = 1024;

/// Shorter strings cannot hold a secret worth reporting.
const MIN_TEXT: usize = 6;

/// Projects remembered by the tools that are looked at.
const MAX_PROJECTS: usize = 500;

/// Lines of a transcript worth reading even without a secret: they say which tool ran.
static CALLS: LazyLock<Option<AhoCorasick>> = LazyLock::new(|| {
    let marks = [
        "tool_use",
        "function_call",
        "custom_tool_call",
        "toolCall",
        "session_meta",
    ];
    AhoCorasick::new(marks).ok()
});

/// An AI coding tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tool {
    ClaudeCode,
    ClaudeDesktop,
    Codex,
    Cursor,
    GeminiCli,
    OpenCode,
    Copilot,
    VsCode,
    Windsurf,
    Aider,
    Continue,
    Zed,
    Cline,
    RooCode,
}

impl Tool {
    /// The product name.
    pub fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::ClaudeDesktop => "Claude Desktop",
            Self::Codex => "Codex",
            Self::Cursor => "Cursor",
            Self::GeminiCli => "Gemini CLI",
            Self::OpenCode => "OpenCode",
            Self::Copilot => "Copilot",
            Self::VsCode => "VS Code",
            Self::Windsurf => "Windsurf",
            Self::Aider => "Aider",
            Self::Continue => "Continue",
            Self::Zed => "Zed",
            Self::Cline => "Cline",
            Self::RooCode => "Roo Code",
        }
    }
}

/// How a secret got into a tool's files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum How {
    Typed,
    AgentRead,
    CommandOutput,
    ToolResult,
    AgentWrote,
    AgentRan,
    Attached,
    Summary,
    FileCopy,
    Config,
    Approval,
    History,
    /// Logs and app data, which are not part of a chat.
    Local,
}

impl How {
    /// `the agent read .env`.
    pub fn phrase(self, file: Option<&str>) -> String {
        match self {
            Self::Typed => "you typed or pasted it".to_owned(),
            Self::AgentRead => format!("the agent read {}", file.unwrap_or("a file")),
            Self::CommandOutput => "in the output of a command".to_owned(),
            Self::ToolResult => "in a tool result".to_owned(),
            Self::AgentWrote => "the agent wrote it".to_owned(),
            Self::AgentRan => "the agent put it in a command".to_owned(),
            Self::Attached => match file {
                Some(file) => format!("attached from {file}"),
                None => "attached to the chat".to_owned(),
            },
            Self::Summary => "in a chat summary".to_owned(),
            Self::FileCopy => "in its copy of a file".to_owned(),
            Self::Config => "saved in its config".to_owned(),
            Self::Approval => "saved in a command you approved".to_owned(),
            Self::History => "in its history".to_owned(),
            Self::Local => "in its logs or app data".to_owned(),
        }
    }
}

/// Where an AI tool holds a secret, and how it got there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Seen {
    pub tool: Tool,
    /// Project folder of the chat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// `2026-11-03`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    pub how: How,
    /// The file the agent read or that was attached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

/// A secret found in a tool's file or in a clipboard history.
#[derive(Debug, Clone)]
pub struct AiHit {
    pub found: Found,
    pub path: PathBuf,
    /// Line in text files.
    pub line: Option<usize>,
    /// `None` for a clipboard history.
    pub seen: Option<Seen>,
}

/// One file to read.
#[derive(Debug, Clone)]
pub struct AiFile {
    /// `None` for a clipboard history.
    pub tool: Option<Tool>,
    pub path: PathBuf,
    /// How its content got there, when the content does not say it.
    pub how: How,
    /// Project folder, when the path says it.
    pub project: Option<PathBuf>,
    pub bytes: u64,
}

impl AiFile {
    /// Why no secret is taken out of it in place, `None` for chats and copies in plain text.
    pub fn kept_reason(&self) -> Option<&'static str> {
        if matches!(self.how, How::Config | How::Approval) {
            Some("a config or approval that the tool uses: edit it yourself")
        } else if format_of(&self.path, self.tool, self.how) == Format::Binary {
            // A database checks its own pages.
            Some("a database: delete the chat in the tool")
        } else {
            None
        }
    }
}

/// Tool folders moved with environment variables.
#[derive(Debug, Clone, Default)]
pub struct Overrides {
    /// `CLAUDE_CONFIG_DIR`.
    pub claude: Option<PathBuf>,
    /// `CODEX_HOME`.
    pub codex: Option<PathBuf>,
    /// `COPILOT_HOME`.
    pub copilot: Option<PathBuf>,
}

/// Files, folders and what they mostly hold, relative to the home folder.
const HOME_PLACES: &[(Tool, &str, How)] = &[
    (Tool::ClaudeCode, ".claude/history.jsonl", How::Typed),
    (Tool::ClaudeCode, ".claude/paste-cache", How::Typed),
    (Tool::ClaudeCode, ".claude/projects", How::History),
    (Tool::ClaudeCode, ".claude/file-history", How::FileCopy),
    (Tool::ClaudeCode, ".claude/shell-snapshots", How::Local),
    (Tool::ClaudeCode, ".claude/session-env", How::Local),
    (Tool::ClaudeCode, ".claude/debug", How::Local),
    (Tool::ClaudeCode, ".claude/plans", How::AgentWrote),
    (Tool::ClaudeCode, ".claude/todos", How::AgentWrote),
    (Tool::ClaudeCode, ".claude/uploads", How::Attached),
    (Tool::ClaudeCode, ".claude/backups", How::Config),
    (Tool::ClaudeCode, ".claude/settings.json", How::Config),
    (Tool::ClaudeCode, ".claude/settings.local.json", How::Config),
    (Tool::ClaudeCode, ".claude.json", How::Config),
    (Tool::Codex, ".codex/history.jsonl", How::Typed),
    (Tool::Codex, ".codex/sessions", How::History),
    (Tool::Codex, ".codex/archived_sessions", How::History),
    (Tool::Codex, ".codex/shell_snapshots", How::Local),
    (Tool::Codex, ".codex/log", How::Local),
    (Tool::Codex, ".codex/config.toml", How::Config),
    (Tool::Codex, ".codex/.env", How::Config),
    (Tool::Codex, ".codex/rules", How::Approval),
    (Tool::Cursor, ".cursor/mcp.json", How::Config),
    (Tool::Cursor, ".cursor/cli-config.json", How::Approval),
    (Tool::Cursor, ".cursor/chats", How::History),
    (Tool::Cursor, ".cursor/acp-sessions", How::History),
    (Tool::Cursor, ".cursor/projects", How::History),
    (Tool::Cursor, ".config/cursor/chats", How::History),
    (Tool::GeminiCli, ".gemini/settings.json", How::Config),
    (Tool::GeminiCli, ".gemini/.env", How::Config),
    (Tool::GeminiCli, ".gemini/policies", How::Approval),
    (Tool::GeminiCli, ".gemini/tmp", How::History),
    (Tool::OpenCode, ".local/state/opencode", How::Typed),
    (Tool::OpenCode, ".local/share/opencode", How::History),
    (Tool::OpenCode, ".config/opencode", How::Config),
    (Tool::Copilot, ".copilot/mcp-config.json", How::Config),
    (Tool::Copilot, ".copilot/providers.json", How::Config),
    (
        Tool::Copilot,
        ".copilot/permissions-config.json",
        How::Approval,
    ),
    (Tool::Copilot, ".copilot/command-history-state", How::Typed),
    (Tool::Copilot, ".copilot/session-state", How::History),
    (Tool::Copilot, ".copilot/session-store.db", How::History),
    (Tool::Copilot, ".copilot/logs", How::Local),
    (
        Tool::Windsurf,
        ".codeium/windsurf/mcp_config.json",
        How::Config,
    ),
    (
        Tool::Windsurf,
        ".codeium/windsurf/memories",
        How::AgentWrote,
    ),
    (Tool::Windsurf, ".codeium/windsurf/cascade", How::History),
    (Tool::Windsurf, ".windsurf/transcripts", How::History),
    (Tool::Windsurf, ".config/devin", How::Config),
    (Tool::Aider, ".aider.conf.yml", How::Config),
    (Tool::Aider, ".aider/oauth-keys.env", How::Config),
    (Tool::Continue, ".continue/config.yaml", How::Config),
    (Tool::Continue, ".continue/config.json", How::Config),
    (Tool::Continue, ".continue/config.ts", How::Config),
    (Tool::Continue, ".continue/.env", How::Config),
    (Tool::Continue, ".continue/mcpServers", How::Config),
    (Tool::Continue, ".continuerc.json", How::Config),
    (Tool::Continue, ".continue/sessions", How::History),
    (Tool::Continue, ".continue/dev_data", How::Local),
    (Tool::Continue, ".continue/logs", How::Local),
    (Tool::Zed, ".config/zed/settings.json", How::Config),
    (Tool::Zed, "AppData/Roaming/Zed/settings.json", How::Config),
    (Tool::Zed, ".local/share/zed/threads", How::History),
    (Tool::Zed, ".local/share/zed/db", How::History),
    (Tool::Zed, ".local/share/zed/logs", How::Local),
    (
        Tool::Zed,
        "Library/Application Support/Zed/threads",
        How::History,
    ),
    (
        Tool::Zed,
        "Library/Application Support/Zed/db",
        How::History,
    ),
    (Tool::Zed, "Library/Logs/Zed", How::Local),
    (Tool::Zed, "AppData/Local/Zed/threads", How::History),
    (
        Tool::ClaudeDesktop,
        ".config/Claude/claude_desktop_config.json",
        How::Config,
    ),
    (
        Tool::ClaudeDesktop,
        "Library/Application Support/Claude/claude_desktop_config.json",
        How::Config,
    ),
    (
        Tool::ClaudeDesktop,
        "AppData/Roaming/Claude/claude_desktop_config.json",
        How::Config,
    ),
    (Tool::ClaudeDesktop, ".config/Claude/logs", How::Local),
    (Tool::ClaudeDesktop, "Library/Logs/Claude", How::Local),
    (
        Tool::ClaudeDesktop,
        "AppData/Roaming/Claude/logs",
        How::Local,
    ),
    (
        Tool::ClaudeDesktop,
        ".config/Claude/local-agent-mode-sessions",
        How::History,
    ),
    (
        Tool::ClaudeDesktop,
        "Library/Application Support/Claude/local-agent-mode-sessions",
        How::History,
    ),
    (
        Tool::ClaudeDesktop,
        "AppData/Roaming/Claude/local-agent-mode-sessions",
        How::History,
    ),
    (
        Tool::ClaudeDesktop,
        "AppData/Local/Claude-3p/local-agent-mode-sessions",
        How::History,
    ),
    (
        Tool::ClaudeDesktop,
        ".config/Claude-3p/local-agent-mode-sessions",
        How::History,
    ),
    (
        Tool::ClaudeDesktop,
        "Library/Application Support/Claude-3p/local-agent-mode-sessions",
        How::History,
    ),
    (Tool::Cline, ".cline/data/secrets.json", How::Config),
    (Tool::Cline, ".cline/data", How::History),
];

/// The same, relative to a project folder.
const PROJECT_PLACES: &[(Tool, &str, How)] = &[
    (Tool::ClaudeCode, ".mcp.json", How::Config),
    (Tool::ClaudeCode, ".claude/settings.json", How::Config),
    (Tool::ClaudeCode, ".claude/settings.local.json", How::Config),
    (Tool::Codex, ".codex/config.toml", How::Config),
    (Tool::Cursor, ".cursor/mcp.json", How::Config),
    (Tool::Cursor, ".cursor/cli.json", How::Approval),
    (Tool::Copilot, ".vscode/mcp.json", How::Config),
    (Tool::Copilot, ".vscode/settings.json", How::Config),
    (Tool::Copilot, ".github/mcp.json", How::Config),
    (
        Tool::Copilot,
        ".github/copilot/settings.local.json",
        How::Config,
    ),
    (Tool::GeminiCli, ".gemini/settings.json", How::Config),
    (Tool::GeminiCli, ".gemini/.env", How::Config),
    (Tool::OpenCode, "opencode.json", How::Config),
    (Tool::OpenCode, "opencode.jsonc", How::Config),
    (Tool::Windsurf, ".devin/mcp_config.json", How::Config),
    (Tool::Windsurf, ".devin/mcp_config.local.json", How::Config),
    (Tool::Continue, ".continue/.env", How::Config),
    (Tool::Continue, ".continue/mcpServers", How::Config),
    (Tool::Zed, ".zed/settings.json", How::Config),
    (Tool::RooCode, ".roo/mcp.json", How::Config),
    (Tool::Aider, ".aider.conf.yml", How::Config),
    (Tool::Aider, ".aider.input.history", How::Typed),
    (Tool::Aider, ".aider.chat.history.md", How::History),
    (Tool::Aider, ".aider.llm.history", How::History),
];

/// Editors built on VS Code, by the name of their data folder.
const EDITORS: &[(&str, Tool)] = &[
    ("Code", Tool::Copilot),
    ("Code - Insiders", Tool::Copilot),
    ("VSCodium", Tool::Copilot),
    ("Cursor", Tool::Cursor),
    ("Windsurf", Tool::Windsurf),
];

const EDITOR_BASES: &[&str] = &[".config", "Library/Application Support", "AppData/Roaming"];

/// Inside one folder of `User/workspaceStorage`.
const WORKSPACE_PLACES: &[(&str, How)] = &[
    ("chatSessions", How::History),
    ("chatEditingSessions", How::FileCopy),
    ("GitHub.copilot-chat", How::History),
    ("state.vscdb", How::History),
    ("state.vscdb-wal", How::History),
];

/// Inside an editor's `User` folder. `None` means the editor's own AI.
const EDITOR_PLACES: &[(Option<Tool>, &str, How)] = &[
    (None, "globalStorage/state.vscdb", How::History),
    (None, "globalStorage/state.vscdb-wal", How::History),
    (None, "globalStorage/emptyWindowChatSessions", How::History),
    (None, "globalStorage/transferredChatSessions", How::History),
    (None, "globalStorage/github.copilot-chat", How::History),
    (
        Some(Tool::Cline),
        "globalStorage/saoudrizwan.claude-dev",
        How::History,
    ),
    (
        Some(Tool::RooCode),
        "globalStorage/rooveterinaryinc.roo-cline",
        How::History,
    ),
    (Some(Tool::VsCode), "History", How::FileCopy),
    (None, "mcp.json", How::Config),
    (None, "settings.json", How::Config),
    (None, "profiles", How::Config),
];

/// Clipboard managers that keep their history as readable bytes.
const CLIPBOARDS: &[&str] = &[
    ".cache/cliphist/db",
    ".local/share/gpaste/history.xml",
    ".local/share/gpaste/history.db",
    ".local/share/copyq/copyq",
    ".config/copyq/copyq",
    ".local/share/klipper/history3.sqlite",
    ".local/share/klipper/history3.sqlite-wal",
    "Library/Containers/org.p0deje.Maccy/Data/Library/Application Support/Maccy/Storage.sqlite",
    "Library/Containers/org.p0deje.Maccy/Data/Library/Application Support/Maccy/Storage.sqlite-wal",
];

const SKIPPED_FOLDERS: &[&str] = &[".git", "checkpoints", "node_modules", "snapshot"];

/// The tools' own logins: they need them, and they were never part of a chat.
const OWN_LOGINS: &[&str] = &[
    ".credentials.json",
    "auth.json",
    "gemini-credentials.json",
    "mcp-auth.json",
    "mcp-oauth-tokens.json",
    "oauth_creds.json",
];

pub(super) const MEDIA: &[&str] = &[
    "bin", "br", "dll", "exe", "gif", "gz", "ico", "jpeg", "jpg", "lock", "mp4", "node", "pb",
    "pdf", "png", "so", "ttf", "wasm", "webp", "woff", "woff2", "zip",
];

/// The files to read, and stores that cannot be read.
#[derive(Debug, Default)]
pub struct Discovery {
    pub files: Vec<AiFile>,
    /// Compressed or encoded stores, which may hold secrets too.
    pub unreadable: Vec<PathBuf>,
    /// Files and folders that were not listed.
    pub left_out: LeftOut,
    listed: HashSet<PathBuf>,
}

impl Discovery {
    fn add(&mut self, tool: Option<Tool>, path: &Path, how: How, project: Option<&Path>) {
        let metadata = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) => {
                self.left_out.failed(path, &error);
                return;
            }
        };
        if metadata.is_dir() {
            self.walk(tool, path, how, project, 0);
        } else if metadata.is_file() {
            self.push(tool, path.to_path_buf(), &metadata, how, project);
        }
    }

    fn walk(
        &mut self,
        tool: Option<Tool>,
        folder: &Path,
        how: How,
        project: Option<&Path>,
        depth: usize,
    ) {
        let entries = match fs::read_dir(folder) {
            Ok(entries) => entries,
            Err(error) => {
                self.left_out.failed(folder, &error);
                return;
            }
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let skipped = SKIPPED_FOLDERS.contains(&name.as_str());
                if !skipped && depth < MAX_DEPTH {
                    self.walk(tool, &path, how, project, depth + 1);
                }
            } else if let Ok(metadata) = fs::metadata(&path) {
                if metadata.is_file() {
                    self.push(tool, path, &metadata, how, project);
                }
            }
        }
    }

    fn push(
        &mut self,
        tool: Option<Tool>,
        path: PathBuf,
        metadata: &Metadata,
        how: How,
        project: Option<&Path>,
    ) {
        let name = file_name(&path);
        let extension = extension(&name);
        // Windsurf keeps its chats as protobuf that envsift cannot read.
        let mut parts = path.components();
        let cascade = extension == "pb" && parts.any(|part| part.as_os_str() == "cascade");
        if OWN_LOGINS.contains(&name.as_str()) || (MEDIA.contains(&extension) && !cascade) {
            return;
        }
        let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !self.listed.insert(key) {
            return;
        }
        if self.files.len() >= MAX_FILES {
            self.left_out.cut_short();
            return;
        }
        if cascade || extension == "zst" || name == "threads.db" {
            self.unreadable.push(path);
            return;
        }
        // Opened now, so that a file this user may not read is counted, not passed over.
        if let Err(error) = File::open(&path) {
            self.left_out.failed(&path, &error);
            return;
        }
        self.files.push(AiFile {
            tool,
            path,
            how,
            project: project.map(Path::to_path_buf),
            bytes: metadata.len(),
        });
    }
}

fn file_name(path: &Path) -> String {
    let name = path.file_name().map(|name| name.to_string_lossy());
    name.map(|name| name.to_ascii_lowercase())
        .unwrap_or_default()
}

fn extension(name: &str) -> &str {
    name.rsplit_once('.').map_or("", |(_, extension)| extension)
}

/// The path of a home-relative place, moved when the tool's folder was moved.
fn place(home: &Path, relative: &str, overrides: &Overrides) -> PathBuf {
    if let Some(folder) = &overrides.claude {
        if let Some(rest) = relative.strip_prefix(".claude/") {
            return folder.join(rest);
        }
        if relative == ".claude.json" {
            return folder.join(relative);
        }
    }
    if let Some(folder) = &overrides.codex {
        if let Some(rest) = relative.strip_prefix(".codex/") {
            return folder.join(rest);
        }
    }
    if let Some(folder) = &overrides.copilot {
        if let Some(rest) = relative.strip_prefix(".copilot/") {
            return folder.join(rest);
        }
    }
    home.join(relative)
}

fn subfolders(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut folders: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    folders.sort();
    folders
}

fn read_text(path: &Path, limit: u64) -> Option<String> {
    let small = fs::metadata(path).is_ok_and(|metadata| metadata.len() <= limit);
    let bytes = small.then(|| fs::read(path).ok()).flatten()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&read_text(path, MAX_JSON)?).ok()
}

/// The folder an editor's workspace storage belongs to.
fn workspace_folder(storage: &Path) -> Option<PathBuf> {
    let workspace = read_json(&storage.join("workspace.json"))?;
    file_uri(workspace.get("folder")?.as_str()?)
}

/// The path of a `file://` URI.
fn file_uri(uri: &str) -> Option<PathBuf> {
    let mut rest = uri.strip_prefix("file://")?.as_bytes();
    let mut bytes = Vec::with_capacity(rest.len());
    while let Some((&first, tail)) = rest.split_first() {
        let hex = tail
            .get(..2)
            .filter(|_| first == b'%')
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = hex {
            bytes.push(byte);
            rest = &tail[2..];
        } else {
            bytes.push(first);
            rest = tail;
        }
    }
    let text = String::from_utf8(bytes).ok()?;
    // Windows: `/c:/Users/me` is `c:/Users/me`.
    let windows = text.as_bytes().get(2) == Some(&b':');
    let path = if windows {
        text.trim_start_matches('/')
    } else {
        text.as_str()
    };
    Some(PathBuf::from(path))
}

/// Project folders the tools remember: their configs live there, and their env files say which
/// secrets are still in use.
pub fn referenced_projects(
    home: &Path,
    overrides: &Overrides,
    left_out: &mut LeftOut,
) -> Vec<PathBuf> {
    let mut projects = Vec::new();
    for relative in [".claude.json", ".gemini/projects.json"] {
        let json = read_json(&place(home, relative, overrides));
        let listed = json.as_ref().and_then(|json| json.get("projects"));
        let listed = listed.and_then(Value::as_object);
        projects.extend(listed.into_iter().flat_map(Map::keys).map(PathBuf::from));
    }
    for (editor, _) in EDITORS {
        for base in EDITOR_BASES {
            let storage = home.join(base).join(editor).join("User/workspaceStorage");
            let folders = subfolders(&storage);
            projects.extend(folders.iter().filter_map(|folder| workspace_folder(folder)));
        }
    }
    projects.retain(|project| project.is_absolute() && project.is_dir());
    projects.sort();
    projects.dedup();
    if projects.len() > MAX_PROJECTS {
        left_out.cut_short();
        projects.truncate(MAX_PROJECTS);
    }
    projects
}

/// Every file the tools keep in the home folder and in `projects`. With `local_copies`, also
/// the copies that are no AI tool's: clipboard histories and VS Code's local history.
pub fn discover(
    home: &Path,
    projects: &[PathBuf],
    overrides: &Overrides,
    local_copies: bool,
) -> Discovery {
    let mut discovery = Discovery::default();
    for (tool, relative, how) in HOME_PLACES {
        let path = place(home, relative, overrides);
        discovery.add(Some(*tool), &path, *how, None);
    }
    // Codex keeps its databases next to its other files.
    let codex = place(home, ".codex/", overrides);
    for entry in fs::read_dir(codex).into_iter().flatten().flatten() {
        let path = entry.path();
        if format_of(&path, Some(Tool::Codex), How::History) == Format::Binary {
            discovery.add(Some(Tool::Codex), &path, How::History, None);
        }
    }
    add_editors(&mut discovery, home, local_copies);
    for project in projects {
        for (tool, relative, how) in PROJECT_PLACES {
            let path = project.join(relative);
            discovery.add(Some(*tool), &path, *how, Some(project));
        }
    }
    if local_copies {
        for relative in CLIPBOARDS {
            discovery.add(None, &home.join(relative), How::History, None);
        }
    }
    discovery
}

fn add_editors(discovery: &mut Discovery, home: &Path, local_copies: bool) {
    for (editor, tool) in EDITORS {
        for base in EDITOR_BASES {
            let user = home.join(base).join(editor).join("User");
            for storage in subfolders(&user.join("workspaceStorage")) {
                let project = workspace_folder(&storage);
                for (relative, how) in WORKSPACE_PLACES {
                    let path = storage.join(relative);
                    discovery.add(Some(*tool), &path, *how, project.as_deref());
                }
            }
            for (other, relative, how) in EDITOR_PLACES {
                if !local_copies && *other == Some(Tool::VsCode) {
                    continue;
                }
                let tool = other.unwrap_or(*tool);
                // VS Code's state database holds far more than chats.
                let app_data = tool == Tool::Copilot && relative.contains("state.vscdb");
                let how = if app_data { How::Local } else { *how };
                discovery.add(Some(tool), &user.join(relative), how, None);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    /// One JSON value per line.
    Lines,
    /// One JSON value.
    Json,
    Text,
    /// A database or another binary file.
    Binary,
}

fn format_of(path: &Path, tool: Option<Tool>, how: How) -> Format {
    let name = file_name(path);
    let extension = extension(&name);
    let database = matches!(extension, "dat" | "db" | "sqlite" | "sqlite3" | "vscdb")
        || name.ends_with("-wal")
        || (tool.is_none() && extension != "xml");
    if database {
        Format::Binary
    } else if name.contains(".jsonl") {
        Format::Lines
    } else if extension == "json" && !matches!(how, How::Config | How::Approval) {
        Format::Json
    } else {
        Format::Text
    }
}

/// Reads the files, several at a time, and returns the secrets and the number of fake keys.
/// `progress` gets the bytes read so far and in total.
pub fn scan(
    files: &[AiFile],
    searcher: &Searcher,
    progress: &mut dyn FnMut(u64, u64),
) -> (Vec<AiHit>, usize) {
    let total: u64 = files.iter().map(|file| file.bytes).sum();
    let mut order: Vec<&AiFile> = files.iter().collect();
    // Large files first, so that the last thread does not start the largest one.
    order.sort_by_key(|file| std::cmp::Reverse(file.bytes));
    let next = AtomicUsize::new(0);
    let done = AtomicU64::new(0);
    let workers = thread::available_parallelism().map_or(4, NonZeroUsize::get);
    let mut hits = Vec::new();
    let mut fakes = HashSet::new();
    thread::scope(|scope| {
        let handles: Vec<_> = (0..workers.min(8))
            .map(|_| {
                scope.spawn(|| {
                    let mut reader = Reader::new(searcher, &done);
                    while let Some(file) = order.get(next.fetch_add(1, Ordering::Relaxed)) {
                        reader.file(file);
                    }
                    (reader.hits, reader.fakes)
                })
            })
            .collect();
        while !handles.iter().all(thread::ScopedJoinHandle::is_finished) {
            progress(done.load(Ordering::Relaxed), total);
            thread::sleep(Duration::from_millis(50));
        }
        for handle in handles {
            match handle.join() {
                Ok((found, made_up)) => {
                    hits.extend(found);
                    fakes.extend(made_up);
                }
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
    });
    hits.sort_by(|a: &AiHit, b: &AiHit| a.path.cmp(&b.path).then(a.line.cmp(&b.line)));
    (hits, fakes.len())
}

/// The file being read and what its lines said so far.
struct Chat<'f> {
    file: &'f AiFile,
    project: Option<String>,
    date: Option<String>,
    /// How the result of each tool call got its content, by call id.
    calls: HashMap<String, (How, Option<String>)>,
}

/// Where in a file a string is.
#[derive(Debug, Clone)]
struct Spot {
    how: How,
    file: Option<String>,
    line: Option<usize>,
}

/// Reads files one after the other on one thread.
struct Reader<'a> {
    searcher: &'a Searcher,
    done: &'a AtomicU64,
    hits: Vec<AiHit>,
    fakes: HashSet<String>,
    /// Values reported for the current file, with how they got there.
    reported: HashSet<(String, How)>,
}

impl<'a> Reader<'a> {
    fn new(searcher: &'a Searcher, done: &'a AtomicU64) -> Self {
        Self {
            searcher,
            done,
            hits: Vec::new(),
            fakes: HashSet::new(),
            reported: HashSet::new(),
        }
    }

    fn file(&mut self, file: &AiFile) {
        self.reported.clear();
        let modified = fs::metadata(&file.path).and_then(|metadata| metadata.modified());
        let modified = modified
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok());
        let seconds = modified.and_then(|time| i64::try_from(time.as_secs()).ok());
        let mut chat = Chat {
            file,
            project: None,
            date: seconds.map(|seconds| iso_from_unix(seconds)[..10].to_owned()),
            calls: HashMap::new(),
        };
        match format_of(&file.path, file.tool, file.how) {
            Format::Lines => self.lines(&mut chat),
            Format::Json => self.json(&mut chat),
            Format::Text => self.plain(&mut chat),
            Format::Binary => self.binary(&mut chat),
        }
    }

    fn count(&self, bytes: usize) {
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        self.done.fetch_add(bytes, Ordering::Relaxed);
    }

    fn lines(&mut self, chat: &mut Chat<'_>) {
        let Ok(handle) = File::open(&chat.file.path) else {
            return;
        };
        let mut reader = BufReader::new(handle);
        let mut line = Vec::new();
        let mut number = 0;
        loop {
            line.clear();
            let read = (&mut reader).take(MAX_LINE).read_until(b'\n', &mut line);
            let Ok(length @ 1..) = read else {
                return;
            };
            number += 1;
            self.count(length);
            let calls = CALLS.as_ref().is_some_and(|marks| marks.is_match(&line));
            let folder = chat.project.is_none() && line.windows(5).any(|part| part == b"\"cwd\"");
            if !calls && !folder && !self.searcher.might_hold(&line) {
                continue;
            }
            let spot = Spot {
                how: chat.file.how,
                file: None,
                line: Some(number),
            };
            match serde_json::from_slice::<Value>(&line) {
                Ok(value) => self.value(chat, &value, &spot),
                Err(_) => self.text(chat, &String::from_utf8_lossy(&line), &spot),
            }
        }
    }

    fn json(&mut self, chat: &mut Chat<'_>) {
        let Some(text) = read_text(&chat.file.path, MAX_JSON) else {
            self.binary(chat);
            return;
        };
        self.count(text.len());
        if !self.searcher.might_hold(text.as_bytes()) {
            return;
        }
        let spot = Spot {
            how: chat.file.how,
            file: None,
            line: None,
        };
        match serde_json::from_str::<Value>(&text) {
            Ok(value) => self.value(chat, &value, &spot),
            Err(_) => self.text(chat, &text, &spot),
        }
    }

    fn plain(&mut self, chat: &mut Chat<'_>) {
        let Some(text) = read_text(&chat.file.path, MAX_WHOLE) else {
            self.binary(chat);
            return;
        };
        self.count(text.len());
        if !self.searcher.might_hold(text.as_bytes()) {
            return;
        }
        let lines: Vec<&str> = text.lines().collect();
        for found in self.searcher.find(&text, Names::Settings) {
            let number = found.line;
            let (how, date) = line_origin(chat.file, &lines, number);
            if date.is_some() {
                chat.date = date;
            }
            let spot = Spot {
                how,
                file: None,
                line: Some(number),
            };
            self.add(chat, found, &spot, &text);
        }
    }

    fn binary(&mut self, chat: &mut Chat<'_>) {
        let Ok(mut file) = File::open(&chat.file.path) else {
            return;
        };
        let mut chunk = vec![0; CHUNK];
        let mut run = Vec::new();
        while let Ok(length @ 1..) = file.read(&mut chunk) {
            self.count(length);
            for &byte in &chunk[..length] {
                if byte == b'\t' || (byte >= 0x20 && byte != 0x7f) {
                    run.push(byte);
                    if run.len() >= MAX_RUN {
                        self.printable(chat, &run);
                        run.drain(..MAX_RUN - OVERLAP);
                    }
                } else if !run.is_empty() {
                    self.printable(chat, &run);
                    run.clear();
                }
            }
        }
        self.printable(chat, &run);
    }

    /// A run of text inside a database. It often holds JSON, so its escapes are undone.
    fn printable(&mut self, chat: &mut Chat<'_>, run: &[u8]) {
        if run.len() < MIN_TEXT || !self.searcher.might_hold(run) {
            return;
        }
        let text = String::from_utf8_lossy(run);
        let text = text.replace("\\n", "\n").replace("\\\"", "\"");
        let spot = Spot {
            how: chat.file.how,
            file: None,
            line: None,
        };
        self.text(chat, &text, &spot);
    }

    fn value(&mut self, chat: &mut Chat<'_>, value: &Value, spot: &Spot) {
        match value {
            Value::String(text) => self.text(chat, text, spot),
            Value::Array(items) => {
                for item in items {
                    self.value(chat, item, spot);
                }
            }
            Value::Object(map) => self.object(chat, map, spot),
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    fn object(&mut self, chat: &mut Chat<'_>, map: &Map<String, Value>, spot: &Spot) {
        chat.note(map);
        let call = call_of(map);
        if let Some(call) = &call {
            if let Some(id) = &call.id {
                chat.calls.insert(id.clone(), (call.how, call.file.clone()));
            }
        }
        let own = chat.origin(map, spot);
        for (key, child) in map {
            if is_opaque(key, map) {
                continue;
            }
            let origin = match (key.as_str(), &call) {
                ("toolUseResult", _) => Some(chat.result_of(map)),
                ("stdout" | "stderr" | "terminalCommandOutput", _) => {
                    Some((How::CommandOutput, None))
                }
                ("args" | "arguments" | "input" | "params" | "rawArgs", Some(call)) => {
                    let wrote = call.how == How::AgentWrote;
                    let how = if wrote {
                        How::AgentWrote
                    } else {
                        How::AgentRan
                    };
                    Some((how, None))
                }
                ("output" | "result" | "results", Some(call)) => {
                    Some((call.how, call.file.clone()))
                }
                ("completion" | "planner_response" | "response", _) => {
                    Some((How::AgentWrote, None))
                }
                ("display" | "lastPrompt" | "pastedContents" | "user_input", _) => {
                    Some((How::Typed, None))
                }
                _ => None,
            };
            let next_spot = match origin {
                Some((how, file)) => Spot {
                    how,
                    file,
                    line: spot.line,
                },
                None => own.clone(),
            };
            self.value(chat, child, &next_spot);
        }
    }

    fn text(&mut self, chat: &mut Chat<'_>, text: &str, spot: &Spot) {
        if text.len() < MIN_TEXT || !self.searcher.might_hold(text.as_bytes()) {
            return;
        }
        let shell = ["<bash-stderr>", "<bash-stdout>", "<local-command-stdout>"];
        let mut spot = spot.clone();
        if shell.iter().any(|tag| text.starts_with(tag)) {
            spot.how = How::CommandOutput;
        }
        for found in self.searcher.find(text, Names::Settings) {
            self.add(chat, found, &spot, text);
        }
    }

    fn add(&mut self, chat: &Chat<'_>, found: Found, spot: &Spot, context: &str) {
        if detect::is_harmless(&found.value) {
            self.fakes.insert(found.value);
            return;
        }
        if !worth_reporting(&found, context)
            || !self.reported.insert((found.value.clone(), spot.how))
        {
            return;
        }
        let seen = chat.file.tool.map(|tool| {
            let folder = chat.file.project.as_ref();
            let folder = folder.map(|folder| folder.display().to_string());
            Seen {
                tool,
                project: chat.project.clone().or(folder),
                date: chat.date.clone(),
                how: spot.how,
                file: spot.file.clone(),
            }
        });
        self.hits.push(AiHit {
            found,
            path: chat.file.path.clone(),
            line: spot.line,
            seen,
        });
    }
}

/// How the secret on a line got there, for text files that say it, and the date.
fn line_origin(file: &AiFile, lines: &[&str], number: usize) -> (How, Option<String>) {
    let line = lines.get(number - 1).copied().unwrap_or_default();
    if file_name(&file.path) == ".aider.chat.history.md" {
        let how = if line.starts_with("#### ") {
            How::Typed
        } else if line.starts_with("> ") {
            How::ToolResult
        } else {
            How::AgentWrote
        };
        let before = &lines[..number.min(lines.len())];
        let mut started = before.iter().rev();
        let started = started.find_map(|line| line.strip_prefix("# aider chat started at "));
        let date = started.and_then(|rest| rest.get(..10)).map(str::to_owned);
        return (how, date);
    }
    let approved = file.how == How::Config && line.contains("Bash(");
    let how = if approved { How::Approval } else { file.how };
    (how, None)
}

/// Chats are full of code and documentation, so only what is very likely a real secret counts.
/// Copies of secrets from env files always do.
fn worth_reporting(found: &Found, context: &str) -> bool {
    match &found.env {
        Some(env) if env.secret => return true,
        // A generated looking value of another variable says nothing by itself.
        Some(_) if found.detection.rule_id.is_none() && found.variable.is_none() => return false,
        _ => {}
    }
    let value = found.value.as_str();
    match found.detection.rule_id.as_deref() {
        None => detect::looks_random(value),
        Some(detect::JWT_RULE) => detect::jwt_state(value) == Jwt::Usable,
        Some(detect::DATABASE_RULE) => detect::url_login(value).is_some_and(|login| {
            !detect::is_weak_password(login.user, login.password)
                && !detect::is_local_host(login.host)
        }),
        Some(detect::GOOGLE_KEY_RULE) => !detect::mentions_public_google_key(context),
        // A private key without a body is already dropped by the scanner.
        Some(_) => true,
    }
}

fn is_opaque(key: &str, map: &Map<String, Value>) -> bool {
    matches!(key, "encrypted_content" | "signature")
        || (key == "data" && (map.contains_key("media_type") || map.contains_key("mimeType")))
}

fn string<'a>(map: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| map.get(*key).and_then(Value::as_str))
}

/// A tool call of the model.
struct Call {
    id: Option<String>,
    how: How,
    file: Option<String>,
}

fn call_of(map: &Map<String, Value>) -> Option<Call> {
    let kind = string(map, &["type"]).unwrap_or_default();
    let function = map
        .get("toolCall")
        .and_then(|call| call.get("function"))
        .or_else(|| map.get("function"));
    let name =
        string(map, &["name", "toolName", "tool"]).or_else(|| function?.get("name")?.as_str())?;
    let input = ["args", "arguments", "input", "params", "rawArgs"]
        .iter()
        .find_map(|key| map.get(*key))
        .or_else(|| function?.get("arguments"))
        .or_else(|| map.get("state")?.get("input"));
    let is_call = matches!(
        kind,
        "custom_tool_call"
            | "function_call"
            | "local_shell_call"
            | "tool"
            | "toolCall"
            | "tool_call"
            | "tool_use"
    ) || function.is_some()
        || input.is_some();
    if !is_call {
        return None;
    }
    let ids = ["call_id", "toolCallId", "callID", "tool_call_id", "id"];
    let id = string(map, &ids).map(str::to_owned);
    let (how, file) = call_origin(name, input);
    Some(Call { id, how, file })
}

/// What the result of a tool call holds, judged by the tool and its input.
fn call_origin(name: &str, input: Option<&Value>) -> (How, Option<String>) {
    let parsed = input
        .and_then(Value::as_str)
        .and_then(|text| serde_json::from_str::<Value>(text).ok());
    let input = parsed.as_ref().or(input);
    let field = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| input.and_then(|input| input.get(*name)))
    };
    let tool = name.to_ascii_lowercase();
    if tool.contains("read") || tool.contains("view") {
        let keys = [
            "absolute_path",
            "file_path",
            "filePath",
            "path",
            "target_file",
        ];
        let path = field(&keys).and_then(Value::as_str);
        return (How::AgentRead, path.map(str::to_owned));
    }
    if let Some(command) = field(&["cmd", "command"]) {
        return if command.to_string().contains(".env") {
            (How::AgentRead, Some(".env".to_owned()))
        } else {
            (How::CommandOutput, None)
        };
    }
    let writes = ["create", "edit", "patch", "write"];
    if writes.iter().any(|word| tool.contains(word)) {
        return (How::AgentWrote, None);
    }
    (How::ToolResult, None)
}

impl Chat<'_> {
    /// Remembers the date and project folder an entry gives.
    fn note(&mut self, map: &Map<String, Value>) {
        let dates = [
            "created",
            "createdAt",
            "created_at",
            "creationDate",
            "dateCreated",
            "startTime",
            "time",
            "timestamp",
            "ts",
        ];
        let date = dates.iter().find_map(|key| map.get(*key).and_then(date_of));
        if date.is_some() {
            self.date = date;
        }
        let folders = [
            "cwd",
            "directory",
            "project",
            "projectPath",
            "workspaceDirectory",
        ];
        let folder = folders.iter().find_map(|key| {
            let path = map.get(*key).and_then(Value::as_str);
            path.filter(|path| is_absolute(path))
        });
        if let Some(folder) = folder {
            self.project = Some(folder.to_owned());
        }
    }

    /// How the strings of an entry got there.
    fn origin(&self, map: &Map<String, Value>, spot: &Spot) -> Spot {
        let at = |how: How, file: Option<String>| Spot {
            how,
            file,
            line: spot.line,
        };
        let kind = string(map, &["type"]).unwrap_or_default();
        let role = string(map, &["role"]).unwrap_or_default();
        let flag = |key: &str| map.get(key) == Some(&Value::Bool(true));
        let result = matches!(
            kind,
            "custom_tool_call_output"
                | "function_call_output"
                | "tool.execution_complete"
                | "toolResponse"
                | "tool_result"
        );
        if result || role == "tool" || map.contains_key("toolUseResult") {
            let (how, file) = self.result_of(map);
            return at(how, file);
        }
        if kind == "summary" || flag("isCompactSummary") {
            return at(How::Summary, None);
        }
        if kind == "attachment" {
            let attachment = map.get("attachment");
            let name = attachment.and_then(|attachment| attachment.get("filename"));
            let name = name.and_then(Value::as_str).map(str::to_owned);
            return at(How::Attached, name);
        }
        if flag("isMeta") {
            return at(How::History, None);
        }
        let typed = matches!(
            kind,
            "UserMessage" | "user" | "user.message" | "user_input" | "user_message"
        );
        let answered = matches!(
            kind,
            "agent_message" | "assistant" | "assistant.message" | "gemini"
        );
        // Cursor marks your message bubbles with 1 and the model's with 2.
        let bubble = map.get("bubbleId").and_then(|_| map.get("type")?.as_u64());
        let said = string(map, &["say"]);
        let yours = role == "user" || bubble == Some(1);
        if yours || typed || matches!(said, Some("task" | "user_feedback")) {
            at(How::Typed, None)
        } else if matches!(role, "assistant" | "model") || answered || bubble == Some(2) {
            at(How::AgentWrote, None)
        } else {
            spot.clone()
        }
    }

    /// How the content of a tool result got there, from the call it answers.
    fn result_of(&self, map: &Map<String, Value>) -> (How, Option<String>) {
        let ids = ["call_id", "toolCallId", "tool_call_id", "tool_use_id"];
        let nested = || map.get("data")?.get("toolCallId")?.as_str();
        let in_message = || {
            let blocks = map.get("message")?.get("content")?.as_array()?;
            blocks
                .iter()
                .find_map(|block| block.get("tool_use_id")?.as_str())
        };
        let id = string(map, &ids).or_else(nested).or_else(in_message);
        let call = id.and_then(|id| self.calls.get(id).cloned());
        call.unwrap_or((How::ToolResult, None))
    }
}

/// `2026-11-03` from an ISO date or from seconds or milliseconds since 1970.
fn date_of(value: &Value) -> Option<String> {
    let number: i64 = match value {
        Value::String(text) if text.as_bytes().get(4) == Some(&b'-') => {
            return text.get(..10).map(str::to_owned);
        }
        Value::String(text) => text.parse().ok()?,
        Value::Number(number) => number.as_i64()?,
        _ => return None,
    };
    let seconds = if number > 100_000_000_000 {
        number / 1000
    } else {
        number
    };
    (seconds > 1_000_000_000).then(|| iso_from_unix(seconds)[..10].to_owned())
}

fn is_absolute(path: &str) -> bool {
    path.starts_with('/') || matches!(path.get(1..3), Some(":\\" | ":/"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::ops::known::KnownValues;

    fn key() -> String {
        format!("sk_{}_{}", "live", "4eC39HqLyjWDarjtT1zdp7dc")
    }

    fn hows(home: &Path) -> Vec<(Tool, How, Option<String>, Option<String>)> {
        let discovery = discover(home, &[], &Overrides::default(), false);
        let searcher = Searcher::new(KnownValues::default());
        let (hits, _) = scan(&discovery.files, &searcher, &mut |_, _| {});
        hits.into_iter()
            .filter_map(|hit| hit.seen)
            .map(|seen| (seen.tool, seen.how, seen.project, seen.date))
            .collect()
    }

    fn write(path: &Path, lines: &[Value]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: Vec<String> = lines.iter().map(Value::to_string).collect();
        fs::write(path, text.join("\n")).unwrap();
    }

    #[test]
    fn says_how_a_claude_transcript_got_a_secret() {
        let home = tempfile::tempdir().unwrap();
        let session = home.path().join(".claude/projects/-w-shop/a.jsonl");
        let time = "2026-11-03T10:00:00.000Z";
        let read = json!({"type": "assistant", "timestamp": time, "cwd": "/w/shop",
            "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "t1", "name": "Read",
                 "input": {"file_path": "/w/shop/.env"}}]}});
        let result = json!({"type": "user", "timestamp": time, "cwd": "/w/shop",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t1",
                 "content": format!("     1\tSTRIPE_SECRET_KEY={}", key())}]},
            "toolUseResult": {"type": "text", "file": {"content": key()}}});
        let typed = json!({"type": "user", "timestamp": time, "cwd": "/w/shop",
            "message": {"role": "user", "content": format!("use {} please", key())}});
        write(&session, &[read, result, typed]);

        let day = Some("2026-11-03".to_owned());
        let shop = Some("/w/shop".to_owned());
        let expected = [
            (Tool::ClaudeCode, How::AgentRead, shop.clone(), day.clone()),
            (Tool::ClaudeCode, How::Typed, shop, day),
        ];
        assert_eq!(hows(home.path()), expected);
    }

    #[test]
    fn reads_codex_calls_and_databases() {
        let home = tempfile::tempdir().unwrap();
        let rollout = home
            .path()
            .join(".codex/sessions/2026/11/03/rollout-a.jsonl");
        let meta = json!({"type": "session_meta", "payload": {"cwd": "/w/api"}});
        let call = json!({"timestamp": "2026-11-03T10:00:00Z", "type": "response_item",
            "payload": {"type": "function_call", "name": "exec_command", "call_id": "c1",
                        "arguments": "{\"cmd\":\"printenv\"}"}});
        let output = json!({"timestamp": "2026-11-03T10:00:01Z", "type": "response_item",
            "payload": {"type": "function_call_output", "call_id": "c1", "output": key()}});
        write(&rollout, &[meta, call, output]);
        let database = home.path().join(".codex/state_5.sqlite");
        let mut bytes = vec![0, 1, 2, 0];
        bytes.extend(format!("{{\"text\":\"KEY={}\\nnext\"}}", key()).into_bytes());
        bytes.extend([0, 0]);
        fs::write(database, bytes).unwrap();

        let found = hows(home.path());
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found.iter().any(|hit| hit.1 == How::CommandOutput));
        assert!(found.iter().any(|hit| hit.1 == How::History));
    }

    #[test]
    fn lists_stores_it_cannot_read_and_leaves_local_history_to_the_full_scan() {
        let home = tempfile::tempdir().unwrap();
        let cascade = home.path().join(".codeium/windsurf/cascade");
        fs::create_dir_all(&cascade).unwrap();
        fs::write(cascade.join("a1.pb"), [8, 1, 18]).unwrap();
        let history = home.path().join(".config/Code/User/History/a");
        fs::create_dir_all(&history).unwrap();
        fs::write(history.join("b.env"), format!("KEY={}", key())).unwrap();
        let session = home
            .path()
            .join(".config/Claude/local-agent-mode-sessions/s.jsonl");
        write(&session, &[json!({"type": "user", "message": key()})]);

        let ai = discover(home.path(), &[], &Overrides::default(), false);
        assert_eq!(ai.unreadable.len(), 1);
        let tools: Vec<_> = ai.files.iter().filter_map(|file| file.tool).collect();
        assert_eq!(tools, [Tool::ClaudeDesktop]);
        let all = discover(home.path(), &[], &Overrides::default(), true);
        assert!(all.files.iter().any(|file| file.tool == Some(Tool::VsCode)));
    }

    #[test]
    fn reads_file_uris_and_dates() {
        let path = file_uri("file:///home/me/my%20app").unwrap();
        assert_eq!(path, Path::new("/home/me/my app"));
        let windows = file_uri("file:///c%3A/Users/me").unwrap();
        assert_eq!(windows, Path::new("c:/Users/me"));
        let day = Some("2026-01-02".to_owned());
        assert_eq!(date_of(&json!("2026-01-02T03:04:05Z")), day);
        assert_eq!(date_of(&json!(1_767_323_045)), day);
        assert_eq!(date_of(&json!(1_767_323_045_678_u64)), day);
        assert_eq!(date_of(&json!("1767323045678")), day);
        assert_eq!(date_of(&json!(3)), None);
    }

    #[test]
    fn picks_the_format_by_name() {
        let format = |name: &str, how| format_of(Path::new(name), Some(Tool::Codex), how);
        assert_eq!(format("a.jsonl", How::History), Format::Lines);
        assert_eq!(format("a.jsonl.superseded-1", How::History), Format::Lines);
        assert_eq!(format("a.json", How::History), Format::Json);
        assert_eq!(format("mcp.json", How::Config), Format::Text);
        assert_eq!(format("state.vscdb", How::History), Format::Binary);
        assert_eq!(format("x.sqlite-wal", How::History), Format::Binary);
        assert_eq!(
            format_of(Path::new("db"), None, How::History),
            Format::Binary
        );
    }
}
