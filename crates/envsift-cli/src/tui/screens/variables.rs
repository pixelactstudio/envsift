//! Variables: every name in one table, with where its value comes from and who reads it.

use std::cmp::Reverse;
use std::time::{Duration, Instant};

use envsift_core::automatic::is_read_by_libraries;
use envsift_core::rules::rules;
use envsift_core::scanner::Scope;
use envsift_core::shape::{KeyMode, Shape, ShapeKind};
use ratatui_core::layout::Rect;
use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent};
use zeroize::Zeroizing;

use super::{search_line, step_for};
use crate::tui::app::{Action, Effect, View};
use crate::tui::fuzzy;
use crate::tui::input::Input;
use crate::tui::look::{Canvas, List, ListId, Rows, Step, cells, chunks, ends, fill, focus};
use crate::tui::overlay::highlighted;
use crate::tui::project::{Cell, Filter, Place, Project, Random, Read, Value, Variable};
use crate::ui::{Block, Pairs, Text, Tone, accent, bad, badge, dim, good, plural, strong, warn};

/// How long a value stays visible.
const REVEAL: Duration = Duration::from_secs(8);

/// From this width on the details are next to the table instead of below it.
const WIDE: u16 = 118;

/// Columns of the details next to the table: few, so that the table has room for apps and files.
const SIDE: (u16, u16) = (38, 64);

/// Lines of the details below the table, with the border.
const DETAILS: u16 = 9;

/// Columns of one app in the table.
const APP: usize = 9;

/// Columns for the apps that have none of their own.
const OTHERS: usize = 8;

/// Places that read a variable, in details with much and with little room.
const PLACES: (usize, usize) = (8, 1);

/// Columns of the labels in the details.
const LABEL: usize = 9;

/// A value on the screen, for a moment.
pub struct Revealed {
    pub name: String,
    pub value: Zeroizing<String>,
}

/// The state of the screen.
#[derive(Default)]
pub struct Variables {
    query: Input,
    is_typing: bool,
    filter: Filter,
    rows: Vec<Row>,
    list: List,
    /// Name of the selected variable, to find it again when the list changes.
    selected: Option<String>,
    /// All places of the variable, instead of the table.
    places: Option<List>,
    revealed: Option<(Revealed, Instant)>,
    /// Seconds left as they were drawn last.
    left: u64,
    now: Option<Instant>,
}

/// One row of the table.
struct Row {
    /// Position in [`Project::variables`].
    variable: usize,
    /// The characters that match the search.
    at: Vec<usize>,
}

impl Variables {
    pub fn is_typing(&self) -> bool {
        self.is_typing
    }

    /// Hides the value.
    pub fn hide(&mut self) {
        self.revealed = None;
    }

    pub fn reveal(&mut self, revealed: Revealed, now: Instant) {
        if self.selected.as_ref() == Some(&revealed.name) {
            self.revealed = Some((revealed, now + REVEAL));
            self.now = Some(now);
        }
    }

    /// Lets time pass. Returns whether something on the screen changed.
    pub fn tick(&mut self, now: Instant) -> bool {
        self.now = Some(now);
        let Some((_, until)) = &self.revealed else {
            return false;
        };
        if now >= *until {
            self.revealed = None;
            return true;
        }
        seconds_left(*until, now) != self.left
    }

    /// Goes back to the first row.
    pub fn start_over(&mut self) {
        self.selected = None;
        self.places = None;
    }

    /// Selects a variable. Everything that could hide it is switched off.
    pub fn show(&mut self, name: &str) {
        self.query.clear();
        self.is_typing = false;
        self.filter = Filter::All;
        self.places = None;
        self.selected = Some(name.to_owned());
    }

    pub fn filter(&mut self, filter: Filter) {
        self.query.clear();
        // From another screen, `/` starts with an empty search.
        self.is_typing = filter == Filter::All;
        self.filter = filter;
        self.places = None;
        self.selected = None;
    }

    pub fn paste(&mut self, text: &str) {
        self.is_typing = true;
        self.query.insert(text);
        self.selected = None;
    }

