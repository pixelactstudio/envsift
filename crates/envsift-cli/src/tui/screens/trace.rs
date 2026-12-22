//! Trace: runs a command and shows, while it runs, which env files it loads, who reads which
//! variable, and which packages can see secrets.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use envsift_core::trace::{Access, CallerKind, ReadSummary, Runtime};
use ratatui_core::layout::Rect;
use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent};

use super::{search_line, split, step_for};
use crate::commands::trace::{DEFAULT_ALLOW_FILE, TraceData, deeds, why_unseen};
use crate::error::CliError;
use crate::tui::app::{Action, Effect};
use crate::tui::fuzzy;
use crate::tui::input::Input;
use crate::tui::look::{Canvas, List, ListId, Rows, Step, behind, cells, ends, focus};
use crate::ui::{Block, Pairs, Text, accent, bad, dim, good, marked, plural, strong, warn};

/// Lines of the box below the list, with the border.
const DETAILS: u16 = 8;

/// Lines of the command's output that are kept.
const LINES: usize = 500;

/// Something new about the traced command.
pub enum News {
    /// Lines of its output, without secrets and escape codes.
    Output(Vec<String>),
    /// What it did so far.
    Data(Box<TraceData>),
    Ended(Result<Box<TraceData>, CliError>),
    /// What packages did is in the allow file now.
    Allowed,
}

#[derive(Debug, Clone, Copy, Default)]
enum Phase {
    /// Nothing ran yet.
    #[default]
    Idle,
    Running {
        since: Instant,
    },
    Ended {
        took: Duration,
    },
}

/// One row of the list.
#[derive(Debug, Clone)]
enum Row {
    /// What a package did that nobody allowed yet.
    Package(Vec<Access>),
    /// A variable, once for each caller that read it.
    Variable(Vec<ReadSummary>),
}

impl Row {
    fn name(&self) -> &str {
        match self {
            Self::Package(accesses) => accesses.first().map_or("", |it| &it.package),
            Self::Variable(reads) => reads.first().map_or("", |it| &it.variable),
        }
    }

    /// Who read the variable, or what the package did.
    fn about(&self) -> String {
        match self {
            Self::Package(accesses) => deeds(accesses),
            Self::Variable(reads) => {
                let readers = reads.iter().map(|read| reader(&read.by));
                readers.collect::<Vec<_>>().join(", ")
            }
        }
    }

    /// The code that did it first.
    fn place(&self) -> Option<(&str, u32)> {
        match self {
            Self::Package(did) => did.iter().find_map(|it| place(it.file.as_ref(), it.line)),
            Self::Variable(reads) => reads.iter().find_map(|it| place(it.file.as_ref(), it.line)),
        }
    }
}

fn place(file: Option<&String>, line: Option<u32>) -> Option<(&str, u32)> {
    file.map(String::as_str).zip(line)
}

/// `app` in the trace is the project itself.
fn reader(by: &str) -> &str {
    if by == "app" { "your code" } else { by }
}

/// What needs a look, then the variables that code of the project or a package read. What
/// runtimes and package managers read for themselves is left out.
fn rows(data: &TraceData) -> Vec<Row> {
    let is_same = |a: &Access, b: &Access| a.runtime == b.runtime && a.package == b.package;
    let packages = data.needs_review.chunk_by(is_same);
    let packages = packages.map(|group| Row::Package(group.to_vec()));
    let reads = data.summary.reads.iter();
    let reads = reads.filter(|it| matches!(it.caller, CallerKind::App | CallerKind::Package));
    let reads: Vec<ReadSummary> = reads.cloned().collect();
    let variables = reads.chunk_by(|a, b| a.variable == b.variable);
    let variables = variables.map(|group| Row::Variable(group.to_vec()));
    packages.chain(variables).collect()
}

