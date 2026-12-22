//! The state of the app and what keys, clicks and messages do to it. Nothing here touches the
//! disk, the network or the terminal: that is an [`Effect`], which the [loop](super) carries out.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use envsift_core::trace::Access;
use ratatui_core::layout::{Position, Rect};
use ratatui_core::terminal::Frame;
use ratatui_crossterm::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use zeroize::Zeroizing;

use super::look::{Canvas, Hit, ListId, Look, cells, ends};
use super::overlay::{Edit, Outcome, Overlay};
use super::project::{Fix, Project};
use super::screens::agents::{Agents, News};
use super::screens::home::Home;
use super::screens::leaks::{self, Leaks};
use super::screens::trace::{self, Trace};
use super::screens::variables::{Revealed, Variables};
use crate::broker::approvals::{self, Decision, Request};
use crate::commands::fix;
use crate::commands::trace::DEFAULT_ALLOW_FILE;
use crate::error::CliError;
use crate::ui::{self, Text, Tone, accent, bad, dim, strong, warn};

/// The smallest window with a readable layout.
const SMALLEST: (u16, u16) = (60, 16);

/// How long a message stays at the bottom.
const NOTICE: Duration = Duration::from_secs(6);

/// Pictures of the spinner and how long each one is shown.
const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const SPIN: Duration = Duration::from_millis(80);

/// The screens, in the order of their tabs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Home,
    Variables,
    Agents,
    Trace,
    Leaks,
}

impl Tab {
    pub const ALL: [Self; 5] = [
        Self::Home,
        Self::Variables,
        Self::Agents,
        Self::Trace,
        Self::Leaks,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Variables => "Variables",
            Self::Agents => "Agents",
            Self::Trace => "Trace",
            Self::Leaks => "Leaks",
        }
    }

    /// The screen a number key opens.
    fn for_key(key: char) -> Option<Self> {
        let index = key.to_digit(10)?.checked_sub(1)?;
        Self::ALL.get(usize::try_from(index).ok()?).copied()
    }
}

/// A value on its way to a file. Debug output does not show it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub Zeroizing<String>);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// Work outside of the app's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Quit,
    /// Read the repository again.
    Refresh,
    /// Read a value from a file, to show it for a moment.
    Reveal {
        file: String,
        name: String,
    },
    /// Read a value from a file, to edit it.
    Load {
        file: String,
        name: String,
    },
    /// Make a random value.
    Propose {
        name: String,
        example: Option<String>,
    },
    /// Write a value to a file.
    Save {
        file: String,
        name: String,
        value: Secret,
    },
    /// Change lines as `envsift fix` does.
    Change(Box<fix::Fix>),
    /// Open a file in the editor.
    Edit {
        file: String,
        line: usize,
    },
    /// Put text on the clipboard.
    Copy(String),
    /// Open a web page.
    Browse(String),
    /// Run an envsift command in the terminal, outside of the app. The folder is relative to the
    /// root.
    Run {
        words: Vec<String>,
        folder: String,
    },
    /// Answer the question that was on the screen.
    Answer {
        request: Box<Request>,
        decision: Decision,
    },
    /// Take back every grant of this project.
    Revoke,
    /// Keep every agent on this machine from the values.
    Pause,
    /// Let agents work again.
    Resume,
    /// See again what keeps agents from the values.
    LookAtAgents,
    /// Run a command and watch who reads which variable. The folder is relative to the root.
    Trace {
        command: String,
        folder: String,
    },
    StopTrace,
    /// Add what packages did in a folder to its allow file.
    Allow {
        accesses: Vec<Access>,
        folder: String,
    },
    /// Look for secrets on this machine.
    FindLeaks,
    /// Go into the background, like Ctrl-Z.
    Suspend,
}

