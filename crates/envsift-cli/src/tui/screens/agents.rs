//! Agents: what AI agents run with the values of this machine, and the commands that wait for a
//! person.
//!
//! An answer counts like one in `envsift agent approve`: the app holds the proof that a person
//! started it in a terminal. On top of that an answer needs a question that was on the screen for
//! a moment, completely, in a terminal that has the keyboard. So a key that was meant for
//! something else is not an answer.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use envsift_core::time::now_unix;
use ratatui_core::layout::Rect;
use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent};

use super::step_for;
use crate::broker::approvals::{Decision, Event, Question, Request};
use crate::broker::audit::{Approval, Entry, Outcome};
use crate::broker::display::{ago, names};
use crate::broker::grants::{Grant, minutes_left};
use crate::broker::status::Status;
use crate::commands::agent;
use crate::ops::home_dir;
use crate::tui::app::{Action, Effect};
use crate::tui::look::{
    Canvas, List, ListId, Rows, Step, behind, cells, chunks, ends, fill, focus,
};
use crate::ui::{Block, Pairs, Text, Tone, accent, bad, dim, good, plural, strong, warn};

/// How long `t` allows, in minutes.
const MINUTES: u32 = 15;

/// How long a question has to be on the screen before a key answers it.
const READ_TIME: Duration = Duration::from_millis(800);

/// Most entries of the log that are kept.
pub const ENTRIES: usize = 500;

/// From this width on a question is next to the log instead of above it.
const WIDE: u16 = 110;

/// Lines below the log, with the border.
const DETAILS: u16 = 8;

/// Something new about agents.
pub enum News {
    /// The log when the app starts, oldest first.
    Log(Vec<Entry>),
    Event(Box<Event>),
    /// What agents may use without asking right now.
    Grants(Vec<Grant>),
    /// What keeps the agents of this project from its values, and what does not.
    Status(Box<Status>),
}

/// The state of the screen.
#[derive(Debug, Default)]
pub struct Agents {
    /// Newest first.
    entries: Vec<Entry>,
    /// Those of this project first, then the newest. The first one is on the screen.
    waiting: Vec<Request>,
    list: List,
    grants: Vec<Grant>,
    status: Option<Box<Status>>,
    /// Whether a small window shows the status instead of the log.
    has_status: bool,
    /// First visible line of the status.
    status_top: usize,
    /// Whether `p` was pressed once to let agents work again.
    wants_resume: bool,
    /// Since when the first question is on the screen.
    since: Option<Instant>,
    /// First visible line of the question.
    top: usize,
    /// Whether every line of the question was visible.
    is_read: bool,
    /// The repository on the screen. Questions and runs can be about others.
    root: PathBuf,
}

impl Agents {
    /// How many commands wait for an answer.
    pub fn waiting(&self) -> usize {
        self.waiting.len()
    }

    /// Who asks first.
    pub fn first_caller(&self) -> Option<&str> {
        Some(self.waiting.first()?.question.caller.as_str())
    }

    /// The question has to be read again: another screen or window was in front of it.
    pub fn look_again(&mut self) {
        self.since = None;
        self.is_read = false;
    }

    /// Says which repository is on the screen.
    pub fn look_at(&mut self, root: &Path) {
        if self.root != root {
            self.root = root.to_path_buf();
            self.sort();
        }
    }

    /// Sorts the questions. The one on the screen stays there: somebody may be about to answer it.
    fn sort(&mut self) {
        let shown = usize::from(self.since.is_some());
        if shown == 0 {
            self.next_question();
        }
        if let Some(others) = self.waiting.get_mut(shown..) {
            Request::sort(others, &self.root);
        }
    }

    fn next_question(&mut self) {
        self.since = None;
        self.top = 0;
        self.is_read = false;
    }