/// The state of the screen.
#[derive(Default)]
pub struct Trace {
    phase: Phase,
    /// The command as it was typed.
    command: String,
    /// Where it runs, relative to the repository.
    folder: String,
    was_stopped: bool,
    data: Option<Box<TraceData>>,
    output: VecDeque<String>,
    query: Input,
    is_typing: bool,
    rows: Vec<Row>,
    list: List,
    /// Whether the second box has the details of the selected row instead of the output.
    has_details: bool,
    /// Seconds since the start as they were drawn last.
    seconds: u64,
}

impl Trace {
    pub fn is_typing(&self) -> bool {
        self.is_typing
    }

    pub fn is_running(&self) -> bool {
        matches!(self.phase, Phase::Running { .. })
    }

    /// The last command, to start the next one from.
    pub fn command(&self) -> &str {
        &self.command
    }

    /// Notes that a command starts now.
    pub fn start(&mut self, command: String, folder: String, now: Instant) {
        *self = Self {
            phase: Phase::Running { since: now },
            command,
            folder,
            ..Self::default()
        };
    }

    /// Takes in news. Returns an error to show.
    pub fn receive(&mut self, news: News, now: Instant) -> Option<CliError> {
        match news {
            News::Output(lines) => {
                self.output.extend(lines);
                let old = self.output.len().saturating_sub(LINES);
                self.output.drain(..old);
            }
            News::Data(data) => self.data = Some(data),
            News::Allowed => {
                if let Some(data) = &mut self.data {
                    data.needs_review.clear();
                    data.allow_file = Some(DEFAULT_ALLOW_FILE.to_owned());
                }
            }
            News::Ended(result) => {
                if let Phase::Running { since } = self.phase {
                    let took = now.saturating_duration_since(since);
                    self.phase = Phase::Ended { took };
                }
                match result {
                    Ok(data) => self.data = Some(data),
                    Err(error) => {
                        if self.data.is_none() {
                            self.phase = Phase::Idle;
                        }
                        return Some(error);
                    }
                }
            }
        }
        self.refresh();
        None
    }

    /// Lets time pass. Returns whether something on the screen changed.
    pub fn tick(&mut self, now: Instant) -> bool {
        let Phase::Running { since } = self.phase else {
            return false;
        };
        let seconds = now.saturating_duration_since(since).as_secs();
        std::mem::replace(&mut self.seconds, seconds) != seconds
    }

    /// Finds the rows again after the data or the search changed. The selection stays on what it
    /// was on, unless it was the first row.
    fn refresh(&mut self) {
        let selected = self.rows.get(self.list.at).filter(|_| self.list.at > 0);
        let selected = selected.map(|row| row.name().to_owned());
        let all = self.data.as_deref().map(rows).unwrap_or_default();
        let all = all.into_iter();
        let all = all.map(|row| (format!("{} {}", row.name(), row.about()), row));
        let found = fuzzy::rank(self.query.text().trim(), all);
        self.rows = found.into_iter().map(|(_, row)| row).collect();
        let mut rows = self.rows.iter();
        let at = rows.position(|row| Some(row.name()) == selected.as_deref());
        self.list.at = at.unwrap_or(0);
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Action> {
        if self.is_typing {
            self.type_key(key);
            return None;
        }
        if let Some(step) = step_for(key) {
            self.step(step);
            return None;
        }
        let is_running = self.is_running();
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => self.has_details = !self.has_details,
            KeyCode::Char('/') if self.data.is_some() => self.is_typing = true,
            KeyCode::Esc => {
                self.query.clear();
                self.refresh();
            }
            KeyCode::Char('s') if is_running => {
                self.was_stopped = true;
                return Some(Action::Effect(Effect::StopTrace));
            }
            KeyCode::Char('n') => return Some(Action::AskCommand),
            KeyCode::Enter if matches!(self.phase, Phase::Idle) => {
                return Some(Action::AskCommand);
            }
            KeyCode::Char('r') if matches!(self.phase, Phase::Ended { .. }) => {
                return Some(Action::Trace {
                    command: self.command.clone(),
                    folder: self.folder.clone(),
                });
            }
            KeyCode::Char('w') if self.can_allow() => return self.allow(),
            KeyCode::Char('w') if !is_running && self.is_partly_unseen() => {
                let text = "Part of the run could not be seen, so it cannot be saved as allowed.";
                return Some(Action::Notice(text));
            }
            KeyCode::Enter | KeyCode::Char('o') => return self.open(),
            _ => {}
        }
        None
    }