/// What a screen wants after a key.
#[derive(Clone)]
pub enum Action {
    Effect(Effect),
    /// Go to a screen.
    Open(Tab),
    /// Do something about a problem.
    Fix(Fix),
    /// Look at one app, or at all of them.
    Choose(Option<usize>),
    /// Ask which app to look at.
    PickApp,
    /// Ask for a value.
    Set {
        name: String,
        app: Option<usize>,
    },
    /// Ask to save a random value.
    Generate {
        name: String,
        app: Option<usize>,
    },
    /// Ask who gets an env file.
    Send {
        file: String,
    },
    /// Ask which command to trace.
    AskCommand,
    /// Trace a command.
    Trace {
        command: String,
        folder: String,
    },
    /// Run an envsift command.
    Run(&'static [&'static str]),
    /// Say something at the bottom.
    Notice(&'static str),
}

/// Something that happened outside of the app.
pub enum Msg {
    /// A repository was read, or more of it.
    Project(Arc<Project>),
    /// The reading ended.
    Read(Result<(), CliError>),
    /// The branch that is checked out.
    Branch(Option<String>),
    /// Files changed on disk, and the repository is read again.
    Reading,
    Revealed(Revealed),
    /// The value to start editing with.
    Loaded {
        name: String,
        value: Zeroizing<String>,
    },
    /// A random value.
    Proposed {
        name: String,
        value: Zeroizing<String>,
    },
    /// An effect ended. The message is for the bottom line, and `true` reads the files again.
    Done(Result<(String, bool), CliError>),
    /// From the agents' queue and log.
    News(News),
    /// From the command that is traced.
    Trace(trace::News),
    Leaks(leaks::News),
}

/// What the screens look at.
#[derive(Clone, Copy)]
pub struct View<'a> {
    pub project: &'a Project,
    /// The app to look at. `None` means all of them.
    pub app: Option<usize>,
    /// Whether the code is still being read.
    pub is_reading: bool,
}

struct Notice {
    text: Text,
    /// Whether the next key takes it away. News about something that was done stays for its time.
    is_hint: bool,
    until: Option<Instant>,
}

/// The whole app.
pub struct App {
    pub look: Look,
    /// Name of the repository.
    name: String,
    branch: Option<String>,
    pub tab: Tab,
    project: Arc<Project>,
    /// Whether anything was read yet.
    has_project: bool,
    /// The app to look at. `None` means all of them.
    focus: Option<usize>,
    is_reading: bool,
    home: Home,
    pub variables: Variables,
    pub agents: Agents,
    trace: Trace,
    leaks: Leaks,
    pub overlay: Option<Overlay>,
    notice: Option<Notice>,
    /// Whether the terminal has the keyboard. Terminals that do not say count as focused.
    pub is_focused: bool,
    hits: Vec<(Rect, Hit)>,
    started: Instant,
    now: Instant,
}

impl App {
    /// The app before anything was read. `name` is the name of the folder.
    pub fn new(look: Look, name: String, now: Instant) -> Self {
        Self {
            look,
            name,
            branch: None,
            tab: Tab::Home,
            project: Arc::default(),
            has_project: false,
            focus: None,
            is_reading: true,
            home: Home::default(),
            variables: Variables::default(),
            agents: Agents::default(),
            trace: Trace::default(),
            leaks: Leaks::default(),
            overlay: None,
            notice: None,
            is_focused: true,
            hits: Vec::new(),
            started: now,
            now,
        }
    }

    /// Hides every value on the screen.
    pub fn hide(&mut self) {
        self.variables.hide();
        if let Some(Overlay::Edit(edit)) = &mut self.overlay {
            edit.hide();
        }
    }

    /// Whether something moves, so that the screen has to be drawn again soon.
    pub fn is_moving(&self) -> bool {
        self.is_reading
    }

    /// Lets time pass. Returns whether something on the screen changed.
    pub fn tick(&mut self, now: Instant) -> bool {
        self.now = now;
        let notice = self.notice.as_ref().and_then(|notice| notice.until);
        let is_over = notice.is_some_and(|until| now >= until);
        if is_over {
            self.notice = None;
        }
        let is_later = self.trace.tick(now);
        self.variables.tick(now) || is_over || is_later
    }

