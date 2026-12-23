//! What opens on top of a screen: the editor for one value, the command palette, questions and
//! help.

use std::sync::Arc;

use ratatui_core::layout::Rect;
use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use zeroize::Zeroizing;

use super::app::{Action, Effect, Secret, Tab};
use super::fuzzy;
use super::look::{Canvas, List, ListId, Rows, cells, chunks, ends};
use super::project::{AppInfo, Filter, Fix, Project, Random};
use super::screens::step_for;
use crate::commands::fix::{self, FixKind};
use crate::ui::input::Input;
use crate::ui::{Text, accent, bad, dim, good, marked, plural, strong, warn};

/// Most rows in the palette.
const ROWS: usize = 50;

/// Columns of a popup, on a screen with room for it.
const WIDTH: u16 = 72;

/// What happens to an overlay after a key.
pub enum Outcome {
    /// It stays open.
    Stay,
    /// It stays open and needs something.
    Ask(Effect),
    Close,
    /// It closes and has an effect.
    Done(Effect),
    /// It closes and the app does something.
    Act(Action),
}

/// Something on top of the screen. It gets every key.
pub enum Overlay {
    Edit(Edit),
    Picker(Picker),
    Change(Change),
    Send(SendTo),
    Command(Command),
    Help,
}

impl Overlay {
    pub fn help() -> Self {
        Self::Help
    }

    /// Every command and every variable.
    pub fn palette(project: &Arc<Project>) -> Self {
        Self::Picker(Picker::new(
            "Do or find",
            commands(),
            Some(Arc::clone(project)),
        ))
    }

    /// Which app to look at.
    pub fn apps(project: &Project) -> Self {
        let mut items = vec![Item::new("All apps", "", Action::Choose(None))];
        for (position, app) in project.apps.iter().enumerate() {
            if app.is_listed() {
                let framework = app.framework.clone().unwrap_or_default();
                let action = Action::Choose(Some(position));
                items.push(Item::new(&app.label, &framework, action));
            }
        }
        Self::Picker(Picker::new("Look at", items, None))
    }

    /// Who gets an env file.
    pub fn send(file: String) -> Self {
        Self::Send(SendTo {
            file,
            user: Input::default(),
            is_wrong: false,
        })
    }

    /// Which command to trace in a folder. `last` is the one from before.
    pub fn command(last: &str, folder: String) -> Self {
        Self::Command(Command {
            input: Input::new(Zeroizing::new(last.to_owned())),
            folder,
        })
    }

    /// Lines that envsift can change.
    pub fn change(fix: Box<fix::Fix>) -> Self {
        Self::Change(Change { fix, top: 0 })
    }

    pub fn key(&mut self, key: KeyEvent) -> Outcome {
        if key.code == KeyCode::Esc {
            return Outcome::Close;
        }
        match self {
            Self::Edit(edit) => edit.key(key),
            Self::Picker(picker) => picker.key(key),
            Self::Change(change) => change.key(key),
            Self::Send(send) => send.key(key),
            Self::Command(command) => command.key(key),
            Self::Help => Outcome::Close,
        }
    }

    pub fn paste(&mut self, text: &str) {
        match self {
            Self::Edit(edit) => edit.input.insert(text),
            Self::Picker(picker) => {
                picker.query.insert(text);
                picker.search();
            }
            Self::Send(send) => send.user.insert(text),
            Self::Command(command) => command.input.insert(text),
            Self::Change(_) | Self::Help => {}
        }
    }

    /// Selects a row that was clicked. Returns whether it was selected already, which opens it.
    pub fn select(&mut self, row: usize) -> bool {
        let Self::Picker(picker) = self else {
            return false;
        };
        let was_selected = picker.list.at == row;
        picker.list.at = row;
        was_selected
    }

    /// The keys for the bottom line, when they are not in the box.
    pub fn keys(&self) -> Vec<(&'static str, &'static str)> {
        match self {
            Self::Picker(_) => vec![("↵", "choose"), ("↑↓", "move"), ("esc", "close")],
            Self::Edit(_) | Self::Change(_) | Self::Send(_) | Self::Command(_) | Self::Help => {
                Vec::new()
            }
        }
    }

