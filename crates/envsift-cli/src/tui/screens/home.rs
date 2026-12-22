//! Home: the apps of the repository, how they are doing, and what needs attention.

use ratatui_core::layout::Rect;
use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent};

use super::step_for;
use crate::tui::app::{Action, View};
use crate::tui::look::{Canvas, List, ListId, Rows, ends, focus};
use crate::tui::project::{Cell, Filter, Fix, Problem, Project};
use crate::ui::{Text, Tone, accent, bad, dim, good, info, mark, plural, strong, warn};

/// Columns of the list of apps.
const APPS: u16 = 28;

/// Lines below the list of apps.
const HEALTH: u16 = 7;

/// The state of the screen.
#[derive(Debug, Default)]
pub struct Home {
    apps: List,
    problems: List,
    /// Whether the keys go to the list of apps.
    in_apps: bool,
}

/// The rows of the list of apps: everything, then each app. Only one row without several apps.
fn choices(project: &Project) -> Vec<Option<usize>> {
    let apps = project.apps.iter().enumerate();
    let apps = apps.filter(|(_, app)| app.is_app || !app.files.is_empty());
    let apps: Vec<Option<usize>> = apps.map(|(position, _)| Some(position)).collect();
    if apps.len() < 2 {
        return vec![None];
    }
    std::iter::once(None).chain(apps).collect()
}

/// The problems of the app to look at, and those of the whole repository.
fn problems<'a>(view: &View<'a>) -> Vec<&'a Problem> {
    let concerns = |problem: &&Problem| {
        view.app
            .is_none_or(|app| problem.apps.is_empty() || problem.apps.contains(&app))
    };
    view.project.problems.iter().filter(concerns).collect()
}

impl Home {
    pub fn key(&mut self, key: KeyEvent, view: &View<'_>) -> Option<Action> {
        if let Some(step) = step_for(key) {
            if !self.in_apps {
                self.problems.step(step, problems(view).len());
                return None;
            }
            let choices = choices(view.project);
            self.apps.at = position(&choices, view.app);
            self.apps.step(step, choices.len());
            self.problems = List::default();
            return Some(Action::Choose(choices[self.apps.at]));
        }
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => self.in_apps = !self.in_apps,
            KeyCode::Left | KeyCode::Char('h') => self.in_apps = true,
            KeyCode::Right | KeyCode::Char('l') => self.in_apps = false,
            KeyCode::Enter if self.in_apps => self.in_apps = false,
            KeyCode::Enter => return self.fix(view),
            KeyCode::Char('a') => return Some(Action::PickApp),
            KeyCode::Char('/') => return Some(Action::Fix(Fix::List(Filter::All))),
            KeyCode::Esc if view.app.is_some() => return Some(Action::Choose(None)),
            _ => {}
        }
        None
    }

    fn fix(&self, view: &View<'_>) -> Option<Action> {
        let problems = problems(view);
        let problem = problems.get(self.problems.at)?;
        Some(Action::Fix(problem.fix.clone()))
    }

    /// Selects what was clicked. A second click on a problem fixes it.
    pub fn click(&mut self, list: ListId, row: usize, view: &View<'_>) -> Option<Action> {
        if list == ListId::Apps {
            self.in_apps = true;
            self.problems = List::default();
            return choices(view.project).get(row).copied().map(Action::Choose);
        }
        let was_selected = !self.in_apps && self.problems.at == row;
        self.in_apps = false;
        self.problems.at = row;
        if was_selected { self.fix(view) } else { None }
    }

    /// The keys for the bottom line.
    pub fn keys(&self) -> Vec<(&'static str, &'static str)> {
        let enter = if self.in_apps { "problems" } else { "fix" };
        vec![("↵", enter), ("tab", "other box"), ("/", "search")]
    }

    /// `agents` says how the agents are doing, for the box below the apps.
    pub fn draw(
        &mut self,
        canvas: &mut Canvas<'_, '_>,
        area: Rect,
        view: &View<'_>,
        agents: &Text,
    ) {
        let left = Rect {
            width: APPS,
            ..area
        };
        let right = Rect {
            x: area.x + APPS,
            width: area.width - APPS,
            ..area
        };
        self.draw_apps(canvas, left, view, agents);
        self.draw_problems(canvas, right, view);
    }

    fn draw_apps(
        &mut self,
        canvas: &mut Canvas<'_, '_>,
        area: Rect,
        view: &View<'_>,
        agents: &Text,
    ) {
        let choices = choices(view.project);
        self.apps.at = position(&choices, view.app);
        let note = if choices.len() > 1 {
            dim((choices.len() - 1).to_string())
        } else {
            Text::new()
        };
        let inner = canvas.panel(area, &Text::from("Apps"), &note, focus(self.in_apps));
        let list = Rect {
            height: inner.height.saturating_sub(HEALTH),
            ..inner
        };
        let apps = &view.project.apps;
        let draw = |row: usize, width: usize| {
            let line = match choices[row].and_then(|app| apps.get(app)) {
                Some(app) => {
                    let name = state(view.project, choices[row]) + " " + &app.label;
                    let framework = app.framework.as_ref().map_or_else(Text::new, info);
                    // A long name matters more than the framework.
                    let room = width.saturating_sub(name.width() + 1);
                    let framework = framework.shorten(room.min(12));
                    ends(&name, framework, width)
                }
                None if choices.len() > 1 => Text::from("  All apps"),
                None => apps.first().map_or_else(Text::new, |app| {
                    let framework = app.framework.as_deref().unwrap_or("This project");
                    Text::from(framework)
                }),
            };
            vec![line]
        };
        let rows = Rows {
            count: choices.len(),
            height: 1,
            draw: &draw,
        };
        canvas.list(list, &mut self.apps, ListId::Apps, self.in_apps, &rows);
        let below = Rect {
            y: inner.y + list.height,
            height: inner.height - list.height,
            ..inner
        };
        canvas.lines(below, &health(view, agents));
    }

    fn draw_problems(&mut self, canvas: &mut Canvas<'_, '_>, area: Rect, view: &View<'_>) {
        let problems = problems(view);
        let app = view.app.and_then(|app| view.project.apps.get(app));
        let mut title = Text::from("Needs attention");
        if let Some(app) = app {
            title += " in ";
            title += strong(&app.label);
        }
        let note = if problems.is_empty() {
            Text::new()
        } else {
            dim(problems.len().to_string())
        };
        let inner = canvas.panel(area, &title, &note, focus(!self.in_apps));
        if problems.is_empty() {
            canvas.lines(inner, &nothing(view));
            return;
        }
        let is_hot = !self.in_apps;
        let selected = self.problems.at;
        let draw = |row: usize, width: usize| {
            let problem = problems[row];
            let label = problem.fix.label();
            let label = if row == selected && is_hot {
                strong(label) + accent(" ↵")
            } else {
                dim(label)
            };
            let what = mark(problem.tone()) + " " + strong(&problem.what);
            let why = dim(format!("  {}", problem.why));
            // A long path keeps its file name.
            let why = if problem.why.contains('/') {
                why.shorten_path(width)
            } else {
                why.shorten(width)
            };
            vec![ends(&what, label, width), why]
        };
        let rows = Rows {
            count: problems.len(),
            height: 2,
            draw: &draw,
        };
        canvas.list(inner, &mut self.problems, ListId::Problems, is_hot, &rows);
    }
}