    /// The title of the window.
    pub fn title(&self) -> String {
        match self.agents.waiting() {
            0 => format!("envsift: {}", self.name),
            count => format!("({count}) envsift: {} waiting", self.name),
        }
    }

    /// Handles something the terminal sent.
    pub fn handle(&mut self, event: Event, now: Instant) -> Option<Effect> {
        self.now = now;
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            Event::Mouse(mouse) => self.mouse(mouse),
            Event::Paste(text) => {
                let text = Zeroizing::new(text);
                match &mut self.overlay {
                    Some(overlay) => overlay.paste(&text),
                    // Pasted text is never an answer or a command.
                    None if self.tab == Tab::Variables => self.variables.paste(&text),
                    None => {}
                }
                self.refresh_list();
                None
            }
            Event::FocusLost => {
                self.is_focused = false;
                // Nobody is looking, or somebody else is.
                self.hide();
                None
            }
            Event::FocusGained => {
                self.is_focused = true;
                self.agents.look_again();
                // They can be paused or allowed something in another window.
                Some(Effect::LookAtAgents)
            }
            Event::Key(_) | Event::Resize(..) => None,
        }
    }

    /// Handles something that happened elsewhere.
    pub fn receive(&mut self, msg: Msg, now: Instant) -> Option<Effect> {
        self.now = now;
        match msg {
            Msg::Project(project) => {
                self.take_project(project);
                None
            }
            Msg::Read(result) => {
                self.is_reading = false;
                if let Err(error) = result {
                    self.fail(&error);
                }
                None
            }
            Msg::Branch(branch) => {
                self.branch = branch;
                None
            }
            Msg::Reading => {
                self.is_reading = true;
                // Env files changed. The first time this is not known yet.
                self.has_project.then_some(Effect::LookAtAgents)
            }
            Msg::Revealed(revealed) => {
                // The terminal may have lost the keyboard in the meantime.
                if self.is_focused && self.tab == Tab::Variables {
                    self.variables.reveal(revealed, now);
                }
                None
            }
            Msg::Loaded { name, value } => {
                self.with_edit(&name, |edit| edit.start_with(value));
                None
            }
            Msg::Proposed { name, value } => {
                self.with_edit(&name, |edit| edit.propose(value));
                None
            }
            Msg::Done(Ok((text, changed))) => {
                self.say(Tone::Good, &text);
                if changed { self.refresh() } else { None }
            }
            Msg::Done(Err(error)) => {
                self.fail(&error);
                None
            }
            Msg::News(news) => {
                let is_run = matches!(&news, News::Event(event)
                    if matches!(**event, approvals::Event::Logged(_)));
                self.agents.receive(news);
                // What protects the values also says how many commands ran.
                is_run.then_some(Effect::LookAtAgents)
            }
            Msg::Trace(news) => {
                if matches!(news, trace::News::Allowed) {
                    self.say(Tone::Good, &format!("Saved in `{DEFAULT_ALLOW_FILE}`"));
                }
                if let Some(error) = self.trace.receive(news, now) {
                    self.fail(&error);
                }
                None
            }
            Msg::Leaks(news) => {
                if let Some(error) = self.leaks.receive(news) {
                    self.fail(&error);
                }
                None
            }
        }
    }

    fn with_edit(&mut self, name: &str, change: impl FnOnce(&mut Edit)) {
        if let Some(Overlay::Edit(edit)) = &mut self.overlay {
            if edit.name() == name {
                change(edit);
            }
        }
    }

    fn take_project(&mut self, project: Arc<Project>) {
        // Positions change when an app comes or goes, folders do not.
        self.focus = if self.has_project {
            self.focus.and_then(|app| {
                let dir = &self.project.apps[app].dir;
                project.apps.iter().position(|it| it.dir == *dir)
            })
        } else {
            project.here.filter(|_| project.apps.len() > 1)
        };
        self.agents.root.clone_from(&project.root);
        self.project = project;
        self.has_project = true;
        self.refresh_list();
    }

    /// What the screens look at. The project is passed in, so that the screen can change
    /// meanwhile.
    fn view<'a>(&self, project: &'a Project) -> View<'a> {
        View {
            project,
            app: self.focus,
            is_reading: self.is_reading,
        }
    }

    /// Puts the list of variables in line with the project, the app and the search.
    fn refresh_list(&mut self) {
        let project = Arc::clone(&self.project);
        let view = self.view(&project);
        self.variables.refresh(&view);
    }

    fn refresh(&mut self) -> Option<Effect> {
        self.is_reading = true;
        Some(Effect::Refresh)
    }

    /// Shows a message at the bottom for a while.
    pub fn say(&mut self, tone: Tone, text: &str) {
        self.notice = Some(Notice {
            text: ui::mark(tone) + " " + ui::marked(text),
            is_hint: tone == Tone::Dim,
            until: Some(self.now + NOTICE),
        });
    }

    /// Shows an error at the bottom until the next key.
    fn fail(&mut self, error: &CliError) {
        let advice = error.advice();
        let mut text = bad("✗ ") + ui::marked(&error.message());
        for part in [advice.why, advice.next].into_iter().flatten() {
            text += dim("  ") + ui::marked(&part);
        }
        self.notice = Some(Notice {
            text,
            is_hint: true,
            until: None,
        });
    }

    fn key(&mut self, key: KeyEvent) -> Option<Effect> {
        if self.notice.as_ref().is_some_and(|it| it.is_hint) {
            self.notice = None;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if control => return Some(Effect::Quit),
            KeyCode::Char('z') if control => return Some(Effect::Suspend),
            _ => {}
        }
        if let Some(overlay) = self.overlay.take() {
            return self.overlay_key(overlay, key);
        }
        if control && matches!(key.code, KeyCode::Char('k' | 'p')) {
            return self.open_palette();
        }
        if !self.is_typing() {
            let tab = match key.code {
                KeyCode::Char(c) => Tab::for_key(c),
                _ => None,
            };
            if let Some(tab) = tab {
                self.open_tab(tab);
                return None;
            }
            match key.code {
                KeyCode::Char('q') => return Some(Effect::Quit),
                KeyCode::Char('?') => {
                    self.variables.hide();
                    self.overlay = Some(Overlay::help());
                    return None;
                }
                KeyCode::Char(':') => return self.open_palette(),
                KeyCode::Char('R') | KeyCode::F(5) => return self.refresh(),
                _ => {}
            }
        }
        let action = self.screen_key(key);
        action.and_then(|action| self.act(action))
    }

    fn is_typing(&self) -> bool {
        match self.tab {
            Tab::Variables => self.variables.is_typing(),
            Tab::Trace => self.trace.is_typing(),
            Tab::Home | Tab::Agents | Tab::Leaks => false,
        }
    }

    fn screen_key(&mut self, key: KeyEvent) -> Option<Action> {
        let project = Arc::clone(&self.project);
        let view = self.view(&project);
        match self.tab {
            Tab::Home => self.home.key(key, &view),
            Tab::Variables => self.variables.key(key, &view),
            Tab::Agents => self.agents.key(key, self.now, self.is_focused),
            Tab::Trace => self.trace.key(key),
            Tab::Leaks => self.leaks.key(key),
        }
    }

    fn open_tab(&mut self, tab: Tab) {
        if tab != self.tab {
            self.variables.hide();
            self.agents.look_again();
        }
        self.tab = tab;
    }

    fn open_palette(&mut self) -> Option<Effect> {
        self.variables.hide();
        self.overlay = Some(Overlay::palette(&self.project));
        None
    }

    fn overlay_key(&mut self, mut overlay: Overlay, key: KeyEvent) -> Option<Effect> {
        // The box may have covered a question.
        self.agents.look_again();
        match overlay.key(key) {
            Outcome::Stay => {
                self.overlay = Some(overlay);
                None
            }
            Outcome::Ask(effect) => {
                self.overlay = Some(overlay);
                Some(effect)
            }
            Outcome::Close => None,
            Outcome::Done(effect) => Some(effect),
            Outcome::Act(action) => self.act(action),
        }
    }

    fn act(&mut self, action: Action) -> Option<Effect> {
        match action {
            Action::Effect(Effect::Refresh) => self.refresh(),
            Action::Effect(effect) => Some(effect),
            Action::Open(tab) => {
                self.open_tab(tab);
                None
            }
            Action::Fix(fix) => self.fix(fix),
            Action::Choose(app) => {
                self.focus = app;
                if self.tab == Tab::Home {
                    self.variables.start_over();
                }
                self.refresh_list();
                None
            }
            Action::PickApp => {
                let apps = self.project.apps.iter().filter(|app| app.is_listed());
                if apps.count() < 2 {
                    self.say(Tone::Dim, "There is only one app here.");
                } else {
                    self.overlay = Some(Overlay::apps(&self.project));
                }
                None
            }
            Action::Set { name, app } => self.edit(name, app, false),
            Action::Generate { name, app } => self.edit(name, app, true),
            Action::Run(words) => Some(self.run(words)),
            Action::Send { file } => {
                self.overlay = Some(Overlay::send(file));
                None
            }
            Action::AskCommand if self.trace.is_running() => {
                self.open_tab(Tab::Trace);
                self.say(Tone::Dim, "One command at a time: `s` stops this one.");
                None
            }
            Action::AskCommand => {
                let app = self.focus.and_then(|app| self.project.apps.get(app));
                let folder = app.map(|app| app.dir.clone()).unwrap_or_default();
                let last = self.trace.command();
                self.overlay = Some(Overlay::command(last, folder));
                None
            }
            Action::Trace { command, folder } => {
                self.open_tab(Tab::Trace);
                self.trace.start(command.clone(), folder.clone(), self.now);
                Some(Effect::Trace { command, folder })
            }
            Action::Notice(text) => {
                self.say(Tone::Dim, text);
                None
            }
        }
    }

    fn fix(&mut self, fix: Fix) -> Option<Effect> {
        match fix {
            Fix::Set { name, app } => self.edit(name, app, false),
            Fix::Generate { name, app } => self.edit(name, app, true),
            Fix::Look { name } => {
                self.open_tab(Tab::Variables);
                self.variables.show(&name);
                self.refresh_list();
                None
            }
            Fix::List(filter) => {
                self.open_tab(Tab::Variables);
                self.variables.filter(filter);
                self.refresh_list();
                None
            }
            Fix::Edit(place) => Some(Effect::Edit {
                file: place.file,
                line: place.line,
            }),
            Fix::Change(change) => {
                self.overlay = Some(Overlay::change(change));
                None
            }
            Fix::Run(words) => Some(self.run(words)),
            Fix::SetUp { app } => {
                let app = app.and_then(|app| self.project.apps.get(app));
                Some(Effect::Run {
                    words: vec!["setup".to_owned()],
                    folder: app.map(|app| app.dir.clone()).unwrap_or_default(),
                })
            }
        }
    }

    /// `setup` is about one app; the other commands look at the whole repository.
    fn run(&self, words: &[&str]) -> Effect {
        let app = self.focus.filter(|_| words.first() == Some(&"setup"));
        let app = app.and_then(|app| self.project.apps.get(app));
        Effect::Run {
            words: words.iter().map(|word| (*word).to_owned()).collect(),
            folder: app.map(|app| app.dir.clone()).unwrap_or_default(),
        }
    }

    /// Opens the editor for one value: the current one, an empty line or a random value.
    fn edit(&mut self, name: String, app: Option<usize>, random: bool) -> Option<Effect> {
        let edit = Edit::new(&self.project, name, app.or(self.focus));
        let effect = if random {
            edit.wants_random()
        } else {
            edit.wants_value()
        };
        self.variables.hide();
        self.overlay = Some(Overlay::Edit(edit));
        effect
    }

    fn mouse(&mut self, mouse: MouseEvent) -> Option<Effect> {
        // The wheel moves what the arrow keys move.
        let code = match mouse.kind {
            MouseEventKind::ScrollUp => KeyCode::Up,
            MouseEventKind::ScrollDown => KeyCode::Down,
            MouseEventKind::Down(MouseButton::Left) => return self.click(mouse),
            _ => return None,
        };
        self.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn click(&mut self, mouse: MouseEvent) -> Option<Effect> {
        let at = Position::new(mouse.column, mouse.row);
        let mut hits = self.hits.iter().rev();
        let (_, hit) = *hits.find(|(area, _)| area.contains(at))?;
        match (hit, &mut self.overlay) {
            (
                Hit::Row {
                    list: ListId::Picker,
                    row,
                },
                Some(overlay),
            ) => {
                if overlay.select(row) {
                    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
                    return self.key(enter);
                }
                None
            }
            // What lies under an overlay cannot be reached.
            (_, Some(_)) => None,
            (Hit::Tab(index), None) => {
                self.open_tab(Tab::ALL[index.min(Tab::ALL.len() - 1)]);
                None
            }
            (Hit::Row { list, row }, None) => {
                let project = Arc::clone(&self.project);
                let view = self.view(&project);
                let action = match self.tab {
                    Tab::Home => self.home.click(list, row, &view),
                    Tab::Variables => self.variables.click(list, row, &view),
                    Tab::Agents => {
                        self.agents.click(row);
                        None
                    }
                    Tab::Trace => self.trace.click(row),
                    Tab::Leaks => self.leaks.click(list, row),
                };
                action.and_then(|action| self.act(action))
            }
        }
    }

    /// Draws everything.
    pub fn draw(&mut self, frame: &mut Frame<'_>) {
        let area = frame.area();
        let mut canvas = Canvas::new(frame, self.look);
        if area.width < SMALLEST.0 || area.height < SMALLEST.1 {
            let (width, height) = SMALLEST;
            let text = warn(format!("envsift needs a window of {width} × {height}"));
            for (row, line) in text.wrap(usize::from(area.width)).iter().enumerate() {
                canvas.text(area, area.height / 2 + cells(row), line);
            }
            canvas.finish();
            return;
        }
        let [top, body, bottom] = split_screen(area);
        self.draw_tabs(&mut canvas, top);
        let project = Arc::clone(&self.project);
        let view = self.view(&project);
        match self.tab {
            Tab::Home => {
                let others = [
                    ("Agents", self.agents.summary()),
                    ("Leaks", self.leaks.summary()),
                ];
                self.home.draw(&mut canvas, body, &view, &others);
            }
            Tab::Variables => self.variables.draw(&mut canvas, body, &view),
            Tab::Agents => self
                .agents
                .draw(&mut canvas, body, self.now, self.is_focused),
            Tab::Trace => self.trace.draw(&mut canvas, body),
            Tab::Leaks => self.leaks.draw(&mut canvas, body),
        }
        if self.overlay.is_some() {
            canvas.fade();
            self.agents.look_again();
        }
        self.draw_bottom(&mut canvas, bottom);
        if let Some(overlay) = &mut self.overlay {
            overlay.draw(&mut canvas);
        }
        canvas.finish();
        self.hits = canvas.hits;
    }

    fn draw_tabs(&self, canvas: &mut Canvas<'_, '_>, area: Rect) {
        let mut x = area.x;
        let logo = ui::badge(Tone::Accent, "envsift");
        canvas.text(area, 0, &logo);
        x += cells(logo.width() + 1);
        for (index, tab) in Tab::ALL.into_iter().enumerate() {
            let number = (index + 1).to_string();
            let mut label = if tab == self.tab {
                accent(number) + " " + strong(tab.title())
            } else {
                dim(number + " " + tab.title())
            };
            if tab == Tab::Agents && self.agents.waiting() > 0 {
                label += " ";
                label += ui::badge(Tone::Warn, self.agents.waiting().to_string());
            }
            if tab == Tab::Trace && self.trace.is_running() {
                label += accent(" ●");
            }
            let width = cells(label.width() + 2);
            let place = Rect {
                x,
                width: width.min(area.right().saturating_sub(x)),
                ..area
            };
            let text = Rect {
                x: place.x + 1,
                width: place.width.saturating_sub(1),
                ..place
            };
            canvas.text(text, 0, &label);
            if tab == self.tab {
                canvas.mark_tab(place);
            }
            canvas.hits.push((place, Hit::Tab(index)));
            x = place.right();
        }
        let mut right = Text::new();
        if self.is_reading {
            let elapsed = self.now.saturating_duration_since(self.started).as_millis();
            let picture = usize::try_from(elapsed / SPIN.as_millis()).unwrap_or(0);
            right += accent(SPINNER[picture % SPINNER.len()]) + dim(" reading  ");
        }
        right += strong(&self.name);
        if let Some(branch) = &self.branch {
            right += dim(format!("  {branch}"));
        }
        let room = Rect {
            x: x + 1,
            width: area.right().saturating_sub(x + 1),
            ..area
        };
        canvas.text_right(room, 0, &right.shorten(usize::from(room.width)));
    }

    /// The bottom line: a message, a question that waits, or the keys.
    fn draw_bottom(&self, canvas: &mut Canvas<'_, '_>, area: Rect) {
        let width = usize::from(area.width);
        let waiting = self.agents.waiting();
        if let Some(notice) = &self.notice {
            // A long one goes over the lines above.
            let lines = notice.text.wrap(width);
            let height = cells(lines.len()).min(area.bottom());
            let area = Rect {
                y: area.bottom() - height,
                height,
                ..area
            };
            canvas.clear(area);
            canvas.lines(area, &lines);
        } else if waiting > 0 && self.tab != Tab::Agents {
            let who = self.agents.first_caller().unwrap_or("An agent").to_owned();
            let line = ui::badge(Tone::Warn, "waiting") + " " + strong(who) + " needs your answer";
            let key = if self.overlay.is_none() {
                accent("3") + " look"
            } else {
                Text::new()
            };
            canvas.text(area, 0, &ends(&line, key, width));
        } else if let Some(overlay) = &self.overlay {
            canvas.text(area, 0, &key_line(&overlay.keys(), &[], width));
        } else {
            let view = self.view(&self.project);
            let keys = match self.tab {
                Tab::Home => self.home.keys(&view),
                Tab::Variables => self.variables.keys(&view),
                Tab::Agents => self.agents.keys(),
                Tab::Trace => self.trace.keys(),
                Tab::Leaks => self.leaks.keys(),
            };
            // While somebody types, these are letters.
            let always = if self.is_typing() { &[] } else { ALWAYS };
            canvas.text(area, 0, &key_line(&keys, always, width));
        }
    }
}

/// Keys that work on every screen.
const ALWAYS: &[(&str, &str)] = &[(":", "more"), ("?", "help"), ("q", "quit")];

/// The keys with what they do, as many as fit, and those in `always`.
fn key_line(keys: &[(&str, &str)], always: &[(&str, &str)], width: usize) -> Text {
    let key = |(key, what): &(&str, &str)| strong(key) + " " + dim(what);
    let end = Text::join(always.iter().map(key), "   ");
    let mut line = Text::new();
    for one in keys {
        let next = key(one);
        if line.width() + next.width() + 3 + end.width() > width {
            break;
        }
        line += next;
        line += "   ";
    }
    line + end
}

fn split_screen(area: Rect) -> [Rect; 3] {
    let row = |y: u16| Rect {
        y,
        height: 1,
        ..area
    };
    let body = Rect {
        y: area.y + 1,
        height: area.height - 2,
        ..area
    };
    [row(area.y), body, row(area.bottom() - 1)]
}