    pub fn receive(&mut self, news: News) {
        match news {
            News::Log(entries) => {
                // Events may have come in first.
                let older = entries.into_iter().rev();
                let older = older.filter(|entry| !self.entries.contains(entry));
                let older: Vec<Entry> = older.collect();
                self.entries.extend(older);
            }
            News::Event(event) => match *event {
                Event::Logged(entry) => {
                    self.entries.insert(0, entry);
                    if self.list.at > 0 {
                        // Stay on the same entry.
                        self.list.step(Step::Down, self.entries.len());
                    }
                }
                Event::Asked(request) => {
                    if !self.waiting.iter().any(|known| known.id == request.id) {
                        self.waiting.push(request);
                        self.sort();
                    }
                }
                Event::Closed(id) => self.remove(&id),
            },
            News::Grants(grants) => self.grants = grants,
            News::Status(status) => self.status = Some(status),
        }
        self.entries.truncate(ENTRIES);
    }

    fn remove(&mut self, id: &str) {
        let was_first = self.waiting.first().is_some_and(|first| first.id == id);
        self.waiting.retain(|request| request.id != id);
        if was_first {
            self.next_question();
        }
    }

    pub fn key(&mut self, key: KeyEvent, now: Instant, is_focused: bool) -> Option<Action> {
        let is_sure = std::mem::take(&mut self.wants_resume);
        if !self.waiting.is_empty() {
            let decision = match key.code {
                KeyCode::Char('y') => Some(Decision::Once),
                KeyCode::Char('t') if !self.is_about_hosts() => {
                    Some(Decision::For { minutes: MINUTES })
                }
                KeyCode::Char('n') => Some(Decision::Deny),
                _ => None,
            };
            if let Some(decision) = decision {
                return self.answer(decision, now, is_focused);
            }
            if let Some(step) = step_for(key) {
                self.top = step.scroll(self.top);
            }
        } else if let Some(step) = step_for(key) {
            if self.has_status {
                self.status_top = step.scroll(self.status_top);
            } else {
                self.list.step(step, self.entries.len());
            }
        }
        match key.code {
            KeyCode::Tab | KeyCode::BackTab if self.waiting.is_empty() => {
                self.has_status = !self.has_status;
                None
            }
            KeyCode::Char('p') if !self.is_paused() => Some(Action::Effect(Effect::Pause)),
            KeyCode::Char('p') if !is_focused => {
                Some(Action::Notice("Click into this window first."))
            }
            KeyCode::Char('p') if is_sure => Some(Action::Effect(Effect::Resume)),
            KeyCode::Char('p') => {
                self.wants_resume = true;
                Some(Action::Notice("Press p again to let agents work again."))
            }
            KeyCode::Char('x') if !self.has_allowed() => {
                Some(Action::Notice("Nothing is allowed right now."))
            }
            KeyCode::Char('x') => Some(Action::Effect(Effect::Revoke)),
            KeyCode::Char('i') => Some(Action::Run(&["agent", "init"])),
            _ => None,
        }
    }

    fn answer(&mut self, decision: Decision, now: Instant, is_focused: bool) -> Option<Action> {
        let request = self.waiting.first()?.clone();
        if !is_focused {
            // The key did not come from the keyboard.
            return Some(Action::Notice("Click into this window, then answer."));
        }
        let was_seen = |since: Instant| now.saturating_duration_since(since) >= READ_TIME;
        if !self.since.is_some_and(was_seen) {
            return None;
        }
        if !self.is_read && decision != Decision::Deny {
            return Some(Action::Notice("Press ↓ to see all of it first."));
        }
        self.remove(&request.id);
        // The answer is for this question, also when another one has its id by now.
        let request = Box::new(request);
        Some(Action::Effect(Effect::Answer { request, decision }))
    }

    /// Whether the first question is about where keys may go from now on.
    fn is_about_hosts(&self) -> bool {
        let first = self.waiting.first();
        first.is_some_and(|request| request.question.is_about_hosts())
    }

    /// Selects what was clicked.
    pub fn click(&mut self, row: usize) {
        self.list.at = row.min(self.entries.len().saturating_sub(1));
    }