    pub fn draw(&mut self, canvas: &mut Canvas<'_, '_>) {
        match self {
            Self::Edit(edit) => edit.draw(canvas),
            Self::Picker(picker) => picker.draw(canvas),
            Self::Change(change) => change.draw(canvas),
            Self::Send(send) => send.draw(canvas),
            Self::Command(command) => command.draw(canvas),
            Self::Help => draw_help(canvas),
        }
    }
}

/// The width of a popup and of the text in it.
fn popup_width(canvas: &Canvas<'_, '_>) -> (u16, usize) {
    let width = WIDTH.min(canvas.area().width.saturating_sub(4));
    (width, usize::from(width).saturating_sub(4))
}

fn keys(keys: &[(&str, &str)]) -> Text {
    let parts = keys.iter().map(|(key, what)| strong(key) + " " + dim(what));
    Text::join(parts, "   ")
}

/// A file a value can go to.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    file: String,
    tracked: bool,
    exists: bool,
}

/// What stands below the line for a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Remark {
    /// How long the value is.
    Length,
    /// The value is a random one.
    Random,
    /// There is no value to save.
    Missing,
}

/// Asks for the value of a variable.
pub struct Edit {
    name: String,
    about: Vec<Text>,
    is_secret: bool,
    /// Whether a random value can be a good one.
    can_be_random: bool,
    /// The file that sets it now.
    source: Option<String>,
    targets: Vec<Target>,
    target: usize,
    example: Option<String>,
    input: Input,
    is_shown: bool,
    remark: Remark,
}