/// How an app is doing: the mark of its worst problem.
fn state(project: &Project, app: Option<usize>) -> Text {
    let Some(app) = app.filter(|_| project.files_scanned.is_some()) else {
        return dim("·");
    };
    // The worst ones come first.
    let mut problems = project.problems.iter();
    let worst = problems.find(|problem| problem.apps.contains(&app));
    let tone = worst.map(Problem::tone).filter(|tone| *tone != Tone::Dim);
    mark(tone.unwrap_or(Tone::Good))
}

fn position(choices: &[Option<usize>], app: Option<usize>) -> usize {
    let mut choices = choices.iter();
    choices.position(|choice| *choice == app).unwrap_or(0)
}

/// The numbers below the list of apps.
fn health(view: &View<'_>, agents: &Text) -> Vec<Text> {
    let project = view.project;
    let is_here = |app: &usize| view.app.is_none_or(|chosen| chosen == *app);
    let variables = project.variables.iter();
    let variables = variables.filter(|it| view.app.is_none() || it.apps.keys().any(is_here));
    let (mut total, mut missing, mut set) = (0, 0, 0);
    for variable in variables {
        total += 1;
        let apps = variable.apps.keys().filter(|app| is_here(app));
        let cells: Vec<Cell<'_>> = apps.map(|app| variable.cell(*app)).collect();
        if cells.contains(&Cell::Missing) {
            missing += 1;
        } else if cells.iter().any(|cell| matches!(cell, Cell::Set(_))) {
            set += 1;
        }
    }
    let files = match view.app.and_then(|app| project.apps.get(app)) {
        Some(app) => app.files.len(),
        None => project.env_files,
    };
    let is_new = match view.app {
        Some(app) => project.is_app_new(app),
        None => project.is_new,
    };
    let state = if is_new {
        warn("not set up yet")
    } else if missing > 0 {
        bad(format!("{missing} missing"))
    } else if project.files_scanned.is_none() {
        dim("checking the code")
    } else if set > 0 {
        good("nothing missing")
    } else {
        dim("no values yet")
    };
    let row = |label: &str, value: Text| dim(format!("{label:<8}")) + value;
    vec![
        Text::new(),
        row(
            "Names",
            strong(total.to_string()) + dim(format!("  {set} set")),
        ),
        row("State", state),
        row("Files", Text::from(plural(files, "env file"))),
        row("Agents", agents.clone()),
    ]
}

/// What stands there when nothing needs attention.
fn nothing(view: &View<'_>) -> Vec<Text> {
    let project = view.project;
    if view.is_reading && project.files_scanned.is_none() {
        return vec![Text::new(), dim("Reading the code…")];
    }
    if project.env_files == 0 && project.variables.is_empty() {
        return vec![
            Text::new(),
            strong("No env variables here"),
            dim("No code mentions one, and there is no env file."),
        ];
    }
    let scanned = project.files_scanned.unwrap_or(0);
    vec![
        Text::new(),
        Text::toned(Tone::Good, "✓ ") + strong("Nothing needs attention"),
        dim(format!(
            "  Looked at {} and {}.",
            plural(scanned, "file"),
            plural(project.env_files, "env file")
        )),
    ]
}