    /// The keys for the bottom line.
    pub fn keys(&self) -> Vec<(&'static str, &'static str)> {
        let mut keys = Vec::new();
        if !self.waiting.is_empty() {
            if self.is_about_hosts() {
                keys.push(("y", "allow"));
            } else {
                keys.extend([("y", "allow once"), ("t", "allow 15 min")]);
            }
            keys.push(("n", "deny"));
        }
        if self.has_allowed() {
            keys.push(("x", "take back"));
        }
        if self.needs_setup() {
            keys.push(("i", "set up"));
        }
        if self.is_paused() {
            keys.push(("p", "let agents work"));
        } else {
            keys.push(("p", "pause agents"));
        }
        if self.waiting.is_empty() {
            keys.push(("tab", if self.has_status { "log" } else { "protection" }));
        }
        if self.has_status || !self.entries.is_empty() || !self.waiting.is_empty() {
            keys.push(("↑↓", "move"));
        }
        keys
    }

    /// Whether a person allowed something that they can take back.
    fn has_allowed(&self) -> bool {
        let status = self.status.as_ref();
        !self.grants.is_empty() || status.is_some_and(|status| !status.hosts.is_empty())
    }

    fn is_paused(&self) -> bool {
        let status = self.status.as_ref();
        status.is_some_and(|status| status.paused.is_some())
    }

    fn needs_setup(&self) -> bool {
        let mut gaps = self.status.iter().flat_map(|status| &status.gaps);
        gaps.any(|gap| gap.command == "envsift agent init")
    }

    /// One or two words for Home.
    pub fn summary(&self) -> Text {
        if !self.waiting.is_empty() {
            return warn(format!("{} waiting", self.waiting.len()));
        }
        if self.is_paused() {
            return warn("paused");
        }
        if self.needs_setup() {
            return dim("not set up");
        }
        let mut entries = self.entries.iter();
        match entries.find(|entry| Path::new(&entry.project).starts_with(&self.root)) {
            Some(entry) => dim(format!("ran {}", ago(&entry.time, now_unix()))),
            None => dim("nothing yet"),
        }
    }

    pub fn draw(
        &mut self,
        canvas: &mut Canvas<'_, '_>,
        area: Rect,
        now: Instant,
        is_focused: bool,
    ) {
        let left = Rect {
            width: area.width / 2,
            ..area
        };
        let right = Rect {
            x: area.x + left.width,
            width: area.width - left.width,
            ..area
        };
        let is_wide = area.width >= WIDE;
        if self.waiting.is_empty() {
            match (is_wide, self.has_status) {
                (true, _) => {
                    self.draw_log(canvas, left, true);
                    self.draw_status(canvas, right);
                }
                (false, true) => self.draw_status(canvas, area),
                (false, false) => self.draw_log(canvas, area, false),
            }
            return;
        }
        if self.since.is_none() {
            self.since = Some(now);
        }
        if is_wide {
            self.draw_log(canvas, left, false);
            self.draw_question(canvas, right, is_focused);
            return;
        }
        // The question gets what it needs; the log what is left, when that is enough.
        let inner = usize::from(area.width).saturating_sub(4);
        let needed = cells(self.question(inner).len() + 4);
        let height = if area.height >= needed + 6 {
            needed
        } else {
            area.height
        };
        let top = Rect { height, ..area };
        let below = Rect {
            y: area.y + height,
            height: area.height - height,
            ..area
        };
        self.draw_question(canvas, top, is_focused);
        if below.height > 0 {
            self.draw_log(canvas, below, false);
        }
    }

    /// The first question in words.
    fn question(&self, width: usize) -> Vec<Text> {
        let Some(request) = self.waiting.first() else {
            return Vec::new();
        };
        let question = &request.question;
        let who = strong(&question.caller);
        let who = if question.is_about_hosts() {
            who + " ran this with fake keys:"
        } else {
            who + " wants to run this with the " + strong(&question.env) + " values:"
        };
        let mut lines = who.wrap(width);
        lines.push(Text::new());
        let command = chunks(&question.command, width.saturating_sub(2));
        lines.extend(command.iter().map(|line| warn("┃ ") + strong(line)));
        lines.push(Text::new());
        let mut pairs = Pairs::new();
        let room = width.saturating_sub(13);
        if question.is_about_hosts() {
            for destination in &question.destinations {
                pairs.row("Wants to", warn(destination.text()));
            }
        } else {
            // Two lines, so that the question stays short enough to be read.
            pairs.row("Gets", gets(question, room * 2 - room / 4));
            if !question.fake.is_empty() {
                pairs.row("Fake keys", names(&question.fake));
            }
            if !question.real.is_empty() {
                pairs.row("Real", warn(names(&question.real)));
            }
            for destination in &question.destinations {
                pairs.row("From now on", warn(format!("may {}", destination.text())));
            }
        }
        if !question.live_keys.is_empty() {
            pairs.row("Live keys", bad(question.live_keys.join(", ")));
        }
        let others = question.grants.iter().filter(|env| **env != question.env);
        let others: Vec<&str> = others.map(String::as_str).collect();
        if !others.is_empty() {
            pairs.row("Linked to", warn(others.join(", ")));
        }
        pairs.row("In", self.folder(&question.folder).shorten_path(room));
        pairs.row("Asked", dim(ago(&request.asked_at, now_unix())));
        lines.extend(pairs.lines(width));
        lines
    }