impl Edit {
    /// Without an app, the first one that reads or sets the variable.
    pub fn new(project: &Project, name: String, app: Option<usize>) -> Self {
        let variable = project.variables.iter().find(|it| it.name == name);
        let app = app.or_else(|| variable?.apps.keys().next().copied());
        let info = project.apps.get(app.unwrap_or(0));
        let in_app = variable.and_then(|it| it.apps.get(&app?));
        let source = in_app.and_then(|it| Some(it.value.as_ref()?.place.file.clone()));

        let files = info.map(|app| app.files.as_slice()).unwrap_or_default();
        let mut targets: Vec<Target> = files
            .iter()
            .map(|file| Target {
                file: file.path.clone(),
                tracked: file.tracked,
                exists: true,
            })
            .collect();
        // The file that has it comes first, then the ones that git ignores.
        targets.sort_by_key(|target| (Some(&target.file) != source.as_ref(), target.tracked));
        if targets.iter().all(|target| target.tracked) {
            let dir = info.map(|app| app.dir.as_str()).unwrap_or_default();
            let file = if targets.is_empty() {
                ".env"
            } else {
                ".env.local"
            };
            targets.push(Target {
                file: if dir.is_empty() {
                    file.to_owned()
                } else {
                    format!("{dir}/{file}")
                },
                tracked: false,
                exists: false,
            });
        }
        let known = variable.and_then(|it| it.about.as_ref());
        let mut about: Vec<Text> = known.iter().map(|it| Text::from(&it.description)).collect();
        about.extend(known.and_then(|it| it.url.as_ref()).map(dim));
        Self {
            about,
            is_secret: variable.is_none_or(|it| it.secret),
            can_be_random: variable.is_none_or(|it| it.random != Random::Never),
            source,
            targets,
            target: 0,
            example: info.and_then(|app| app.example.clone()),
            input: Input::default(),
            is_shown: false,
            remark: Remark::Length,
            name,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Asks for the current value. A secret stays in its file: the line starts empty.
    pub fn wants_value(&self) -> Option<Effect> {
        let file = self.source.clone().filter(|_| !self.is_secret)?;
        let name = self.name.clone();
        Some(Effect::Load { file, name })
    }

    /// Asks for a random value.
    pub fn wants_random(&self) -> Option<Effect> {
        Some(Effect::Propose {
            name: self.name.clone(),
            example: self.example.clone(),
        })
    }

    /// The current value, unless something was typed already.
    pub fn start_with(&mut self, value: Zeroizing<String>) {
        if self.input.is_empty() {
            self.input = Input::new(value);
        }
    }

    pub fn propose(&mut self, value: Zeroizing<String>) {
        self.input = Input::new(value);
        self.remark = Remark::Random;
        // Whoever wants a random value wants one that nobody knows, whatever its name says.
        self.is_secret = true;
    }

    /// Shows dots again instead of the value.
    pub fn hide(&mut self) {
        self.is_shown = false;
    }

    fn key(&mut self, key: KeyEvent) -> Outcome {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Enter if self.input.is_empty() => self.remark = Remark::Missing,
            KeyCode::Enter => {
                return Outcome::Done(Effect::Save {
                    file: self.targets[self.target].file.clone(),
                    name: self.name.clone(),
                    value: Secret(Zeroizing::new(self.input.text().to_owned())),
                });
            }
            KeyCode::Tab => self.target = (self.target + 1) % self.targets.len(),
            KeyCode::Char('r') if control => self.is_shown = !self.is_shown,
            KeyCode::Char('g') if control && self.can_be_random => {
                return self.wants_random().map_or(Outcome::Stay, Outcome::Ask);
            }
            _ => {
                if self.input.key(key) {
                    self.remark = Remark::Length;
                }
            }
        }
        Outcome::Stay
    }

    fn draw(&self, canvas: &mut Canvas<'_, '_>) {
        let (width, inner) = popup_width(canvas);
        let mut lines: Vec<Text> = self.about.iter().flat_map(|it| it.wrap(inner)).collect();
        if !lines.is_empty() {
            lines.push(Text::new());
        }
        let row = cells(lines.len());
        lines.push(dim("Value"));
        let length = self.input.text().chars().count();
        lines.push(match (length, self.remark) {
            (0, Remark::Missing) => bad("       type or paste a value first"),
            (0, _) if self.source.is_some() && self.is_secret => {
                dim("       the old value stays until you save")
            }
            (0, _) => dim("       type or paste it"),
            (_, Remark::Random) => good(format!("       random, {length} characters")),
            _ => dim(format!("       {}", plural(length, "character"))),
        });
        lines.push(Text::new());
        let target = &self.targets[self.target];
        lines.push(dim("File   ") + strong(&target.file));
        lines.push(if target.tracked {
            warn("       in git: everybody with access can read it")
        } else if target.exists {
            dim("       only on this machine")
        } else {
            dim("       a new file, only on this machine")
        });
        lines.push(Text::new());
        let mut hints = vec![("↵", "save")];
        if self.targets.len() > 1 {
            hints.push(("tab", "other file"));
        }
        if self.is_secret {
            hints.push(("^r", if self.is_shown { "hide" } else { "show" }));
        }
        if self.can_be_random {
            hints.push(("^g", "random"));
        }
        hints.push(("esc", "cancel"));
        lines.push(keys(&hints));

        let height = cells(lines.len() + 2);
        let title = strong(&self.name);
        let area = canvas.popup(width, height, &title, &Text::new());
        canvas.lines(area, &lines);
        let field = Rect {
            x: area.x + 7,
            y: area.y + row,
            width: area.width.saturating_sub(7),
            height: 1,
        };
        let dots = self.is_secret && !self.is_shown;
        let (shown, column) = self.input.shown(usize::from(field.width), dots);
        canvas.text(field, 0, &shown);
        canvas.cursor(field, column, 0);
    }
}

/// Shows the lines that a change is about, and asks before it is made.
pub struct Change {
    fix: Box<fix::Fix>,
    /// First visible line.
    top: usize,
}

impl Change {
    /// The key that makes the change. Enter opened this box, so it is not enough for a change that
    /// does more than add names. A file outside of the repository is not changed at all.
    fn apply_key(&self) -> Option<(KeyCode, &'static str)> {
        match (self.fix.changes.is_empty(), self.fix.is_safe) {
            (true, _) => None,
            (false, true) => Some((KeyCode::Enter, "↵")),
            (false, false) => Some((KeyCode::Char('y'), "y")),
        }
    }