    fn type_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => self.is_typing = false,
            KeyCode::Esc => {
                self.is_typing = false;
                self.query.clear();
                self.refresh();
            }
            KeyCode::Up => self.step(Step::Up),
            KeyCode::Down => self.step(Step::Down),
            _ => {
                if self.query.key(key) {
                    self.list = List::default();
                    self.refresh();
                }
            }
        }
    }

    /// Who moves in the list wants to know more about a row.
    fn step(&mut self, step: Step) {
        self.list.step(step, self.rows.len());
        self.has_details = true;
    }

    /// Whether the run is over and packages did something that nobody allowed. A run with a part
    /// that was not seen is not saved.
    fn can_allow(&self) -> bool {
        let data = self.data.as_ref();
        let has_news = data.is_some_and(|data| !data.needs_review.is_empty());
        has_news && !self.is_running() && !self.is_partly_unseen()
    }

    fn is_partly_unseen(&self) -> bool {
        let data = self.data.as_ref();
        data.is_some_and(|data| !data.summary.unseen.is_empty())
    }

    fn allow(&self) -> Option<Action> {
        Some(Action::Effect(Effect::Allow {
            accesses: self.data.as_ref()?.summary.accesses.clone(),
            folder: self.folder.clone(),
        }))
    }

    /// Opens the code of the selected row in the editor.
    fn open(&self) -> Option<Action> {
        let Some((file, line)) = self.rows.get(self.list.at)?.place() else {
            return Some(Action::Notice("The trace does not say where."));
        };
        // Paths outside of the folder are absolute.
        let is_absolute = file.starts_with('/') || file.as_bytes().get(1) == Some(&b':');
        let file = if self.folder.is_empty() || is_absolute {
            file.to_owned()
        } else {
            format!("{}/{file}", self.folder)
        };
        let line = usize::try_from(line).unwrap_or(1);
        Some(Action::Effect(Effect::Edit { file, line }))
    }

    /// Selects what was clicked. A second click opens it.
    pub fn click(&mut self, row: usize) -> Option<Action> {
        self.is_typing = false;
        let was_selected = self.has_details && self.list.at == row;
        self.list.at = row;
        self.has_details = true;
        if was_selected { self.open() } else { None }
    }

    /// The keys for the bottom line.
    pub fn keys(&self) -> Vec<(&'static str, &'static str)> {
        if self.is_typing {
            return vec![("↵", "keep"), ("esc", "clear"), ("↑↓", "move")];
        }
        let mut keys = match self.phase {
            Phase::Idle => return vec![("↵", "choose a command")],
            Phase::Running { .. } => vec![("s", "stop")],
            Phase::Ended { .. } => vec![("r", "run again"), ("n", "new command")],
        };
        if self.can_allow() {
            keys.insert(0, ("w", "save as allowed"));
        }
        let other = if self.has_details {
            "output"
        } else {
            "details"
        };
        keys.extend([("tab", other), ("/", "search"), ("↵", "open")]);
        keys
    }

    pub fn draw(&mut self, canvas: &mut Canvas<'_, '_>, area: Rect) {
        if matches!(self.phase, Phase::Idle) {
            let title = Text::from("Trace");
            let inner = canvas.panel(area, &title, &Text::new(), focus(true));
            canvas.lines(inner, &introduction(usize::from(inner.width)));
            return;
        }
        let (above, below) = split(area, DETAILS);
        let title = Text::from("Trace ") + strong(&self.command);
        let note = dim(&self.folder);
        let inner = canvas.panel(above, &title, &note, focus(true));
        let mut head = self.status(usize::from(inner.width));
        head.push(Text::new());
        canvas.lines(inner, &head);
        let mut list = below_lines(inner, head.len());
        if self.is_typing || !self.query.is_empty() {
            search_line(canvas, list, &self.query, self.is_typing);
            list = below_lines(list, 1);
        }
        if self.rows.is_empty() && !self.query.is_empty() {
            canvas.text(list, 0, &dim("  Nothing matches."));
        }
        let rows = &self.rows;
        let rows = Rows {
            count: rows.len(),
            height: 1,
            draw: &|row, width| vec![row_line(&rows[row], width)],
        };
        canvas.list(list, &mut self.list, ListId::Reads, true, &rows);
        if let Some(below) = below {
            self.draw_second(canvas, below);
        }
    }

    /// The box with the details of the selected row, or with the output of the command.
    fn draw_second(&self, canvas: &mut Canvas<'_, '_>, area: Rect) {
        let row = self.rows.get(self.list.at).filter(|_| self.has_details);
        let Some(row) = row else {
            let note = if self.is_running() {
                dim("it cannot read your keyboard")
            } else {
                Text::new()
            };
            let inner = canvas.panel(area, &Text::from("Output"), &note, focus(false));
            if self.output.is_empty() {
                let text = if self.is_running() {
                    "Nothing printed yet."
                } else {
                    "It printed nothing."
                };
                canvas.text(inner, 0, &dim(text));
            }
            let hidden = self.output.len().saturating_sub(usize::from(inner.height));
            let lines = self.output.iter().skip(hidden).map(Text::from);
            canvas.lines(inner, &lines.collect::<Vec<_>>());
            return;
        };
        let inner = canvas.panel(area, &strong(row.name()), &Text::new(), focus(false));
        canvas.lines(inner, &details(row, usize::from(inner.width)));
    }

    /// How the command is doing and what it did so far.
    fn status(&self, width: usize) -> Vec<Text> {
        let seconds = match self.phase {
            Phase::Ended { took } => took.as_secs(),
            Phase::Idle | Phase::Running { .. } => self.seconds,
        };
        let data = self.data.as_deref();
        let code = data.map_or(0, |data| data.exit_code);
        let state = if self.is_running() {
            let word = if self.was_stopped {
                "stopping"
            } else {
                "running"
            };
            accent("● ") + word + dim(format!("  {seconds} s"))
        } else if self.was_stopped {
            Text::from("■ stopped") + dim(format!("  after {seconds} s"))
        } else if code == 0 {
            good("✓ ") + "ended" + dim(format!("  after {seconds} s"))
        } else {
            bad(format!("✗ exit code {code}")) + dim(format!("  after {seconds} s"))
        };
        let Some(data) = data else {
            return vec![state];
        };
        let is_variable = |row: &&Row| matches!(row, Row::Variable(_));
        let count = if self.query.is_empty() {
            let variables = self.rows.iter().filter(is_variable).count();
            let verb = if self.is_partly_unseen() {
                "seen"
            } else {
                "read"
            };
            dim(format!("{} {verb}", plural(variables, "variable")))
        } else {
            accent(self.rows.len().to_string()) + dim(" found")
        };
        let mut lines = vec![ends(&state, count, width)];
        let loads = data.summary.loads.iter();
        let files = loads.map(|it| {
            let by = format!(" by {}", reader(&it.loader));
            Text::from(&it.file) + dim(by)
        });
        let files = Text::join(files, ", ");
        if !files.is_empty() {
            lines.push((dim("Loaded ") + files).shorten(width));
        }
        for (mark, text) in self.verdict(data) {
            lines.extend(behind(&mark, &text, width));
        }
        lines
    }

    /// What the run says about packages, and which code was not seen. Each with its mark.
    fn verdict(&self, data: &TraceData) -> Vec<(Text, Text)> {
        let is_running = self.is_running();
        // Deno tells what it read a little later, so only the end shows that it did not.
        let unseen = data.summary.unseen.iter();
        let unseen = unseen.filter(|runtime| !is_running || **runtime == Runtime::Bun);
        let mut lines: Vec<(Text, Text)> = unseen
            .map(|runtime| {
                let (what, why) = why_unseen(*runtime);
                (warn("! "), strong(what) + ". " + marked(why))
            })
            .collect();
        // Nothing may look like a clean result next to it.
        if !lines.is_empty() && data.needs_review.is_empty() {
            return lines;
        }
        let packages = self.rows.iter();
        let packages = packages.filter(|row| matches!(row, Row::Package(_)));
        let is_filtered = !self.query.is_empty();
        lines.push(match (data.traced, is_running) {
            (false, true) => {
                let text = "Waiting for a Node.js, Python or Deno program to start.";
                (Text::new(), dim(text))
            }
            (false, false) => {
                let text = "Nothing was traced. It has to start a Node.js, Python or Deno program \
                            besides the package manager.";
                (warn("! "), Text::from(text))
            }
            (true, _) if !data.needs_review.is_empty() => {
                let count = if is_filtered {
                    "Some packages".to_owned()
                } else {
                    plural(packages.count(), "package")
                };
                let text = strong(count) + " can see secrets. Check that this is expected.";
                (warn("! "), text)
            }
            (true, true) => {
                let text = "No package did anything that needs a look so far.";
                (Text::new(), dim(text))
            }
            (true, false) if data.allow_file.is_some() => {
                let text = "Packages did only what you allowed.";
                (good("✓ "), Text::from(text))
            }
            (true, false) => {
                let text = "No package read a secret it should not need.";
                (good("✓ "), Text::from(text))
            }
        });
        lines
    }
}