    /// A folder as people know it: from the project on, or from their home folder.
    fn folder(&self, folder: &str) -> Text {
        let path = Path::new(folder);
        if let (Some(name), Ok(inside)) = (self.root.file_name(), path.strip_prefix(&self.root)) {
            let shown: PathBuf = [Path::new(name), inside].iter().collect();
            let shown = shown.display().to_string().replace('\\', "/");
            return Text::from(shown.trim_end_matches('/'));
        }
        let home = home_dir(None);
        let inside = home.and_then(|home| Some(path.strip_prefix(home).ok()?.to_path_buf()));
        warn("another project  ")
            + inside.map_or_else(|| folder.to_owned(), |it| format!("~/{}", it.display()))
    }

    fn draw_question(&mut self, canvas: &mut Canvas<'_, '_>, area: Rect, is_focused: bool) {
        let note = match self.waiting.len() {
            1 => Text::new(),
            count => dim(format!("1 of {count}")),
        };
        let inner = canvas.panel(area, &warn("Allow this?"), &note, Tone::Warn);
        let lines = self.question(usize::from(inner.width));
        // The keys follow the text, so that they are close to it in a high window.
        let room = inner.height.saturating_sub(2);
        let body = Rect {
            height: room.min(cells(lines.len())),
            ..inner
        };
        let shown = usize::from(body.height);
        self.top = self.top.min(lines.len().saturating_sub(shown));
        self.is_read |= self.top + shown >= lines.len();
        canvas.lines(body, &lines[self.top..]);
        canvas.scrollbar(body, self.top, shown, lines.len());
        let grants = self
            .waiting
            .first()
            .map(|it| it.question.grants.join(" and "));
        let hints = if !is_focused {
            dim("Click into this window to answer.")
        } else if self.is_read && self.is_about_hosts() {
            strong("y") + dim(" yes, from now on   ") + strong("n") + dim(" no")
        } else if self.is_read {
            let longer = format!(" all of {} for {MINUTES} min", grants.unwrap_or_default());
            strong("y") + dim(" once   ") + strong("n") + dim(" no   ") + strong("t") + dim(longer)
        } else {
            strong("↓") + dim(" see all of it   ") + strong("n") + dim(" no")
        };
        canvas.text(inner, body.height + 1, &hints);
    }

    /// `has_status` says whether the status is on the screen too.
    fn draw_log(&mut self, canvas: &mut Canvas<'_, '_>, area: Rect, has_status: bool) {
        let has_details = area.height >= DETAILS + 6 && !self.entries.is_empty();
        let height = if has_details { DETAILS } else { 0 };
        let top = Rect {
            height: area.height - height,
            ..area
        };
        let is_hot = self.waiting.is_empty() && !self.has_status;
        let note = dim(plural(self.entries.len(), "run"));
        let inner = canvas.panel(top, &Text::from("Activity"), &note, focus(is_hot));
        let status = self.remarks(usize::from(inner.width), has_status);
        canvas.lines(inner, &status);
        let used = cells(status.len());
        let list = Rect {
            y: inner.y + used,
            height: inner.height.saturating_sub(used),
            ..inner
        };
        if self.entries.is_empty() {
            canvas.lines(list, &no_runs(usize::from(list.width)));
            return;
        }
        let now = now_unix();
        let entries = &self.entries;
        let root = &self.root;
        let draw = |row: usize, width: usize| vec![log_line(&entries[row], root, now, width)];
        let rows = Rows {
            count: entries.len(),
            height: 1,
            draw: &draw,
        };
        canvas.list(list, &mut self.list, ListId::Activity, is_hot, &rows);
        if has_details {
            let below = Rect {
                y: top.bottom(),
                height,
                ..area
            };
            let entry = &self.entries[self.list.at];
            let time = dim(ago(&entry.time, now));
            let inner = canvas.panel(below, &strong(&entry.command), &time, focus(false));
            let folder = self.folder(&entry.project);
            canvas.lines(inner, &details(entry, folder, usize::from(inner.width)));
        }
    }