    /// The lines that go and come, completely. Values in them are hidden already.
    fn lines(&self, width: usize) -> Vec<Text> {
        let mut lines = Vec::new();
        for change in &self.fix.changes {
            let sides = [(bad("- "), &change.before), (good("+ "), &change.after)];
            for (sign, text) in sides {
                let mut start = dim(format!("{:>3} ", change.line)) + sign;
                let room = width.saturating_sub(start.width());
                for part in text.iter().flat_map(|text| chunks(text, room)) {
                    let next = Text::from(" ".repeat(start.width()));
                    lines.push(std::mem::replace(&mut start, next) + part);
                }
            }
        }
        lines
    }

    fn key(&mut self, key: KeyEvent) -> Outcome {
        if self.apply_key().is_some_and(|(code, _)| code == key.code) {
            return Outcome::Done(Effect::Change(self.fix.clone()));
        }
        if let Some(step) = step_for(key) {
            self.top = step.scroll(self.top);
        }
        Outcome::Stay
    }

    fn draw(&mut self, canvas: &mut Canvas<'_, '_>) {
        let (width, room) = popup_width(canvas);
        let mut below = Vec::new();
        if let Some(warning) = &self.fix.warning {
            below.push(Text::new());
            below.extend((warn("! ") + marked(warning)).wrap(room));
        }
        below.push(Text::new());
        let lines = self.lines(room);
        let most = canvas.area().height.saturating_sub(cells(below.len()) + 5);
        let shown = cells(lines.len()).min(most).max(1);
        let mut hints = Vec::new();
        if let Some((_, key)) = self.apply_key() {
            hints.push((key, "change it"));
        }
        if usize::from(shown) < lines.len() {
            hints.push(("↑↓", "scroll"));
        }
        hints.push(("esc", "cancel"));
        below.push(keys(&hints));
        let note = match (self.fix.is_safe, self.fix.kind) {
            (true, FixKind::Gitignore) => "only adds a line",
            (true, _) => "only adds names",
            (false, _) => "",
        };
        let height = shown + cells(below.len()) + 2;
        let area = canvas.popup(width, height, &marked(&self.fix.title), &dim(note));
        let text = Rect {
            height: shown,
            ..area
        };
        let shown_lines = usize::from(shown);
        self.top = self.top.min(lines.len().saturating_sub(shown_lines));
        canvas.lines(text, &lines[self.top..]);
        canvas.scrollbar(text, self.top, shown_lines, lines.len());
        let rest = Rect {
            y: area.y + shown,
            height: area.height.saturating_sub(shown),
            ..area
        };
        canvas.lines(rest, &below);
    }
}

/// Asks who gets an env file.
pub struct SendTo {
    file: String,
    user: Input,
    is_wrong: bool,
}

impl SendTo {
    fn key(&mut self, key: KeyEvent) -> Outcome {
        self.is_wrong = false;
        if key.code == KeyCode::Enter {
            let user = self.user.text().trim().trim_start_matches('@');
            let is_name = |c: char| c.is_ascii_alphanumeric() || c == '-';
            if user.is_empty() || user.starts_with('-') || !user.chars().all(is_name) {
                self.is_wrong = true;
                return Outcome::Stay;
            }
            let words = ["send", &self.file, "--to", user];
            return Outcome::Done(Effect::Run {
                words: words.map(str::to_owned).to_vec(),
                folder: String::new(),
            });
        }
        self.user.key(key);
        Outcome::Stay
    }

    fn draw(&self, canvas: &mut Canvas<'_, '_>) {
        let (width, _) = popup_width(canvas);
        let title = Text::from("Send ") + strong(&self.file);
        let area = canvas.popup(width, 8, &title, &Text::new());
        canvas.text(
            area,
            0,
            &dim("It is encrypted to the SSH keys on their GitHub profile."),
        );
        let mut field = area;
        field.y += 2;
        field.height = 1;
        canvas.text(field, 0, &dim("GitHub user"));
        field.x += 13;
        field.width = field.width.saturating_sub(13);
        let (shown, column) = self.user.shown(usize::from(field.width), false);
        canvas.text(field, 0, &shown);
        canvas.cursor(field, column, 0);
        if self.is_wrong {
            canvas.text(area, 3, &bad("             that is not a GitHub username"));
        }
        canvas.text(area, 5, &keys(&[("↵", "send"), ("esc", "cancel")]));
    }
}

/// Asks which command to trace.
pub struct Command {
    input: Input,
    /// Relative to the repository.
    folder: String,
}

impl Command {
    fn key(&mut self, key: KeyEvent) -> Outcome {
        if key.code == KeyCode::Enter {
            let command = self.input.text().trim().to_owned();
            if command.is_empty() {
                return Outcome::Stay;
            }
            return Outcome::Act(Action::Trace {
                command,
                folder: self.folder.clone(),
            });
        }
        self.input.key(key);
        Outcome::Stay
    }