    /// Finds the rows again after the project, the app, the filter or the search changed.
    pub fn refresh(&mut self, view: &View<'_>) {
        let query = self.query.text().trim();
        let variables = view.project.variables.iter().enumerate();
        let kept = variables.filter(|(_, variable)| {
            let is_here = view.app.is_none_or(|app| variable.apps.contains_key(&app));
            is_here && self.filter.keeps(variable)
        });
        let kept = kept.map(|(position, variable)| (variable.name.clone(), position));
        let rows = fuzzy::rank(query, kept).into_iter();
        let rows = rows.map(|(found, variable)| Row {
            variable,
            at: found.at,
        });
        self.rows = rows.collect();
        let name = |row: &Row| &view.project.variables[row.variable].name;
        let wanted = self.selected.as_ref();
        let at = self.rows.iter().position(|row| Some(name(row)) == wanted);
        let last = self.rows.len().saturating_sub(1);
        self.list.at = at.unwrap_or(if wanted.is_none() {
            0
        } else {
            self.list.at.min(last)
        });
        self.select(view.project);
    }

    /// Notes which variable is selected, and hides the value of the one before.
    fn select(&mut self, project: &Project) {
        let row = self.rows.get(self.list.at);
        let name = row.map(|row| project.variables[row.variable].name.clone());
        if name != self.selected {
            self.selected = name;
            self.hide();
            self.places = self.places.map(|_| List::default());
        }
    }