    /// What `envsift agent status` prints.
    fn draw_status(&mut self, canvas: &mut Canvas<'_, '_>, area: Rect) {
        let title = Text::from("Protection");
        let inner = canvas.panel(area, &title, &Text::new(), focus(self.has_status));
        let Some(status) = &self.status else {
            canvas.text(inner, 0, &dim("Looking at the project…"));
            return;
        };
        let lines = agent::status::page(status).lines(usize::from(inner.width));
        let shown = usize::from(inner.height);
        self.status_top = self.status_top.min(lines.len().saturating_sub(shown));
        canvas.lines(inner, &lines[self.status_top..]);
        canvas.scrollbar(inner, self.status_top, shown, lines.len());
    }

    /// What a person should know before the log, and a blank line.
    fn remarks(&self, width: usize, has_status: bool) -> Vec<Text> {
        let mut lines = Vec::new();
        let now = now_unix();
        if let Some(status) = &self.status {
            if let Some(since) = &status.paused {
                let about = format!("{}, they get no values", ago(since, now));
                lines.extend(remark("Agents are paused", &about, width));
            }
            // The keys above and the question itself say the rest.
            let known = ["envsift agent resume", "envsift agent approve"];
            let gaps = status.gaps.iter();
            let mut gaps = gaps.filter(|gap| !known.contains(&gap.command.as_str()));
            if let Some(gap) = gaps.next().filter(|_| !has_status) {
                let more = match gaps.count() {
                    0 => String::new(),
                    more => format!("  +{more} more"),
                };
                let mut what = gap.what.chars();
                let first = what.next().map(|first| first.to_ascii_uppercase());
                let what: String = first.into_iter().chain(what).collect();
                lines.extend(remark(&what, &format!("{}{more}", gap.command), width));
            }
        }
        for grant in &self.grants {
            let minutes = minutes_left(&grant.expires_at, now);
            if minutes > 0 {
                let line = accent("● ") + "Agents may use " + strong(&grant.env);
                lines.push(line + dim(format!("  {minutes} min left, x takes it back")));
            }
        }
        if !lines.is_empty() {
            lines.push(Text::new());
        }
        lines
    }
}

/// Something to know with what it is about, below it when there is no room next to it.
fn remark(title: &str, about: &str, width: usize) -> Vec<Text> {
    let (title, about) = (Text::from(title), dim(about));
    if title.width() + about.width() + 4 <= width {
        return vec![warn("! ") + title + "  " + about];
    }
    let mut lines = behind(&warn("! "), &title, width);
    lines.extend(behind(&Text::from("  "), &about, width));
    lines
}

/// How many variables a command gets, and their names as far as they fit into `width` columns.
/// Live, fake and real keys have rows of their own.
fn gets(question: &Question, width: usize) -> Text {
    let mut text = Text::from(plural(question.variables, "variable"));
    let names = question.names.iter();
    let own_rows = [&question.live_keys, &question.fake, &question.real];
    let mut names = names.filter(|name| !own_rows.iter().any(|row| row.contains(name)));
    let mut separator = "  ";
    while let Some(name) = names.next() {
        let next = dim(format!("{separator}{name}"));
        // Room for the number of the ones that are left out.
        if text.width() + next.width() + 10 > width {
            return text + dim(format!(" +{} more", names.count() + 1));
        }
        text += next;
        separator = " ";
    }
    text
}

fn no_runs(width: usize) -> Vec<Text> {
    let about = "Commands that agents run with `envsift exec` show up here, live.";
    let mut lines = vec![Text::new(), strong("No agent ran anything yet")];
    lines.extend(dim(about).wrap(width));
    lines
}