    fn draw(&self, canvas: &mut Canvas<'_, '_>) {
        let (width, _) = popup_width(canvas);
        let title = strong("Trace a command");
        let area = canvas.popup(width, 8, &title, &dim(&self.folder));
        let about = "It runs without input. Its output stays on this screen.";
        canvas.text(area, 0, &dim(about));
        let mut field = area;
        field.y += 2;
        field.height = 1;
        canvas.text(field, 0, &dim("Command"));
        field.x += 9;
        field.width = field.width.saturating_sub(9);
        let (shown, column) = self.input.shown(usize::from(field.width), false);
        if self.input.is_empty() {
            canvas.text(field, 0, &dim("npm run dev"));
        } else {
            canvas.text(field, 0, &shown);
        }
        canvas.cursor(field, column, 0);
        canvas.text(area, 5, &keys(&[("↵", "run"), ("esc", "cancel")]));
    }
}

/// One thing to pick.
struct Item {
    label: String,
    hint: String,
    action: Action,
}

impl Item {
    fn new(label: &str, hint: &str, action: Action) -> Self {
        Self {
            label: label.to_owned(),
            hint: hint.to_owned(),
            action,
        }
    }
}

/// A row that matches what was typed.
enum Found {
    Item(usize),
    /// Position in [`Project::apps`].
    App(usize),
    Name(String),
}

/// A list to pick from by typing.
pub struct Picker {
    title: &'static str,
    items: Vec<Item>,
    /// Its variables can be picked too.
    project: Option<Arc<Project>>,
    query: Input,
    found: Vec<(Found, Vec<usize>)>,
    list: List,
}

impl Picker {
    fn new(title: &'static str, items: Vec<Item>, project: Option<Arc<Project>>) -> Self {
        let mut picker = Self {
            title,
            items,
            project,
            query: Input::default(),
            found: Vec::new(),
            list: List::default(),
        };
        picker.search();
        picker
    }

    fn search(&mut self) {
        let query = self.query.text().trim();
        let items = self.items.iter().enumerate();
        let items = items.map(|(index, item)| {
            // The command behind it can be typed too.
            let text = format!("{} {}", item.label, item.hint);
            (text, Found::Item(index))
        });
        // Without a query the list would be the whole project.
        let project = self.project.iter().filter(|_| !query.is_empty());
        let names = project
            .flat_map(|project| &project.variables)
            .map(|variable| (variable.name.clone(), Found::Name(variable.name.clone())));
        let apps = self.project.iter().filter(|_| !query.is_empty());
        let apps = apps.flat_map(|project| project.apps.iter().enumerate());
        // Few and what the screens are about, so they come before all names with the same word.
        let apps = apps.filter(|(_, app)| app.is_listed() && is_start_of(query, app));
        let apps = apps.map(|(position, app)| (app.label.clone(), Found::App(position)));
        let mut found = fuzzy::rank(query, apps);
        found.extend(fuzzy::rank(query, items.chain(names)));
        found.truncate(ROWS);
        self.found = found.into_iter().map(|(at, row)| (row, at.at)).collect();
        self.list = List::default();
    }