    fn variable<'a>(&self, project: &'a Project) -> Option<&'a Variable> {
        let row = self.rows.get(self.list.at)?;
        project.variables.get(row.variable)
    }

    pub fn key(&mut self, key: KeyEvent, view: &View<'_>) -> Option<Action> {
        if self.is_typing {
            return self.type_key(key, view);
        }
        if let Some(step) = step_for(key) {
            self.step(step, view);
            return None;
        }
        match key.code {
            KeyCode::Char('/') => {
                self.places = None;
                self.is_typing = true;
            }
            KeyCode::Char('f') => {
                let at = Filter::ALL.iter().position(|it| *it == self.filter);
                let next = (at.unwrap_or(0) + 1) % Filter::ALL.len();
                self.filter = Filter::ALL[next];
                self.places = None;
                self.refresh(view);
            }
            KeyCode::Char('a') => return Some(Action::PickApp),
            KeyCode::Esc => return self.back(view),
            KeyCode::Enter if self.places.is_none() => {
                self.places = self.variable(view.project).map(|_| List::default());
            }
            KeyCode::Enter => return self.open(view),
            KeyCode::Char(c) => return self.command(c, view),
            _ => {}
        }
        None
    }

    /// Letters go to the search. The arrow keys still move, so nobody has to leave it.
    fn type_key(&mut self, key: KeyEvent, view: &View<'_>) -> Option<Action> {
        match key.code {
            KeyCode::Enter => self.is_typing = false,
            KeyCode::Esc => {
                self.is_typing = false;
                self.query.clear();
                self.refresh(view);
            }
            KeyCode::Up => self.step(Step::Up, view),
            KeyCode::Down => self.step(Step::Down, view),
            KeyCode::PageUp => self.step(Step::PageUp, view),
            KeyCode::PageDown => self.step(Step::PageDown, view),
            _ => {
                if self.query.key(key) {
                    // The best match, not the one that was selected before.
                    self.selected = None;
                    self.refresh(view);
                }
            }
        }
        None
    }

    fn step(&mut self, step: Step, view: &View<'_>) {
        if let Some(mut list) = self.places {
            let variable = self.variable(view.project);
            list.step(step, variable.map_or(0, |it| places(view, it).len()));
            self.places = Some(list);
        } else {
            self.list.step(step, self.rows.len());
            self.select(view.project);
        }
    }

    /// Leaves one thing after the other: the places, the search, the filter, the app.
    fn back(&mut self, view: &View<'_>) -> Option<Action> {
        if self.revealed.is_some() {
            self.hide();
        } else if self.places.is_some() {
            self.places = None;
        } else if !self.query.is_empty() || self.filter != Filter::All {
            self.query.clear();
            self.filter = Filter::All;
            self.refresh(view);
        } else if view.app.is_some() {
            return Some(Action::Choose(None));
        }
        None
    }

    fn command(&mut self, key: char, view: &View<'_>) -> Option<Action> {
        let variable = self.variable(view.project)?;
        let name = variable.name.clone();
        let source = source(variable, view.app).cloned();
        let app = view.app;
        match key {
            'e' => Some(Action::Set { name, app }),
            'g' if variable.random != Random::Never => Some(Action::Generate { name, app }),
            'g' => {
                let url = variable.about.as_ref().and_then(|it| it.url.as_ref());
                Some(Action::Notice(if url.is_some() {
                    "A random value would not work here: d opens the page to get one, e sets it."
                } else {
                    "A random value would not work here: press e to type one."
                }))
            }
            'r' if self.revealed.is_some() => {
                self.hide();
                None
            }
            'r' => Some(match source {
                Some(Value { place, .. }) => Action::Effect(Effect::Reveal {
                    file: place.file,
                    name,
                }),
                None => Action::Notice("It has no value to show."),
            }),
            'o' => self.open(view),
            'c' => Some(Action::Effect(Effect::Copy(name))),
            'd' => Some(
                match variable.about.as_ref().and_then(|it| it.url.clone()) {
                    Some(url) => Action::Effect(Effect::Browse(url)),
                    None => Action::Notice("No web page is known for it."),
                },
            ),
            's' => Some(match source {
                Some(Value { place, .. }) => Action::Send { file: place.file },
                None => Action::Notice("No env file sets it, so there is nothing to send."),
            }),
            _ => None,
        }
    }

    /// Opens the selected place, the assignment or the first use in the editor.
    fn open(&self, view: &View<'_>) -> Option<Action> {
        let variable = self.variable(view.project)?;
        let places = places(view, variable);
        let place = match self.places {
            Some(list) => places.get(list.at).cloned(),
            None => places.first().cloned(),
        };
        Some(match place {
            Some(line) => Action::Effect(Effect::Edit {
                file: line.place.file,
                line: line.place.line,
            }),
            None => Action::Notice("No file has it."),
        })
    }

    /// Selects what was clicked. A second click opens it.
    pub fn click(&mut self, list: ListId, row: usize, view: &View<'_>) -> Option<Action> {
        if let (ListId::Places, Some(places)) = (list, &mut self.places) {
            let was_selected = places.at == row;
            places.at = row;
            return if was_selected { self.open(view) } else { None };
        }
        if list != ListId::Variables {
            return None;
        }
        self.is_typing = false;
        if self.list.at == row {
            self.places = Some(List::default());
        }
        self.list.at = row.min(self.rows.len().saturating_sub(1));
        self.select(view.project);
        None
    }

    /// The keys for the bottom line.
    pub fn keys(&self, view: &View<'_>) -> Vec<(&'static str, &'static str)> {
        if self.is_typing {
            vec![("↵", "keep"), ("esc", "clear"), ("↑↓", "move")]
        } else if view.project.variables.is_empty() {
            Vec::new()
        } else if self.rows.is_empty() {
            vec![("/", "search"), ("f", "filter"), ("esc", "show the others")]
        } else if self.places.is_some() {
            vec![
                ("↵", "open"),
                ("esc", "back"),
                ("r", "reveal"),
                ("e", "edit"),
            ]
        } else {
            vec![
                ("/", "search"),
                ("e", "edit"),
                ("r", "reveal"),
                ("g", "random"),
                ("f", "filter"),
                ("o", "open"),
                ("↵", "all places"),
                ("a", "app"),
                ("s", "send"),
            ]
        }
    }

    pub fn draw(&mut self, canvas: &mut Canvas<'_, '_>, area: Rect, view: &View<'_>) {
        if let (Some((_, until)), Some(now)) = (&self.revealed, self.now) {
            self.left = seconds_left(*until, now);
        }
        let variable = self.variable(view.project);
        let Some(variable) = variable else {
            self.draw_table(canvas, area, view);
            return;
        };
        if self.places.is_some() {
            self.draw_places(canvas, area, view, variable);
            return;
        }
        let (table, details) = if area.width >= WIDE {
            let width = (area.width - 80).clamp(SIDE.0, SIDE.1);
            let table = Rect {
                width: area.width - width,
                ..area
            };
            let details = Rect {
                x: area.x + table.width,
                width,
                ..area
            };
            (table, details)
        } else {
            let height = DETAILS.min(area.height / 2);
            let table = Rect {
                height: area.height - height,
                ..area
            };
            let details = Rect {
                y: area.y + table.height,
                height,
                ..area
            };
            (table, details)
        };
        self.draw_table(canvas, table, view);
        self.draw_details(canvas, details, view, variable);
    }

    fn draw_table(&mut self, canvas: &mut Canvas<'_, '_>, area: Rect, view: &View<'_>) {
        let project = view.project;
        let mut title = Text::from("Variables");
        if let Some(app) = view.app.and_then(|app| project.apps.get(app)) {
            title += " of ";
            title += strong(&app.label);
        }
        if self.filter != Filter::All {
            title += ", ";
            title += accent(self.filter.label());
        }
        let count = plural(self.rows.len(), "name");
        let is_all = self.query.is_empty() && self.filter == Filter::All;
        let note = if is_all {
            dim(count)
        } else {
            accent(self.rows.len().to_string()) + dim(format!(" of {}", project.variables.len()))
        };
        // A panel takes two columns for its border and two for the space next to it.
        let columns = Columns::new(self, view, usize::from(area.width).saturating_sub(6));
        if !columns.others.is_empty() {
            title += dim(format!("  {} more: press a", columns.others.len()));
        }
        let inner = canvas.panel(area, &title, &note, focus(true));

        let mut top = inner;
        if self.is_typing || !self.query.is_empty() {
            search_line(canvas, inner, &self.query, self.is_typing);
            top.y += 1;
            top.height = top.height.saturating_sub(1);
        }
        canvas.text(top, 0, &(Text::from("  ") + columns.header(view)));
        let list = Rect {
            y: top.y + 1,
            height: top.height.saturating_sub(1),
            ..top
        };
        if self.rows.is_empty() {
            let text = if view.is_reading && project.files_scanned.is_none() {
                "  Reading the code…"
            } else if project.variables.is_empty() {
                "  No code mentions an env variable, and there is no env file."
            } else if self.query.is_empty() {
                "  None. Press esc to see the others."
            } else {
                "  Nothing matches."
            };
            canvas.text(list, 0, &dim(text));
            return;
        }
        let rows = &self.rows;
        let draw = |row: usize, _: usize| {
            let row = &rows[row];
            let variable = &project.variables[row.variable];
            vec![columns.row(variable, &row.at, view)]
        };
        let rows = Rows {
            count: rows.len(),
            height: 1,
            draw: &draw,
        };
        canvas.list(list, &mut self.list, ListId::Variables, true, &rows);
    }

    fn draw_details(
        &self,
        canvas: &mut Canvas<'_, '_>,
        area: Rect,
        view: &View<'_>,
        variable: &Variable,
    ) {
        let note = self.countdown();
        let inner = canvas.panel(area, &strong(&variable.name), &note, focus(false));
        let places = if area.height > DETAILS {
            PLACES.0
        } else {
            PLACES.1
        };
        let width = usize::from(inner.width);
        let room = usize::from(inner.height);
        canvas.lines(inner, &self.details(view, variable, places, (width, room)));
    }

    /// How long the value stays visible.
    fn countdown(&self) -> Text {
        if self.revealed.is_none() {
            return Text::new();
        }
        warn(format!("hides in {} s", self.left))
    }

    /// `places` is how many places that read it are listed. There is room for `width` columns
    /// and `height` lines.
    fn details(
        &self,
        view: &View<'_>,
        variable: &Variable,
        places: usize,
        (width, height): (usize, usize),
    ) -> Vec<Text> {
        let mut pairs = Pairs::new();
        let value = source(variable, view.app);
        let shown = self.revealed.as_ref().map(|(revealed, _)| revealed);
        let mut lines = Vec::new();
        if let Some(revealed) = shown.filter(|it| it.name == variable.name) {
            let mut value = chunks(&revealed.value, width.saturating_sub(LABEL));
            if value.len() > height {
                value.truncate(height.saturating_sub(1));
                value.push("…  o opens the file with all of it".to_owned());
            }
            for (index, line) in value.iter().enumerate() {
                let label = if index == 0 { "Value" } else { "" };
                lines.push(dim(format!("{label:<LABEL$}")) + strong(line));
            }
        } else {
            let mut shape = value.map_or_else(|| missing(view, variable), describe);
            if value.is_some() && rules().public_prefix(&variable.name).is_some() {
                shape += "  ";
                shape += badge(Tone::Info, "public");
            }
            pairs.row("Value", shape);
        }
        if let Some(value) = value {
            let mut from = Text::from(place(&value.place));
            if !value.overridden.is_empty() {
                from += dim(format!("  wins over {}", value.overridden.join(", ")));
            }
            pairs.row("From", from);
        }
        if view.app.is_none() && variable.apps.len() > 1 {
            pairs.row("Apps", Text::join(apps(view.project, variable), ", "));
        }
        let room = width.saturating_sub(LABEL);
        pairs.row("Read by", readers(view, variable, places, room));
        pairs.row("Listed", listed(variable));
        if view.project.has_turbo {
            pairs.row("Turbo", turbo(view, variable));
        }
        if let Some(about) = &variable.about {
            pairs.row("About", dim(&about.description));
        }
        lines.extend(pairs.lines(width));
        lines
    }

    fn draw_places(
        &mut self,
        canvas: &mut Canvas<'_, '_>,
        area: Rect,
        view: &View<'_>,
        variable: &Variable,
    ) {
        let places = places(view, variable);
        let note = self.countdown();
        let inner = canvas.panel(area, &strong(&variable.name), &note, focus(true));
        let room = (usize::from(inner.width), usize::from(inner.height / 2));
        let mut lines = self.details(view, variable, PLACES.1, room);
        // The list below says it in full.
        lines.truncate(room.1);
        canvas.lines(inner, &lines);
        let used = cells(lines.len() + 1);
        let list = Rect {
            y: inner.y + used,
            height: inner.height.saturating_sub(used),
            ..inner
        };
        if places.is_empty() {
            canvas.text(list, 0, &dim("  No file has it."));
            return;
        }
        let draw = |row: usize, width: usize| {
            let line: &Line = &places[row];
            let shown = Text::from(place(&line.place));
            let room = width.saturating_sub(line.note.width() + 2);
            vec![ends(&shown.shorten_path(room), line.note.clone(), width)]
        };
        let rows = Rows {
            count: places.len(),
            height: 1,
            draw: &draw,
        };
        if let Some(selected) = &mut self.places {
            canvas.list(list, selected, ListId::Places, true, &rows);
        }
    }
}