/// One run: when, what came of it, the command, how many secrets were hidden, and the project
/// when it is another one than `root`.
fn log_line(entry: &Entry, root: &Path, now: i64, width: usize) -> Text {
    let result = match (entry.outcome, entry.exit_code) {
        (Outcome::Ran, Some(0)) => good("ran"),
        (Outcome::Ran, Some(code)) => warn(format!("exit {code}")),
        (Outcome::Ran, None) => dim("started"),
        (Outcome::Denied, _) => bad("denied"),
        (Outcome::NotGranted, _) => bad("refused"),
    };
    let time = fill(&dim(ago(&entry.time, now)), 12);
    let line = time + fill(&result, 9) + command(entry);
    let mut notes = Vec::new();
    if entry.hidden > 0 {
        notes.push(dim(format!("{} hidden", entry.hidden)));
    }
    let project = Path::new(&entry.project);
    if let Some(name) = project.file_name().filter(|_| !project.starts_with(root)) {
        notes.push(dim(name.to_string_lossy()));
    }
    ends(&line, Text::join(notes, "  "), width)
}

fn command(entry: &Entry) -> &str {
    if entry.command_line.is_empty() {
        &entry.command
    } else {
        &entry.command_line
    }
}

fn details(entry: &Entry, folder: Text, width: usize) -> Vec<Text> {
    let mut pairs = Pairs::new();
    pairs.row("Command", command(entry));
    let who = entry.caller.as_deref().unwrap_or("unknown");
    let why = match entry.approval {
        Some(Approval::Policy) => "the policy allows it",
        Some(Approval::Grant) => "you allowed it for some minutes",
        Some(Approval::Person) => "you allowed it once",
        Some(Approval::PersonForMinutes) => "you allowed it and more, for some minutes",
        Some(Approval::Client) => "allowed in the agent's own window",
        Some(Approval::Unattended) => "a machine without a person",
        None => "",
    };
    let place = if entry.locked { "  in the lock" } else { "" };
    pairs.row(
        "By",
        Text::from(who) + good(place) + dim(format!("  {why}")),
    );
    if entry.outcome == Outcome::Ran {
        let count = plural(entry.variables.len(), "variable");
        pairs.row(
            "Gave",
            strong(&entry.env) + dim(format!("  {count}: {}", entry.variables.join(" "))),
        );
        if !entry.fake.is_empty() {
            pairs.row("Fake keys", names(&entry.fake));
        }
    } else {
        pairs.row("Wanted", strong(&entry.env));
    }
    let uses = entry.uses.iter().map(|used| {
        let keys = names(&used.keys);
        let host = &used.host;
        match used.action.as_str() {
            "swapped" => Text::from(format!("{keys} went to {host}")),
            "hidden" => Text::from(format!("{host} sent {keys} back, hidden")),
            "kept-fake" => warn(format!("{host} got a fake {keys}")),
            _ => warn(format!("{host} was refused")),
        }
    });
    let uses = Text::join(uses, ", ");
    if !uses.is_empty() {
        pairs.row("Requests", uses);
    }
    pairs.row("In", folder);
    pairs.lines(width)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Theme;

    #[test]
    fn a_refused_command_got_nothing() {
        let mut entry = Entry::new("exec", Path::new("/"), "production", "npm", "npm test");
        entry.variables = vec!["API_KEY".to_owned()];
        entry.fake = entry.variables.clone();
        let mut shown = |outcome, approval| {
            entry.outcome = outcome;
            entry.approval = approval;
            let lines = details(&entry, Text::from("/"), 80);
            let lines = lines.iter().map(|line| Theme::plain().paint(line));
            lines.collect::<Vec<_>>().join("\n")
        };
        let ran = shown(Outcome::Ran, Some(Approval::PersonForMinutes));
        for part in ["Gave", "Fake keys", "for some minutes"] {
            assert!(ran.contains(part), "{part}: {ran}");
        }
        let refused = shown(Outcome::Denied, None);
        assert!(refused.contains("Wanted"), "{refused}");
        assert!(!refused.contains("API_KEY"), "{refused}");
    }
}