    fn key(&mut self, key: KeyEvent) -> Outcome {
        if key.code == KeyCode::Enter {
            let Some((found, _)) = self.found.get(self.list.at) else {
                return Outcome::Stay;
            };
            return Outcome::Act(match found {
                Found::Item(index) => self.items[*index].action.clone(),
                Found::App(position) => Action::Choose(Some(*position)),
                Found::Name(name) => Action::Fix(Fix::Look { name: name.clone() }),
            });
        }
        // Letters are typed here, so only the arrow keys move.
        let moves = !matches!(key.code, KeyCode::Char(_) | KeyCode::Home | KeyCode::End);
        if let Some(step) = step_for(key).filter(|_| moves) {
            self.list.step(step, self.found.len());
        } else if self.query.key(key) {
            self.search();
        }
        Outcome::Stay
    }

    fn draw(&mut self, canvas: &mut Canvas<'_, '_>) {
        let (width, _) = popup_width(canvas);
        // With a search the box keeps its size, else it is as high as the list.
        let rows = self.project.as_ref().map_or(self.items.len(), |_| ROWS);
        let room = canvas.area().height.saturating_sub(4).min(22);
        let height = cells(rows + 4).min(room);
        let area = canvas.popup(width, height, &strong(self.title), &Text::new());
        canvas.text(area, 0, &accent("› "));
        let mut field = area;
        field.x += 2;
        field.width = field.width.saturating_sub(2);
        field.height = 1;
        let (shown, column) = self.query.shown(usize::from(field.width), false);
        canvas.text(field, 0, &shown);
        canvas.cursor(field, column, 0);
        let list = Rect {
            y: area.y + 2,
            height: area.height.saturating_sub(2),
            ..area
        };
        if self.found.is_empty() {
            canvas.text(list, 0, &dim("  Nothing matches."));
            return;
        }
        let (found, items) = (&self.found, &self.items);
        let project = self.project.as_ref();
        let draw = |row: usize, width: usize| {
            let (row, at) = &found[row];
            let line = match row {
                Found::Item(index) => {
                    let item = &items[*index];
                    ends(&highlighted(&item.label, at), dim(&item.hint), width)
                }
                Found::App(position) => {
                    let app = project.and_then(|project| project.apps.get(*position));
                    let label = app.map_or("", |app| app.label.as_str());
                    ends(&highlighted(label, at), dim("app"), width)
                }
                Found::Name(name) => ends(&highlighted(name, at), dim("variable"), width),
            };
            vec![line]
        };
        let rows = Rows {
            count: found.len(),
            height: 1,
            draw: &draw,
        };
        canvas.list(list, &mut self.list, ListId::Picker, true, &rows);
    }
}

/// Whether a part of the name of an app starts with what was typed.
fn is_start_of(query: &str, app: &AppInfo) -> bool {
    let (query, label) = (query.to_lowercase(), app.label.to_lowercase());
    let mut starts = label.match_indices(&query).map(|(at, _)| at);
    starts.any(|at| !label[..at].ends_with(char::is_alphanumeric))
}

/// A name with the characters that were typed set off.
pub fn highlighted(name: &str, at: &[usize]) -> Text {
    let mut text = Text::new();
    let mut run = String::new();
    let mut is_hit = false;
    for (index, c) in name.chars().enumerate() {
        let hit = at.binary_search(&index).is_ok();
        if hit != is_hit {
            text += paint(&run, is_hit);
            run.clear();
            is_hit = hit;
        }
        run.push(c);
    }
    text + paint(&run, is_hit)
}

fn paint(run: &str, is_hit: bool) -> Text {
    if is_hit { accent(run) } else { Text::from(run) }
}

/// What the palette offers besides variables.
fn commands() -> Vec<Item> {
    let list = |filter| Action::Fix(Fix::List(filter));
    let run = Action::Run;
    vec![
        Item::new("Home", "1", Action::Open(Tab::Home)),
        Item::new("Variables", "2", Action::Open(Tab::Variables)),
        Item::new("Agents", "3", Action::Open(Tab::Agents)),
        Item::new("Trace", "4", Action::Open(Tab::Trace)),
        Item::new("Leaks", "5", Action::Open(Tab::Leaks)),
        Item::new("Look at one app", "a", Action::PickApp),
        Item::new("Show missing variables", "", list(Filter::Missing)),
        Item::new(
            "Show variables not in the example",
            "",
            list(Filter::Undocumented),
        ),
        Item::new("Show variables nothing reads", "", list(Filter::Unused)),
        Item::new("Show secrets", "", list(Filter::Secrets)),
        Item::new(
            "Read the project again",
            "R",
            Action::Effect(Effect::Refresh),
        ),
        Item::new("Set up the env file", "envsift setup", run(&["setup"])),
        Item::new(
            "Set up AI agents",
            "envsift agent init",
            run(&["agent", "init"]),
        ),
        Item::new(
            "Review the agent policy",
            "envsift agent trust",
            run(&["agent", "trust"]),
        ),
        Item::new(
            "Take back what agents may use",
            "envsift agent revoke",
            Action::Effect(Effect::Revoke),
        ),
        Item::new(
            "Pause every agent",
            "envsift agent pause",
            Action::Effect(Effect::Pause),
        ),
        Item::new("Check this branch", "envsift check", run(&["check"])),
        Item::new(
            "Compare with hosting platforms",
            "envsift drift",
            run(&["drift"]),
        ),
        Item::new("Open the report", "envsift report", run(&["report"])),
        Item::new("Trace a command", "envsift trace", Action::AskCommand),
        Item::new(
            "Block secrets in commits",
            "envsift guard",
            run(&["guard", "install"]),
        ),
        Item::new(
            "Recover from a committed file",
            "envsift panic",
            run(&["panic"]),
        ),
        Item::new("Show my key", "envsift key", run(&["key"])),
        Item::new("Quit", "q", Action::Effect(Effect::Quit)),
    ]
}

/// Keys by where they work.
const HELP: &[(&str, &[(&str, &str)])] = &[
    (
        "Everywhere",
        &[
            ("1 to 5", "screens"),
            (":", "do or find anything"),
            ("↑ ↓", "move, or j and k"),
            ("a", "look at one app"),
            ("R", "read the code again"),
            ("esc", "back"),
            ("q", "quit"),
        ],
    ),
    (
        "Variables",
        &[
            ("/", "search"),
            ("f", "only some of them"),
            ("↵", "every place"),
            ("r", "show the value briefly"),
            ("e", "change the value"),
            ("g", "random value"),
            ("o", "open in your editor"),
            ("c", "copy the name"),
            ("d", "open its web page"),
            ("s", "send the file to someone"),
        ],
    ),
    (
        "Agents",
        &[
            ("y", "allow once"),
            ("t", "allow for 15 minutes"),
            ("n", "do not allow"),
            ("x", "take back permissions"),
            ("p", "pause every agent"),
        ],
    ),
    (
        "Trace and Leaks",
        &[
            ("s", "stop the command"),
            ("w", "save as allowed"),
            ("tab", "output or details"),
            ("d", "where to rotate a secret"),
        ],
    ),
    (
        "In the table",
        &[
            ("not set", "read, but nothing sets it"),
            ("optional", "the code works without it"),
            ("missing", "the app stops without it"),
            ("auto", "the system or your shell"),
            ("no", "not listed there"),
        ],
    ),
];

fn draw_help(canvas: &mut Canvas<'_, '_>) {
    let column = |titles: &[usize]| {
        let mut lines = Vec::new();
        for &index in titles {
            let (title, keys) = HELP[index];
            if !lines.is_empty() {
                lines.push(Text::new());
            }
            lines.push(accent(title));
            for (key, what) in keys {
                let gap = " ".repeat(9_usize.saturating_sub(Text::from(*key).width()));
                lines.push(strong(key) + gap + *what);
            }
        }
        lines
    };
    let left = column(&[0, 2, 3]);
    let mut right = column(&[1, 4]);
    right.push(Text::new());
    right.push(dim("Hold shift to select text."));
    let height = cells(left.len().max(right.len()) + 2);
    let (width, _) = popup_width(canvas);
    let area = canvas.popup(width, height, &strong("Keys"), &dim("any key closes this"));
    let half = area.width / 2;
    let first = Rect {
        width: half.saturating_sub(1),
        ..area
    };
    let second = Rect {
        x: area.x + half,
        width: area.width - half,
        ..area
    };
    canvas.lines(first, &left);
    canvas.lines(second, &right);
}