fn seconds_left(until: Instant, now: Instant) -> u64 {
    let left = until.saturating_duration_since(now);
    left.as_secs() + u64::from(left.subsec_nanos() > 0)
}

/// The value of the app to look at, else of the first app that has one.
fn source(variable: &Variable, app: Option<usize>) -> Option<&Value> {
    match app {
        Some(app) => variable.apps.get(&app)?.value.as_ref(),
        None => variable.apps.values().find_map(|app| app.value.as_ref()),
    }
}

fn place(place: &Place) -> String {
    format!("{}:{}", place.file, place.line)
}

/// A place with what is there.
#[derive(Clone)]
struct Line {
    place: Place,
    note: Text,
}

/// Every place of a variable: the assignments that count first, then the code, then templates.
fn places(view: &View<'_>, variable: &Variable) -> Vec<Line> {
    let used = |place: &Place| {
        let apps = variable.apps.iter().filter(|(app, in_app)| {
            let value = in_app.value.as_ref();
            view.app.is_none_or(|chosen| chosen == **app)
                && value.is_some_and(|value| value.place == *place)
        });
        let labels = apps.map(|(app, _)| view.project.apps[*app].label.as_str());
        labels.collect::<Vec<&str>>().join(", ")
    };
    let mut lines: Vec<(bool, Line)> = variable
        .set_in
        .iter()
        .map(|place| {
            let apps = used(place);
            let note = if apps.is_empty() {
                dim("set, but not used here")
            } else {
                good("used by ") + apps.as_str()
            };
            let place = place.clone();
            (apps.is_empty(), Line { place, note })
        })
        .collect();
    lines.sort_by_key(|(is_unused, _)| *is_unused);
    let mut lines: Vec<Line> = lines.into_iter().map(|(_, line)| line).collect();
    lines.extend(variable.uses.iter().map(|usage| Line {
        place: usage.place.clone(),
        note: match usage.scope {
            Scope::App => dim(format!("read, {}", usage.context.as_str())),
            Scope::Script => dim("read by a script"),
            Scope::Test => dim("read by a test"),
            Scope::Ci => dim("read by CI"),
        },
    }));
    lines.extend(variable.documented_in.iter().map(|place| Line {
        place: place.clone(),
        note: dim("template"),
    }));
    lines
}