/// The part of `area` below its first lines.
fn below_lines(area: Rect, lines: usize) -> Rect {
    let used = cells(lines).min(area.height);
    Rect {
        y: area.y + used,
        height: area.height - used,
        ..area
    }
}

fn introduction(width: usize) -> Vec<Text> {
    let mut lines = vec![
        Text::new(),
        strong("See who reads your env variables while a command runs"),
    ];
    let about = "Which env files it loads, which variables your code and each package read, and \
                 which packages can see your secrets. It works with Node.js, Python and Deno.";
    lines.extend(dim(about).wrap(width));
    lines.push(Text::new());
    lines.push(accent("↵") + " choose a command");
    lines
}

fn row_line(row: &Row, width: usize) -> Text {
    match row {
        Row::Package(accesses) => {
            let version = accesses.first().and_then(|it| it.version.as_deref());
            let version = version.map_or_else(String::new, |version| format!("@{version}"));
            let name = warn("! ") + strong(row.name()) + dim(version);
            (name + " " + row.about()).shorten(width)
        }
        Row::Variable(_) => {
            let readers = dim(row.about()).shorten(width / 2);
            ends(&(Text::from("  ") + row.name()), readers, width)
        }
    }
}

fn details(row: &Row, width: usize) -> Vec<Text> {
    let mut pairs = Pairs::new();
    match row {
        Row::Package(_) => {
            pairs.row("It", row.about());
            if let Some((file, line)) = row.place() {
                let place = Text::from(format!("{file}:{line}"));
                pairs.row("First at", place.shorten_path(width.saturating_sub(11)));
            }
            let advice = "`w` after the run saves what packages did as allowed. \
                          `envsift trace --check` then finds what is new.";
            pairs.row("Expected?", marked(advice));
        }
        Row::Variable(reads) => {
            let readers = reads
                .iter()
                .map(|read| Text::from(reader(&read.by)).width());
            let room = width.saturating_sub(readers.max().unwrap_or(0) + 2);
            for read in reads {
                let place = place(read.file.as_ref(), read.line);
                let place = place.map_or_else(String::new, |(file, line)| format!("{file}:{line}"));
                let times = dim(if read.count == 1 {
                    String::new()
                } else {
                    format!("  {} times", read.count)
                });
                let place = Text::from(place).shorten_path(room.saturating_sub(times.width()));
                pairs.row(reader(&read.by), place + times);
            }
        }
    }
    pairs.lines(width)
}