/// What a value looks like, without any part of it.
fn describe(value: &Value) -> Text {
    let shape = &value.shape;
    if shape.kind == ShapeKind::Empty {
        return warn("empty");
    }
    let mut text = dim("••••••••  ");
    match shape.mode {
        Some(KeyMode::Live) => text += badge(live(value), "live") + " ",
        Some(KeyMode::Test) => text += badge(Tone::Good, "test") + " ",
        None => {}
    }
    if let Some(provider) = &shape.provider {
        text += Text::from(provider) + " key";
    } else {
        text += kind(shape);
    }
    if let Some(host) = &shape.host {
        text += dim(format!(" at {host}"));
    }
    text += dim(format!(", {}", plural(shape.length, "character")));
    if let Some(end) = &shape.expires_at {
        text += warn(format!(", valid until {}", end.get(..10).unwrap_or(end)));
    }
    text
}

/// The tone of a live key: bad only when it must stay secret.
fn live(value: &Value) -> Tone {
    if value.is_secret {
        Tone::Bad
    } else {
        Tone::Warn
    }
}

/// The kind of a value in a word or two.
fn kind(shape: &Shape) -> &'static str {
    match shape.kind {
        ShapeKind::Url => "URL",
        ShapeKind::PostgresUrl => "Postgres URL",
        ShapeKind::MysqlUrl => "MySQL URL",
        ShapeKind::RedisUrl => "Redis URL",
        ShapeKind::MongoUrl => "MongoDB URL",
        ShapeKind::Jwt => "JWT",
        ShapeKind::PemPrivateKey => "private key",
        ShapeKind::PemCertificate => "certificate",
        ShapeKind::Json => "JSON",
        ShapeKind::Uuid => "UUID",
        ShapeKind::Boolean => "true or false",
        ShapeKind::Number => "number",
        ShapeKind::Email => "email address",
        ShapeKind::Secret => "secret",
        ShapeKind::Empty => "empty",
        ShapeKind::Base64 | ShapeKind::Hex | ShapeKind::Text => "text",
    }
}

fn missing(view: &View<'_>, variable: &Variable) -> Text {
    if let Some(needed) = &variable.needed_by {
        return bad("missing") + dim(format!("  {} stops without it", place(needed)));
    }
    if let Some(who) = variable.elsewhere {
        return Text::from("set by ") + who;
    }
    if variable.is_optional {
        return dim("not set, optional");
    }
    match view.app {
        Some(_) => dim("not set for this app"),
        None => dim("not set"),
    }
}

/// Each app with the state of its value.
fn apps(project: &Project, variable: &Variable) -> Vec<Text> {
    let apps = variable.apps.keys();
    apps.map(|app| {
        let label = Text::from(&project.apps[*app].label);
        match variable.cell(*app) {
            Cell::Set(_) | Cell::Elsewhere => label,
            Cell::Empty => label + warn(" empty"),
            Cell::Missing => label + bad(" missing"),
            Cell::Optional => label + dim(" optional"),
            Cell::Unset | Cell::None => label + dim(" not set"),
        }
    })
    .collect()
}

/// The first `count` places that read it, one per line of `width` columns.
fn readers(view: &View<'_>, variable: &Variable, count: usize, width: usize) -> Text {
    if variable.uses.is_empty() {
        if view.project.files_scanned.is_none() {
            return dim("reading the code…");
        }
        return match &variable.maybe_read_by {
            Some(package) => dim(format!(
                "no code here, but the package {package} may read it by itself"
            )),
            None if is_read_by_libraries(&variable.name) => {
                dim("no code here, but a library may read it by itself")
            }
            None => dim("nothing"),
        };
    }
    let hidden = variable.uses.len().saturating_sub(count);
    let more = if hidden > 0 {
        dim(format!("  +{hidden} more"))
    } else {
        Text::new()
    };
    let room = width.saturating_sub(more.width());
    let first = variable.uses.iter().take(count);
    let first = first.map(|usage| {
        let shown = place(&usage.place);
        let shown = if usage.scope == Scope::App {
            Text::from(shown)
        } else {
            dim(shown)
        };
        shown.shorten_path(room)
    });
    Text::join(first, "\n") + more
}

/// Which template lists it, or should.
fn listed(variable: &Variable) -> Text {
    if let Some(template) = &variable.missing_in {
        return warn("! ") + "not in " + template;
    }
    match variable.documented_in.first() {
        Some(first) => good("✓ ") + place(first),
        None => dim("in no template"),
    }
}

/// Whether turbo.json lets the apps have it.
fn turbo(view: &View<'_>, variable: &Variable) -> Text {
    let apps = variable.turbo_apps();
    let known: Vec<(usize, bool)> = apps
        .filter(|(app, _)| view.app.is_none_or(|chosen| chosen == *app))
        .collect();
    let hidden = known.iter().filter(|(_, is_listed)| !is_listed);
    let hidden: Vec<&str> = hidden
        .map(|(app, _)| view.project.apps[*app].label.as_str())
        .collect();
    if known.is_empty() && !variable.is_in_turbo {
        dim("does not need it")
    } else if hidden.is_empty() {
        good("✓ ") + "turbo.json"
    } else {
        warn("! ") + "turbo.json hides it from " + hidden.join(", ")
    }
}

/// What the table shows, for its width.
struct Columns {
    name: usize,
    /// Columns for apps when the screen is about all of them.
    apps: Vec<usize>,
    /// The apps there is no room for.
    others: Vec<usize>,
    has_turbo: bool,
    /// Room for the value and its file when the screen is about one app.
    value: usize,
    from: usize,
}

impl Columns {
    fn new(screen: &Variables, view: &View<'_>, width: usize) -> Self {
        let project = view.project;
        let names = screen.rows.iter();
        let names = names.map(|row| project.variables[row.variable].name.chars().count());
        let longest = names.max().unwrap_or(0).max(8);
        // `example` and `turbo` with their gaps.
        let fixed = if project.has_turbo { 9 + 7 } else { 9 };
        let room = width.saturating_sub(fixed);
        if view.app.is_some() {
            let name = longest.min(room / 2);
            let rest = room.saturating_sub(name + 4);
            let value = (rest / 2).min(16);
            return Self {
                name,
                apps: Vec::new(),
                others: Vec::new(),
                has_turbo: project.has_turbo,
                value,
                from: rest.saturating_sub(value),
            };
        }
        let name = longest.min(room * 3 / 5);
        let rest = room.saturating_sub(name);
        let mut apps = busiest(project);
        let mut others = Vec::new();
        if apps.len() > rest / (APP + 2) {
            others = apps.split_off(rest.saturating_sub(OTHERS + 2) / (APP + 2));
        }
        apps.sort_unstable();
        Self {
            name,
            apps,
            others,
            has_turbo: project.has_turbo,
            value: 0,
            from: 0,
        }
    }

    fn header(&self, view: &View<'_>) -> Text {
        let mut line = fill(&dim("Name"), self.name);
        if view.app.is_some() {
            line += "  ";
            line += fill(&dim("Value"), self.value);
            line += "  ";
            line += fill(&dim("From"), self.from);
        }
        for app in &self.apps {
            // The name of the only app says nothing.
            let label = match view.project.apps.as_slice() {
                [_] => "value",
                apps => &apps[*app].label,
            };
            line += "  ";
            line += fill(&dim(label), APP);
        }
        if !self.others.is_empty() {
            line += "  ";
            line += fill(&dim(format!("+{} more", self.others.len())), OTHERS);
        }
        line += dim("  example");
        if self.has_turbo {
            line += dim("  turbo");
        }
        line
    }

    fn row(&self, variable: &Variable, at: &[usize], view: &View<'_>) -> Text {
        let name = highlighted(&variable.name, at);
        let mut line = fill(&name, self.name);
        if let Some(app) = view.app {
            let value = variable.apps.get(&app).and_then(|app| app.value.as_ref());
            let (what, from) = match value {
                Some(value) => {
                    let from = place(&value.place);
                    // The app is in the title already.
                    let dir = format!("{}/", view.project.apps[app].dir);
                    let from = from.strip_prefix(&dir).unwrap_or(&from);
                    (
                        short(value, variable.secret),
                        Text::from(from).shorten_path(self.from),
                    )
                }
                None => (state(variable.cell(app)), Text::new()),
            };
            line += "  ";
            line += fill(&what, self.value);
            line += "  ";
            line += fill(&from, self.from);
        }
        for app in &self.apps {
            line += "  ";
            line += fill(&state(variable.cell(*app)), APP);
        }
        if !self.others.is_empty() {
            line += "  ";
            line += fill(&in_others(variable, &self.others), OTHERS);
        }
        let example = if variable.missing_in.is_some() {
            warn("no")
        } else if variable.documented_in.is_empty() {
            Text::new()
        } else {
            good("✓")
        };
        line += "  ";
        line += fill(&example, 7);
        if self.has_turbo {
            line += "  ";
            line += in_turbo(variable, view.app);
        }
        line
    }
}

/// How a variable is doing in the apps without a column: what is wrong first, then a value.
fn in_others(variable: &Variable, apps: &[usize]) -> Text {
    let cells = apps.iter().map(|app| variable.cell(*app));
    let ranked = cells.filter_map(|cell| match cell {
        Cell::Missing => Some((0, cell)),
        Cell::Set(_) => Some((1, cell)),
        Cell::Empty => Some((2, cell)),
        _ => None,
    });
    let worst = ranked.min_by_key(|(rank, _)| *rank);
    worst.map_or_else(Text::new, |(_, cell)| state(cell))
}

/// The apps with variables, the ones with the most first.
fn busiest(project: &Project) -> Vec<usize> {
    let mut apps: Vec<(usize, usize)> = project
        .apps
        .iter()
        .enumerate()
        .filter(|(_, app)| app.is_app || !app.files.is_empty())
        .map(|(position, _)| {
            let variables = project.variables.iter();
            let own = variables.filter(|variable| {
                let in_app = variable.apps.get(&position);
                in_app.is_some_and(|it| it.value.is_some() || it.read == Read::Own)
            });
            (own.count(), position)
        })
        .filter(|(variables, _)| *variables > 0)
        .collect();
    apps.sort_by_key(|(variables, _)| Reverse(*variables));
    apps.into_iter().map(|(_, position)| position).collect()
}

/// A value in one or two words, for the table.
fn short(value: &Value, is_secret: bool) -> Text {
    let shape = &value.shape;
    match shape.mode {
        Some(KeyMode::Live) => Text::toned(live(value), "live key"),
        Some(KeyMode::Test) => good("test key"),
        None if shape.kind == ShapeKind::Empty => warn("empty"),
        None if is_secret && matches!(shape.kind, ShapeKind::Text | ShapeKind::Hex) => {
            Text::from("secret")
        }
        None => Text::from(kind(shape)),
    }
}

/// How a variable is doing in an app, in one word.
fn state(cell: Cell<'_>) -> Text {
    match cell {
        Cell::None => Text::new(),
        Cell::Set(value) => match value.shape.mode {
            Some(KeyMode::Live) => Text::toned(live(value), "live"),
            Some(KeyMode::Test) => good("test"),
            None => good("✓"),
        },
        Cell::Empty => warn("empty"),
        Cell::Unset => dim("not set"),
        Cell::Optional => dim("optional"),
        Cell::Missing => bad("missing"),
        Cell::Elsewhere => dim("auto"),
    }
}

fn in_turbo(variable: &Variable, app: Option<usize>) -> Text {
    let apps = variable.turbo_apps();
    let states: Vec<bool> = apps
        .filter(|(position, _)| app.is_none_or(|app| app == *position))
        .map(|(_, is_listed)| is_listed)
        .collect();
    if states.is_empty() && !variable.is_in_turbo {
        Text::new()
    } else if states.iter().all(|is_listed| *is_listed) {
        good("✓")
    } else {
        warn("no")
    }
}
