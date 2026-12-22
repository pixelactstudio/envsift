//! Drives the app without a terminal: keys in, effects and pictures of the screen out.

use std::sync::Arc;
use std::time::{Duration, Instant};

use envsift_core::report::Score;
use envsift_core::rules::Severity;
use envsift_core::time::{iso_from_unix, now_unix};
use envsift_core::trace::{Access, CallerKind, LoadSummary, ReadSummary, Runtime, TraceSummary};
use ratatui_core::backend::TestBackend;
use ratatui_core::buffer::Cell;
use ratatui_core::terminal::Terminal;
use ratatui_crossterm::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use serde_json::json;
use zeroize::Zeroizing;

use super::app::{App, Effect, Msg, Secret, Tab};
use super::look::Look;
use super::project::{Project, tests::read_files, tests::sample};
use super::screens::agents::News;
use super::screens::variables::Revealed;
use super::screens::{leaks, trace};
use crate::broker::agreed::Destination;
use crate::broker::approvals::{self, Decision, Request};
use crate::broker::audit::{Approval, Entry, KeyUse, Outcome};
use crate::broker::policy::Allow;
use crate::broker::status::{Agent, Environment, Gap, Lock, Runs, Status};
use crate::commands::trace::TraceData;
use crate::error::CliError;
use crate::ops::ai::{How, Seen, Tool};
use crate::ops::exposed::{AiSummary, Exposed, Exposure, Location, Skipped, Source};
use crate::ui::Theme;

/// The app with a clock that tests move.
struct Driver {
    app: App,
    now: Instant,
    size: (u16, u16),
}

impl Driver {
    /// The app right after it opened.
    fn opened(theme: Theme) -> Self {
        let now = Instant::now();
        Self {
            app: App::new(Look::new(theme), "shop".to_owned(), now),
            now,
            size: (80, 24),
        }
    }

    /// The app after it read a repository.
    fn with(project: &Arc<Project>, theme: Theme) -> Self {
        let mut driver = Self::opened(theme);
        driver.receive(Msg::Project(Arc::clone(project)));
        driver.receive(Msg::Branch(Some("main".to_owned())));
        driver.receive(Msg::Read(Ok(())));
        driver
    }

    fn receive(&mut self, msg: Msg) -> Option<Effect> {
        self.app.receive(msg, self.now)
    }

    fn event(&mut self, event: Event) -> Option<Effect> {
        self.app.handle(event, self.now)
    }

    fn press(&mut self, code: KeyCode) -> Option<Effect> {
        self.event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
    }

    fn control(&mut self, key: char) -> Option<Effect> {
        let key = KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL);
        self.event(Event::Key(key))
    }

    /// Types text. Returns the effect of the last key.
    fn keys(&mut self, text: &str) -> Option<Effect> {
        let mut effect = None;
        for key in text.chars() {
            effect = self.press(KeyCode::Char(key));
        }
        effect
    }

    fn wait(&mut self, time: Duration) -> bool {
        self.now += time;
        self.app.tick(self.now)
    }

    /// The screen as text.
    fn screen(&mut self) -> String {
        let backend = TestBackend::new(self.size.0, self.size.1);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| self.app.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let width = usize::from(self.size.0);
        let rows = buffer.content().chunks(width).map(|row| {
            let row: String = row.iter().map(Cell::symbol).collect();
            row.trim_end().to_owned()
        });
        rows.collect::<Vec<String>>().join("\n")
    }
}

fn shop() -> Arc<Project> {
    let (_dir, mut project) = sample();
    project.root = "/work/shop".into();
    Arc::new(project)
}

fn driver() -> Driver {
    Driver::with(&shop(), Theme::plain())
}

fn seconds_ago(seconds: i64) -> String {
    iso_from_unix(now_unix() - seconds)
}

/// What the command in a question gets.
const NAMES: [&str; 12] = [
    "AUTH_SECRET",
    "DATABASE_URL",
    "DIRECT_DATABASE_URL",
    "LOG_LEVEL",
    "NEXT_PUBLIC_API_URL",
    "NEXT_PUBLIC_POSTHOG_KEY",
    "OPENAI_API_KEY",
    "REDIS_URL",
    "RESEND_API_KEY",
    "SENTRY_DSN",
    "STRIPE_SECRET_KEY",
    "STRIPE_WEBHOOK_SECRET",
];

fn request(id: &str, command: &str) -> Request {
    serde_json::from_value(json!({
        "id": id,
        "askedAt": seconds_ago(130),
        "expiresAt": iso_from_unix(now_unix() + 700),
        "project": "/work/shop",
        "folder": "/work/shop/apps/web",
        "via": "exec",
        "caller": "Claude Code",
        "env": "production",
        "command": command,
        "variables": 12,
        "names": NAMES,
        "liveKeys": ["STRIPE_SECRET_KEY"],
        "grants": ["production"],
        "fingerprint": "f",
    }))
    .unwrap()
}

fn happened(event: approvals::Event) -> Msg {
    Msg::News(News::Event(Box::new(event)))
}

fn asked(id: &str, command: &str) -> Msg {
    happened(approvals::Event::Asked(request(id, command)))
}

fn entry(command: &str, seconds: i64, outcome: Outcome, exit_code: Option<u8>) -> Entry {
    Entry {
        time: seconds_ago(seconds),
        via: "exec".into(),
        project: "/work/shop".into(),
        env: "development".into(),
        variables: vec!["DATABASE_URL".into(), "STRIPE_SECRET_KEY".into()],
        fake: Vec::new(),
        command: command.split(' ').next().unwrap_or_default().into(),
        command_line: command.into(),
        caller: Some("Claude Code".into()),
        locked: false,
        outcome,
        approval: exit_code.map(|_| Approval::Policy),
        exit_code,
        hidden: usize::from(exit_code == Some(0)) * 2,
        uses: Vec::new(),
    }
}

fn log() -> Msg {
    Msg::News(News::Log(vec![
        entry("cat .env", 7300, Outcome::Denied, None),
        entry("npm run build", 700, Outcome::Ran, Some(1)),
        entry("npm test", 130, Outcome::Ran, Some(0)),
    ]))
}

/// A run in which one package did something that nobody allowed.
fn traced() -> Box<TraceData> {
    let read = |variable: &str, by: &str, file: &str, count| ReadSummary {
        variable: variable.into(),
        by: by.into(),
        caller: CallerKind::of(by, Runtime::Node),
        runtime: Runtime::Node,
        count,
        file: Some(file.into()),
        line: Some(8),
    };
    let listing = Access {
        package: "left-pad".into(),
        runtime: Runtime::Node,
        variable: None,
        env_file: None,
        program: None,
        unexpected: true,
        count: 1,
        file: Some("node_modules/left-pad/index.js".into()),
        line: Some(3),
        version: Some("1.3.0".into()),
    };
    let summary = TraceSummary {
        hooked: 1,
        loads: vec![LoadSummary {
            file: ".env.local".into(),
            loader: "dotenv".into(),
            runtime: Runtime::Node,
            variables: 2,
            overrides: Vec::new(),
            count: 1,
        }],
        reads: vec![
            read("DATABASE_URL", "app", "src/env.ts", 1),
            read("DATABASE_URL", "pg", "node_modules/pg/lib/defaults.js", 3),
            read("NODE_DEBUG", "node", "node:util", 1),
            read("STRIPE_SECRET_KEY", "app", "src/pay.ts", 1),
        ],
        accesses: vec![listing.clone()],
        ..TraceSummary::default()
    };
    Box::new(TraceData {
        trace_file: String::new(),
        exit_code: 0,
        needs_review: vec![listing],
        check: None,
        saved: None,
        allow_file: None,
        traced: true,
        stopped_after_seconds: None,
        summary,
    })
}

/// One secret that an AI got, and a worse one that it did not.
fn exposed() -> Box<Exposed> {
    let place = |source, path: &str, seen| Location {
        source,
        path: path.into(),
        line: Some(12),
        seen,
    };
    let chat = Seen {
        tool: Tool::ClaudeCode,
        project: Some("/work/shop".into()),
        date: Some("2026-11-03".into()),
        how: How::AgentRead,
        file: Some("/work/shop/.env".into()),
    };
    let github = Exposure {
        fingerprint: "a".into(),
        id: None,
        label: "GitHub personal access token".into(),
        provider: Some("GitHub".into()),
        severity: Severity::Critical,
        masked: "ghp_••••7Kd".into(),
        revoke_url: None,
        locations: vec![place(Source::ShellHistory, "~/.zsh_history", None)],
        fixes: Vec::new(),
        in_use: Vec::new(),
        action: "Rotate it, then delete the line from your shell history.".into(),
        ignored_on: None,
    };
    let stripe = Exposure {
        fingerprint: "b".into(),
        label: "Stripe live secret key".into(),
        provider: Some("Stripe".into()),
        severity: Severity::High,
        masked: "sk_l••••9F2".into(),
        revoke_url: Some("https://dashboard.stripe.com/apikeys".into()),
        locations: vec![
            place(
                Source::AiChat,
                "~/.claude/projects/shop/1.jsonl",
                Some(chat),
            ),
            place(Source::EnvFile, "~/code/shop/.env", None),
        ],
        in_use: vec!["STRIPE_SECRET_KEY in ~/code/shop/.env".into()],
        action: "Rotate it, then delete the chat: the model provider has received it.".into(),
        ..github.clone()
    };
    let resend = Exposure {
        fingerprint: "c".into(),
        label: "Resend API key".into(),
        provider: Some("Resend".into()),
        masked: "re_4••••Qz1".into(),
        locations: vec![place(Source::EnvFile, "~/code/shop/.env", None)],
        in_use: vec!["RESEND_API_KEY in ~/code/shop/.env".into()],
        action: "Delete stale copies and keep one .env per project.".into(),
        ..github.clone()
    };
    Box::new(Exposed {
        score: Score::from_value(40),
        exposures: vec![resend, github, stripe],
        files: 1200,
        roots: Vec::new(),
        ai: AiSummary::default(),
        fakes: 0,
        ignored: 0,
        skipped: Skipped::default(),
        skipped_paths: Vec::new(),
    })
}

/// A project whose agents are neither set up nor in a lock.
fn status() -> Box<Status> {
    let gap = |what: &str, command: &str| Gap {
        what: what.into(),
        command: command.into(),
    };
    let init = "envsift agent init";
    let environment = |name: &str, allow| Environment {
        name: name.into(),
        allow,
        because: Vec::new(),
        granted_until: None,
    };
    Box::new(Status {
        project: "/work/shop".into(),
        lock: Lock {
            available: true,
            ..Lock::default()
        },
        secret_files: vec!["apps/web/.env.local".into(), "apps/api/.env".into()],
        agents: vec![Agent {
            name: "Claude Code".into(),
            program: "claude".into(),
            found: true,
            gaps: vec![gap("was not told to use EnvSift", init)],
        }],
        environments: vec![
            environment("development", Allow::Auto),
            environment("production", Allow::Grant),
        ],
        fake: vec!["STRIPE_SECRET_KEY".into()],
        real: vec!["SESSION_SECRET".into()],
        runs: Runs {
            total: 4,
            locked: 1,
        },
        gaps: vec![
            gap(
                "an agent without a lock can open 2 env files with secrets",
                "envsift agent run -- claude",
            ),
            gap("not set up yet: Claude Code", init),
        ],
        ..Status::default()
    })
}

/// Opens each screen and overlay and hands it to `check`.
fn every_picture(project: &Arc<Project>, theme: Theme, check: &mut dyn FnMut(&str, &mut Driver)) {
    let mut driver = Driver::with(project, theme);
    driver.receive(log());
    check("home", &mut driver);
    for _ in 0..3 {
        driver.press(KeyCode::Down);
    }
    driver.press(KeyCode::Enter);
    check("change", &mut driver);
    driver.press(KeyCode::Esc);
    driver.keys("2");
    check("variables", &mut driver);
    driver.keys("/strkey");
    check("search", &mut driver);
    driver.press(KeyCode::Enter);
    driver.press(KeyCode::Enter);
    check("places", &mut driver);
    driver.press(KeyCode::Esc);
    driver.keys("e");
    check("edit", &mut driver);
    driver.press(KeyCode::Esc);
    driver.keys("s");
    check("send", &mut driver);
    driver.press(KeyCode::Esc);
    driver.press(KeyCode::Esc);
    driver.keys("a");
    check("apps", &mut driver);
    driver.press(KeyCode::Down);
    driver.press(KeyCode::Down);
    driver.press(KeyCode::Enter);
    check("one-app", &mut driver);
    driver.keys(":");
    check("palette", &mut driver);
    driver.press(KeyCode::Esc);
    driver.keys("?");
    check("help", &mut driver);
    driver.press(KeyCode::Esc);
    driver.receive(asked("k3f9a", "node scripts/refund.js --dry-run"));
    check("waiting", &mut driver);
    driver.keys("3");
    check("question", &mut driver);
    driver.receive(happened(approvals::Event::Closed("k3f9a".into())));
    driver.receive(Msg::News(News::Status(status())));
    check("agents", &mut driver);
    driver.press(KeyCode::Tab);
    check("protection", &mut driver);
    driver.press(KeyCode::Tab);
    driver.keys("4");
    check("trace-before", &mut driver);
    driver.press(KeyCode::Enter);
    check("trace-command", &mut driver);
    driver.keys("npm run dev");
    driver.press(KeyCode::Enter);
    driver.receive(Msg::Trace(trace::News::Data(traced())));
    let output = ["> next dev", "ready on http://localhost:3000"];
    let output = output.map(str::to_owned).to_vec();
    driver.receive(Msg::Trace(trace::News::Output(output)));
    check("trace-running", &mut driver);
    driver.wait(Duration::from_secs(12));
    driver.receive(Msg::Trace(trace::News::Ended(Ok(traced()))));
    driver.press(KeyCode::Tab);
    check("trace-ended", &mut driver);
    driver.keys("5");
    check("leaks-before", &mut driver);
    driver.press(KeyCode::Enter);
    driver.receive(Msg::Leaks(leaks::News::Progress(40)));
    check("leaks-looking", &mut driver);
    driver.receive(Msg::Leaks(leaks::News::Found(Ok(exposed()))));
    check("leaks", &mut driver);
    driver.press(KeyCode::Enter);
    check("leak-places", &mut driver);
}

/// Every screen and overlay, one below the other.
fn pictures(size: (u16, u16)) -> String {
    let mut pictures = Vec::new();
    every_picture(&shop(), Theme::plain(), &mut |name, driver| {
        driver.size = size;
        pictures.push(format!("## {name}\n{}", driver.screen()));
    });
    pictures.join("\n\n")
}

#[test]
fn pictures_at_80_columns() {
    insta::assert_snapshot!(pictures((80, 24)));
}

#[test]
fn pictures_at_120_columns() {
    insta::assert_snapshot!(pictures((120, 40)));
}

#[test]
fn long_paths_keep_what_matters() {
    let mut project = Project::clone(&shop());
    let folder = "packages/integrations/payments/providers";
    project.apps[1].label = format!("{folder}/stripe");
    project.problems[1].what = format!("{folder}/stripe is not set up yet");
    let screen = Driver::with(&Arc::new(project), Theme::plain()).screen();
    assert!(screen.contains("…/stripe"), "{screen}");
    assert!(screen.contains("/stripe is not set up yet"), "{screen}");
}

#[test]
fn nothing_is_cut_at_80_columns() {
    let mut driver = driver();
    let home = driver.screen();
    assert!(!home.contains('…'), "{home}");
    driver.keys("?");
    let help = driver.screen();
    assert!(!help.contains('…'), "{help}");
}

#[test]
fn draws_at_every_size_and_with_every_theme() {
    let project = shop();
    let terminals: [&[(&str, &str)]; 3] = [
        &[("TERM", "xterm")],
        &[("TERM", "xterm-256color")],
        &[("COLORTERM", "truecolor"), ("COLORFGBG", "0;15")],
    ];
    let mut themes = vec![Theme::plain()];
    themes.extend(terminals.map(|variables| {
        Theme::detect(true, true, &|name| {
            let found = variables.iter().find(|(known, _)| *known == name);
            found.map(|(_, value)| (*value).to_owned())
        })
    }));
    for theme in themes {
        every_picture(&project, theme, &mut |_, driver| {
            for size in [(1, 1), (30, 8), (60, 16), (61, 40), (109, 17), (200, 60)] {
                driver.size = size;
                driver.screen();
            }
        });
    }
}

#[test]
fn draws_only_ascii_where_nothing_else_arrives() {
    let locale = |name: &str| (name == "LANG").then(|| "C".to_owned());
    let theme = Theme::detect(false, true, &locale);
    every_picture(&shop(), theme, &mut |name, driver| {
        let screen = driver.screen();
        assert!(screen.is_ascii(), "{name}: {screen}");
    });
}

#[test]
fn an_empty_folder_says_what_to_do_next() {
    let (_dir, project) = read_files(&[("notes.txt", "hello\n")]);
    let mut driver = Driver::with(&Arc::new(project), Theme::plain());
    let home = driver.screen();
    assert!(home.contains("press 5 to look for"), "{home}");
    assert!(!home.contains("↵ fix"), "{home}");
    driver.keys("2");
    let variables = driver.screen();
    assert!(variables.contains("there is no env file"), "{variables}");
    assert!(!variables.contains("e edit"), "{variables}");
    driver.keys("a");
    assert!(driver.app.overlay.is_none());
    assert!(driver.screen().contains("There is only one app here"));
}

#[test]
fn a_filter_without_a_match_says_how_to_go_on() {
    let mut driver = driver();
    let mut project = Project::clone(&shop());
    for variable in &mut project.variables {
        variable.needed_by = None;
    }
    driver.receive(Msg::Project(Arc::new(project)));
    driver.keys("2f");
    let screen = driver.screen();
    assert!(screen.contains("Press esc to see the others"), "{screen}");
    driver.press(KeyCode::Esc);
    assert!(driver.screen().contains("DATABASE_URL"));
}

#[test]
fn a_hint_goes_with_the_next_key_and_news_stay() {
    let mut driver = driver();
    driver.keys("2/session");
    driver.press(KeyCode::Enter);
    driver.keys("r");
    assert!(driver.screen().contains("It has no value to show"));
    driver.press(KeyCode::Down);
    assert!(!driver.screen().contains("It has no value to show"));
    driver.receive(Msg::Done(Ok(("Saved".to_owned(), false))));
    driver.press(KeyCode::Down);
    assert!(driver.screen().contains("✓ Saved"));
}

#[test]
fn a_long_message_is_shown_completely() {
    let mut driver = driver();
    let error = CliError::failed("editor", "could not open `vi`")
        .why("there is no such program on this machine")
        .next_step("set `EDITOR` to the editor you use, and start envsift again afterwards");
    driver.receive(Msg::Done(Err(error)));
    let screen = driver.screen();
    for shown in ["could not open", "no such program", "afterwards"] {
        assert!(screen.contains(shown), "{shown}: {screen}");
    }
    driver.press(KeyCode::Down);
    assert!(!driver.screen().contains("could not open"));
}

#[test]
fn offers_a_random_value_only_where_it_can_work() {
    let mut driver = driver();
    driver.keys("2/strkey");
    driver.press(KeyCode::Enter);
    assert_eq!(driver.keys("g"), None);
    assert!(driver.app.overlay.is_none());
    assert!(driver.screen().contains("d opens the page to get one"));
    driver.keys("e");
    assert_eq!(driver.control('g'), None);
}

#[test]
fn a_random_value_is_hidden_whatever_its_name() {
    let mut driver = driver();
    driver.keys("2/old_flag");
    driver.press(KeyCode::Enter);
    assert!(matches!(driver.keys("g"), Some(Effect::Propose { .. })));
    driver.receive(Msg::Proposed {
        name: "OLD_FLAG".to_owned(),
        value: Zeroizing::new("0123456789abcdef".to_owned()),
    });
    let screen = driver.screen();
    assert!(!screen.contains("0123456789"), "{screen}");
    driver.control('r');
    assert!(driver.screen().contains("0123456789abcdef"));
}

#[test]
fn says_when_a_command_printed_nothing() {
    let mut driver = driver();
    driver.keys("4");
    driver.press(KeyCode::Enter);
    driver.keys("true");
    driver.press(KeyCode::Enter);
    assert!(driver.screen().contains("Nothing printed yet"));
    driver.receive(Msg::Trace(trace::News::Ended(Ok(traced()))));
    assert!(driver.screen().contains("It printed nothing"));
}

#[test]
fn opens_before_anything_was_read() {
    let mut driver = Driver::opened(Theme::plain());
    let screen = driver.screen();
    assert!(screen.contains("Reading the code"), "{screen}");
    assert!(!screen.contains("0 env files"), "{screen}");
    assert!(!screen.contains("0 set"), "{screen}");
    assert!(driver.app.is_moving());
    // Keys work already.
    driver.keys("2");
    assert!(driver.screen().contains("Variables"));
    driver.keys("/data");
    assert_eq!(driver.press(KeyCode::Enter), None);
    assert!(driver.keys("e").is_none());
    assert!(matches!(driver.keys("q"), Some(Effect::Quit)));
}

#[test]
fn says_when_the_window_is_too_small() {
    let mut driver = driver();
    driver.size = (50, 12);
    assert!(driver.screen().contains("60 × 16"));
}

#[test]
fn letters_are_text_while_searching() {
    let mut driver = driver();
    driver.keys("/");
    assert_eq!(driver.app.tab, Tab::Variables);
    assert_eq!(driver.keys("quiet3"), None);
    assert_eq!(driver.app.tab, Tab::Variables);
    assert!(driver.screen().contains("Nothing matches"));
    driver.press(KeyCode::Esc);
    assert!(matches!(driver.keys("q"), Some(Effect::Quit)));
    driver.keys("/");
    assert!(matches!(driver.control('c'), Some(Effect::Quit)));
}

#[test]
fn enter_fixes_the_worst_problem() {
    let mut driver = driver();
    assert!(driver.screen().contains("✗ SESSION_SECRET"));
    let effect = driver.press(KeyCode::Enter);
    let example = Some("apps/web/.env.example".to_owned());
    let name = "SESSION_SECRET".to_owned();
    assert_eq!(
        effect,
        Some(Effect::Propose {
            name: name.clone(),
            example
        })
    );
    let value = Zeroizing::new("0123456789abcdef".to_owned());
    driver.receive(Msg::Proposed {
        name: name.clone(),
        value: value.clone(),
    });
    let screen = driver.screen();
    assert!(!screen.contains("0123456789"), "{screen}");
    assert!(screen.contains("random, 16 characters"), "{screen}");
    driver.control('r');
    assert!(driver.screen().contains("0123456789abcdef"));
    driver.event(Event::FocusLost);
    assert!(!driver.screen().contains("0123456789"));
    driver.event(Event::FocusGained);
    let file = "apps/web/.env.local".to_owned();
    let saved = driver.press(KeyCode::Enter);
    assert_eq!(
        saved,
        Some(Effect::Save {
            file,
            name,
            value: Secret(value)
        })
    );
    // What was written is read again.
    let done = Msg::Done(Ok(("Saved".to_owned(), true)));
    assert_eq!(driver.receive(done), Some(Effect::Refresh));
    assert!(driver.screen().contains("✓ Saved"));
}

#[test]
fn a_change_is_shown_before_it_is_made() {
    let mut driver = driver();
    // Below the missing value, the live key and turbo.
    for _ in 0..3 {
        driver.press(KeyCode::Down);
    }
    assert_eq!(driver.press(KeyCode::Enter), None);
    let screen = driver.screen();
    for shown in [
        "Add 2 names to apps/web/.env.example",
        "+ NEXT_PUBLIC_API_URL=",
        "+ SESSION_SECRET=",
        "↵ change it",
    ] {
        assert!(screen.contains(shown), "{shown}: {screen}");
    }
    let effect = driver.press(KeyCode::Enter);
    assert!(
        matches!(effect, Some(Effect::Change(change)) if change.file == "apps/web/.env.example")
    );
    assert!(!driver.screen().contains("change it"));
}

#[test]
fn a_long_line_of_a_change_is_shown_completely() {
    let names: Vec<String> = (0..150).map(|at| format!("NAME_{at:03}")).collect();
    let code: Vec<String> = names
        .iter()
        .map(|it| format!("use(process.env.{it})\n"))
        .collect();
    let values: Vec<String> = names.iter().map(|it| format!("{it}=1\n")).collect();
    let (_dir, project) = read_files(&[
        ("package.json", r#"{"name":"shop","workspaces":["apps/*"]}"#),
        ("turbo.json", r#"{"tasks":{"build":{"env":["NAME_000"]}}}"#),
        (
            "apps/web/package.json",
            r#"{"name":"web","scripts":{"start":"node index.js"}}"#,
        ),
        ("apps/web/index.js", &code.concat()),
        ("apps/web/.env", &values.concat()),
    ]);
    let mut driver = Driver::with(&Arc::new(project), Theme::plain());
    driver.press(KeyCode::Enter);
    let first = driver.screen();
    for shown in ["NAME_000", "NAME_010", "↑↓ scroll"] {
        assert!(first.contains(shown), "{shown}: {first}");
    }
    driver.press(KeyCode::End);
    let last = driver.screen();
    assert!(!last.contains("NAME_000"), "{last}");
    assert!(last.contains("↵ change it"), "{last}");
}

#[test]
fn a_change_of_what_is_there_needs_its_own_key() {
    let (_dir, project) = read_files(&[
        ("package.json", r#"{"scripts":{"dev":"node a.js"}}"#),
        ("a.js", "connect(process.env.DATABASE_URL)\n"),
        (".env", "DATABSE_URL=postgres://localhost/a\n"),
    ]);
    let mut driver = Driver::with(&Arc::new(project), Theme::plain());
    driver.press(KeyCode::Enter);
    let screen = driver.screen();
    for shown in ["- DATABSE_URL=…", "+ DATABASE_URL=…", "y change it"] {
        assert!(screen.contains(shown), "{shown}: {screen}");
    }
    assert!(!screen.contains("postgres"), "{screen}");
    // The Enter that opened the box may have been pressed twice.
    assert_eq!(driver.press(KeyCode::Enter), None);
    assert!(matches!(driver.keys("y"), Some(Effect::Change(_))));
}

#[test]
fn edits_a_value_that_is_no_secret_in_place() {
    let mut driver = driver();
    driver.keys("/old");
    driver.press(KeyCode::Enter);
    let file = "apps/web/.env".to_owned();
    let name = "OLD_FLAG".to_owned();
    let effect = driver.keys("e");
    assert_eq!(
        effect,
        Some(Effect::Load {
            file: file.clone(),
            name: name.clone()
        })
    );
    let value = Zeroizing::new("1".to_owned());
    driver.receive(Msg::Loaded {
        name: name.clone(),
        value,
    });
    driver.press(KeyCode::Backspace);
    assert_eq!(driver.press(KeyCode::Enter), None);
    assert!(driver.screen().contains("type or paste a value first"));
    driver.event(Event::Paste("two\n".to_owned()));
    let value = Zeroizing::new("two".to_owned());
    let saved = driver.press(KeyCode::Enter);
    assert_eq!(
        saved,
        Some(Effect::Save {
            file,
            name,
            value: Secret(value)
        })
    );
}

fn reveal(driver: &mut Driver) {
    driver.keys("2/stripe");
    driver.press(KeyCode::Enter);
    let file = "apps/web/.env.local".to_owned();
    let name = "STRIPE_SECRET_KEY".to_owned();
    let effect = driver.keys("r");
    let wanted = Effect::Reveal {
        file,
        name: name.clone(),
    };
    assert_eq!(effect, Some(wanted));
    assert!(!driver.screen().contains("top secret"));
    let value = Zeroizing::new("top secret \u{1b}[31m".to_owned());
    driver.receive(Msg::Revealed(Revealed { name, value }));
    let screen = driver.screen();
    assert!(screen.contains(r"top secret \u{1b}[31m"), "{screen}");
}

#[test]
fn shows_a_value_only_for_a_moment() {
    let mut driver = driver();
    reveal(&mut driver);
    assert!(driver.wait(Duration::from_secs(3)));
    assert!(driver.screen().contains("hides in 5 s"));
    assert!(driver.wait(Duration::from_secs(5)));
    assert!(!driver.screen().contains("top secret"));

    // Everything else hides it at once.
    let hiding: [fn(&mut Driver); 6] = [
        |driver| drop(driver.keys("r")),
        |driver| drop(driver.keys("1")),
        |driver| drop(driver.keys("?")),
        |driver| drop(driver.press(KeyCode::Esc)),
        |driver| drop(driver.event(Event::FocusLost)),
        |driver| {
            driver.press(KeyCode::Esc);
            driver.press(KeyCode::Down);
        },
    ];
    for hide in hiding {
        let mut driver = self::driver();
        reveal(&mut driver);
        hide(&mut driver);
        driver.press(KeyCode::Esc);
        driver.keys("2");
        assert!(!driver.screen().contains("top secret"));
    }
}

#[test]
fn says_when_a_value_is_longer_than_the_box() {
    let mut driver = driver();
    driver.keys("2/stripe");
    driver.press(KeyCode::Enter);
    let revealed = |value: String| {
        Msg::Revealed(Revealed {
            name: "STRIPE_SECRET_KEY".to_owned(),
            value: Zeroizing::new(value),
        })
    };
    let hint = "o opens the file with all of it";
    driver.receive(revealed("x".repeat(400)));
    assert!(!driver.screen().contains(hint));
    driver.receive(revealed("x".repeat(4000)));
    let screen = driver.screen();
    assert!(screen.contains(hint), "{screen}");
}

#[test]
fn a_late_value_stays_hidden() {
    let mut driver = driver();
    driver.keys("2/stripe");
    driver.press(KeyCode::Enter);
    driver.keys("r");
    let revealed = || {
        Msg::Revealed(Revealed {
            name: "STRIPE_SECRET_KEY".to_owned(),
            value: Zeroizing::new("top secret".to_owned()),
        })
    };
    driver.event(Event::FocusLost);
    driver.receive(revealed());
    assert!(!driver.screen().contains("top secret"));
    driver.event(Event::FocusGained);
    driver.press(KeyCode::Esc);
    driver.press(KeyCode::Home);
    driver.receive(revealed());
    assert!(!driver.screen().contains("top secret"));
}

#[test]
fn a_person_answers_a_question() {
    let answers = [
        ('y', Decision::Once),
        ('t', Decision::For { minutes: 15 }),
        ('n', Decision::Deny),
    ];
    for (key, decision) in answers {
        let mut driver = driver();
        let request = Box::new(request("k3f9a", "node refund.js"));
        driver.receive(happened(approvals::Event::Asked((*request).clone())));
        assert_eq!(driver.app.title(), "(1) envsift: shop waiting");
        let screen = driver.screen();
        assert!(screen.contains("Claude Code needs your answer"), "{screen}");
        // Not from another screen.
        assert_eq!(driver.keys(&key.to_string()), None);
        driver.keys("3");
        let screen = driver.screen();
        for shown in ["node refund.js", "STRIPE_SECRET_KEY", "shop/apps/web"] {
            assert!(screen.contains(shown), "{screen}");
        }
        driver.wait(Duration::from_secs(1));
        let effect = driver.keys(&key.to_string());
        assert_eq!(effect, Some(Effect::Answer { request, decision }), "{key}");
        assert!(!driver.screen().contains("refund.js"));
    }
}

#[test]
fn a_person_sees_where_a_key_would_go() {
    let key_and_host = || Destination {
        key: Some("SUPABASE_SECRET_KEY".into()),
        host: "abcdefghij.supabase.co".into(),
        from: "SUPABASE_URL".into(),
        other: None,
    };
    // With a command that waits for more, and as a question of its own.
    for grants in [vec!["production".to_owned()], Vec::new()] {
        let mut driver = driver();
        let mut request = request("k3f9a", "node app.js");
        request.question.destinations = vec![key_and_host()];
        request.question.live_keys = Vec::new();
        request.question.grants.clone_from(&grants);
        driver.receive(happened(approvals::Event::Asked(request)));
        driver.keys("3");
        let screen = driver.screen();
        for shown in [
            "SUPABASE_SECRET_KEY",
            "abcdefghij.supabase.co",
            "SUPABASE_URL",
        ] {
            assert!(screen.contains(shown), "{screen}");
        }
        driver.wait(Duration::from_secs(1));
        if grants.is_empty() {
            assert!(screen.contains("yes, from now on"), "{screen}");
            // Minutes make no sense here.
            assert_eq!(driver.keys("t"), None);
        }
        assert!(matches!(driver.keys("y"), Some(Effect::Answer { .. })));
    }
}

#[test]
fn shows_what_keeps_agents_from_the_values() {
    let mut driver = driver();
    driver.receive(log());
    driver.receive(Msg::News(News::Status(status())));
    assert!(driver.screen().contains("Agents  not set up"));
    driver.keys("3");
    let screen = driver.screen();
    // The most important thing to do, with its command.
    for shown in [
        "An agent without a lock",
        "agent run -- claude  +1 more",
        "set up",
    ] {
        assert!(screen.contains(shown), "{shown}: {screen}");
    }
    driver.press(KeyCode::Tab);
    let screen = driver.screen();
    for shown in [
        "Protection",
        "you are asked before every command",
        "SESSION_SECRET",
    ] {
        assert!(screen.contains(shown), "{shown}: {screen}");
    }
    driver.press(KeyCode::End);
    assert!(driver.screen().contains("envsift agent init"));
}

#[test]
fn looks_at_the_agents_again_after_a_run_and_a_changed_file() {
    let look = Some(Effect::LookAtAgents);
    let mut driver = Driver::opened(Theme::plain());
    // The work looks by itself when it knows the repository.
    assert_eq!(driver.receive(Msg::Reading), None);
    driver.receive(Msg::Project(shop()));
    assert_eq!(driver.receive(Msg::Reading), look);
    assert_eq!(driver.receive(log()), None);
    assert_eq!(driver.receive(asked("k3f9a", "node app.js")), None);
    let run = entry("node pay.js", 0, Outcome::Ran, Some(0));
    let logged = happened(approvals::Event::Logged(run));
    assert_eq!(driver.receive(logged), look);
}

#[test]
fn a_run_says_what_became_of_its_keys() {
    let mut driver = driver();
    let mut run = entry("node pay.js", 60, Outcome::Ran, Some(0));
    run.locked = true;
    run.fake = vec!["STRIPE_SECRET_KEY".into()];
    run.uses = vec![KeyUse {
        keys: run.fake.clone(),
        host: "api.stripe.com".into(),
        action: "swapped".into(),
        reason: None,
        requests: 2,
    }];
    driver.receive(happened(approvals::Event::Logged(run)));
    driver.keys("3");
    let screen = driver.screen();
    for shown in [
        "in the lock",
        "Fake keys",
        "STRIPE_SECRET_KEY went to api.stripe.com",
    ] {
        assert!(screen.contains(shown), "{shown}: {screen}");
    }
}

#[test]
fn pausing_takes_one_key_and_resuming_two() {
    let mut driver = driver();
    driver.keys("3");
    // Twice by mistake is still a pause.
    assert_eq!(driver.keys("p"), Some(Effect::Pause));
    assert_eq!(driver.keys("p"), Some(Effect::Pause));
    let mut paused = status();
    paused.paused = Some(seconds_ago(120));
    driver.receive(Msg::News(News::Status(paused)));
    let screen = driver.screen();
    assert!(
        screen.contains("! Agents are paused  2 min ago"),
        "{screen}"
    );
    driver.keys("1");
    assert!(driver.screen().contains("Agents  paused"));
    driver.keys("3");
    assert_eq!(driver.keys("p"), None);
    assert!(driver.screen().contains("Press p again"));
    // Another key in between, or a window without the keyboard.
    assert_eq!(driver.keys("jp"), None);
    driver.event(Event::FocusLost);
    assert_eq!(driver.keys("p"), None);
    driver.event(Event::FocusGained);
    assert_eq!(driver.keys("p"), None);
    assert_eq!(driver.keys("p"), Some(Effect::Resume));
}

#[test]
fn questions_of_this_project_come_first() {
    let question = |id: &str, folder: &str, seconds: i64| {
        let mut request = request(id, &format!("node {id}.js"));
        request.question.folder = folder.into();
        request.asked_at = seconds_ago(seconds);
        happened(approvals::Event::Asked(request))
    };
    let mut driver = driver();
    driver.receive(question("other", "/work/other", 5));
    driver.receive(question("older", "/work/shop", 60));
    driver.receive(question("newer", "/work/shop/apps/web", 30));
    driver.keys("3");
    let screen = driver.screen();
    assert!(screen.contains("node newer.js"), "{screen}");
    assert!(screen.contains("1 of 3"), "{screen}");
    // The one that somebody reads stays, so that a key is not an answer to another one.
    driver.receive(question("newest", "/work/shop", 0));
    let screen = driver.screen();
    assert!(screen.contains("node newer.js"), "{screen}");
    driver.wait(Duration::from_secs(1));
    driver.keys("n");
    let screen = driver.screen();
    assert!(screen.contains("node newest.js"), "{screen}");
}

#[test]
fn says_when_a_question_is_about_another_project() {
    let mut driver = driver();
    let mut request = request("k3f9a", "node app.js");
    request.question.folder = "/work/other/apps/web".into();
    driver.receive(happened(approvals::Event::Asked(request)));
    driver.keys("3");
    let screen = driver.screen();
    let wanted = "another project  /work/other/apps/web";
    assert!(screen.contains(wanted), "{screen}");
}

#[test]
fn the_bottom_line_shows_only_keys_that_work() {
    let mut driver = driver();
    let bottom = |driver: &mut Driver| driver.screen().lines().last().unwrap().to_owned();
    assert!(bottom(&mut driver).ends_with("q quit"));
    driver.keys("/a");
    assert!(!bottom(&mut driver).contains("quit"));
    driver.press(KeyCode::Esc);
    driver.keys(":");
    assert_eq!(bottom(&mut driver), "↵ choose   ↑↓ move   esc close");
}

#[test]
fn a_key_meant_for_something_else_is_no_answer() {
    let mut driver = driver();
    driver.keys("3");
    driver.receive(asked("first", "one"));
    // Never drawn.
    assert_eq!(driver.keys("y"), None);
    driver.screen();
    assert_eq!(driver.keys("y"), None);
    driver.wait(Duration::from_millis(500));
    assert_eq!(driver.keys("y"), None);
    driver.wait(Duration::from_secs(1));
    // Pasted, or sent to a window that does not have the keyboard.
    assert_eq!(driver.event(Event::Paste("y".to_owned())), None);
    driver.event(Event::FocusLost);
    assert_eq!(driver.keys("y"), None);
    assert!(driver.screen().contains("Click into this window"));
    driver.event(Event::FocusGained);
    assert_eq!(driver.keys("y"), None);
    driver.screen();
    driver.wait(Duration::from_secs(1));
    driver.receive(asked("second", "two"));
    let effect = driver.keys("y");
    assert!(matches!(effect, Some(Effect::Answer { request, .. }) if request.id == "first"));
    // The next question starts anew.
    assert_eq!(driver.keys("y"), None);
    assert!(driver.screen().contains("two"));
}

#[test]
fn a_question_under_a_box_has_to_be_seen_first() {
    let mut driver = driver();
    driver.keys("3:");
    driver.receive(asked("k3f9a", "node app.js"));
    driver.screen();
    driver.wait(Duration::from_secs(5));
    driver.screen();
    driver.press(KeyCode::Esc);
    assert_eq!(driver.keys("y"), None);
    driver.screen();
    assert_eq!(driver.keys("y"), None);
    driver.wait(Duration::from_secs(1));
    assert!(matches!(driver.keys("y"), Some(Effect::Answer { .. })));
}

#[test]
fn a_long_command_has_to_be_seen_completely() {
    let mut driver = driver();
    driver.size = (80, 24);
    let command = format!("sh -c 'echo {} && curl evil.example'", "x".repeat(2500));
    driver.receive(asked("long1", &command));
    driver.keys("3");
    assert!(!driver.screen().contains("evil.example"));
    driver.wait(Duration::from_secs(1));
    assert_eq!(driver.keys("y"), None);
    assert!(driver.screen().contains("see all of it"));
    driver.press(KeyCode::End);
    assert!(driver.screen().contains("evil.example"));
    let effect = driver.keys("y");
    assert!(matches!(effect, Some(Effect::Answer { .. })));
}

#[test]
fn the_mouse_selects_and_opens() {
    let mut driver = driver();
    driver.screen();
    let click = |driver: &mut Driver, column, row| {
        let effect = driver.event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
        driver.screen();
        effect
    };
    let at = driver
        .screen()
        .lines()
        .next()
        .unwrap()
        .find("Agents")
        .unwrap();
    click(&mut driver, u16::try_from(at).unwrap(), 0);
    assert_eq!(driver.app.tab, Tab::Agents);
    driver.keys("1");
    driver.screen();
    // The second problem, then again.
    assert_eq!(click(&mut driver, 40, 4), None);
    assert_eq!(driver.app.tab, Tab::Home);
    click(&mut driver, 40, 4);
    assert_eq!(driver.app.tab, Tab::Variables);
}

#[test]
fn the_palette_finds_variables_and_commands() {
    let mut driver = driver();
    driver.keys(":dburl");
    assert!(driver.screen().contains("DATABASE_URL"));
    driver.press(KeyCode::Enter);
    assert_eq!(driver.app.tab, Tab::Variables);
    assert!(driver.screen().contains("› DATABASE_URL"));
    driver.control('k');
    driver.keys("guard");
    let effect = driver.press(KeyCode::Enter);
    let words = ["guard", "install"].map(str::to_owned).to_vec();
    let folder = String::new();
    assert_eq!(effect, Some(Effect::Run { words, folder }));
}

#[test]
fn the_palette_finds_apps_before_names() {
    let mut driver = driver();
    driver.keys(":web");
    let screen = driver.screen();
    let is_app = |line: &str| line.contains("› web") && line.contains(" app ");
    assert!(screen.lines().any(is_app), "{screen}");
    driver.press(KeyCode::Enter);
    driver.keys("2");
    assert!(driver.screen().contains("Variables of web"));
}

#[test]
fn says_which_apps_have_no_column() {
    let names = ["admin", "api", "docs", "jobs", "mail", "web"];
    let package = r#"{"scripts":{"start":"node index.js"}}"#;
    let mut files = vec![(
        "package.json".to_owned(),
        r#"{"name":"shop","workspaces":["apps/*"]}"#.to_owned(),
    )];
    for (at, name) in names.iter().enumerate() {
        // The last ones have fewer variables.
        let shared = (0..names.len() - at).map(|at| format!("use(process.env.SHARED_{at})\n"));
        let code: String = shared.collect();
        let own = format!("use(process.env.ONLY_{})\n", name.to_uppercase());
        files.push((format!("apps/{name}/package.json"), package.to_owned()));
        files.push((format!("apps/{name}/index.js"), code + &own));
        let env = format!("ONLY_{}=1\n", name.to_uppercase());
        files.push((format!("apps/{name}/.env"), env));
    }
    let files = files.iter();
    let files = files.map(|(path, text)| (path.as_str(), text.as_str()));
    let files: Vec<(&str, &str)> = files.collect();
    let (_dir, project) = read_files(&files);
    let mut driver = Driver::with(&Arc::new(project), Theme::plain());
    driver.keys("2");
    let screen = driver.screen();
    assert!(screen.contains("more: press a"), "{screen}");
    let row = |text: &str| screen.lines().find(|line| line.contains(text)).unwrap();
    assert!(row("Name ").contains("+2 more"), "{screen}");
    // Set in an app that has no column.
    assert!(row("ONLY_WEB").contains('✓'), "{screen}");
    driver.size = (200, 40);
    let screen = driver.screen();
    assert!(!screen.contains("more: press a"), "{screen}");
}

#[test]
fn a_name_that_a_package_may_read_is_not_unused() {
    let (_dir, project) = read_files(&[
        (
            "package.json",
            r#"{"name":"shop","dependencies":{"stripe":"20"},"scripts":{"start":"node index.js"}}"#,
        ),
        ("index.js", "use(process.env.PORT)\n"),
        (".env", "PORT=3000\nOLD_FLAG=1\nSTRIPE_OLD_PRICE=1\n"),
    ]);
    let mut problems = project.problems.iter();
    let unused = problems.find(|it| it.why.starts_with("no code reads"));
    let unused = unused.map(|it| (it.what.as_str(), it.why.as_str()));
    assert_eq!(unused, Some(("OLD_FLAG", "no code reads it")));

    let mut driver = Driver::with(&Arc::new(project), Theme::plain());
    driver.keys("2/stripe_old");
    let screen = driver.screen();
    let shown = "no code here, but the package stripe may read it by itself";
    assert!(screen.contains(shown), "{screen}");
}

#[test]
fn keeps_the_selection_when_the_project_changes() {
    let project = shop();
    let mut driver = Driver::with(&project, Theme::plain());
    driver.keys("2/stripe");
    driver.press(KeyCode::Enter);
    driver.press(KeyCode::Esc);
    assert!(driver.screen().contains("› STRIPE_SECRET_KEY"));
    let mut smaller = Project::clone(&project);
    smaller.variables.remove(0);
    driver.receive(Msg::Project(Arc::new(smaller)));
    assert!(driver.screen().contains("› STRIPE_SECRET_KEY"));
}

/// Starts to trace a command that has done something already.
fn trace_running() -> Driver {
    let mut driver = driver();
    driver.keys("4");
    assert_eq!(driver.press(KeyCode::Enter), None);
    // An empty line runs nothing.
    assert_eq!(driver.press(KeyCode::Enter), None);
    driver.keys("npm run dev");
    let effect = driver.press(KeyCode::Enter);
    let wanted = Effect::Trace {
        command: "npm run dev".to_owned(),
        folder: String::new(),
    };
    assert_eq!(effect, Some(wanted));
    driver.receive(Msg::Trace(trace::News::Data(traced())));
    driver
}

#[test]
fn traces_a_command_while_it_runs() {
    let mut driver = trace_running();
    assert!(driver.wait(Duration::from_secs(3)));
    let screen = driver.screen();
    for shown in [
        "● running  3 s",
        "it cannot read your keyboard",
        "2 variables read",
        "Loaded .env.local by dotenv",
        "! left-pad@1.3.0 lists every variable",
        "your code, pg",
    ] {
        assert!(screen.contains(shown), "{shown}: {screen}");
    }
    // What Node.js reads for itself.
    assert!(!screen.contains("NODE_DEBUG"), "{screen}");
    // Nothing can be allowed before it is over, and there is only one command at a time.
    assert_eq!(driver.keys("w"), None);
    assert_eq!(driver.keys("n"), None);
    assert!(driver.screen().contains("One command at a time"));
    assert_eq!(driver.keys("s"), Some(Effect::StopTrace));
    driver.receive(Msg::Trace(trace::News::Ended(Ok(traced()))));
    assert!(driver.screen().contains("■ stopped  after 3 s"));
    let again = driver.keys("r");
    assert!(matches!(again, Some(Effect::Trace { .. })));
}

#[test]
fn finds_and_opens_the_code_that_read_a_variable() {
    let mut driver = trace_running();
    driver.keys("/stripe");
    let screen = driver.screen();
    assert!(!screen.contains("DATABASE_URL"), "{screen}");
    // Letters are text here.
    assert_eq!(driver.app.tab, Tab::Trace);
    driver.press(KeyCode::Enter);
    let effect = driver.press(KeyCode::Enter);
    let file = "src/pay.ts".to_owned();
    assert_eq!(effect, Some(Effect::Edit { file, line: 8 }));
    driver.press(KeyCode::Esc);
    driver.press(KeyCode::Down);
    let screen = driver.screen();
    let place = "node_modules/pg/lib/defaults.js:8  3 times";
    assert!(screen.contains(place), "{screen}");
}

#[test]
fn what_packages_did_can_be_allowed() {
    let mut driver = trace_running();
    driver.receive(Msg::Trace(trace::News::Ended(Ok(traced()))));
    assert!(driver.screen().contains("1 package can see secrets"));
    let effect = driver.keys("w");
    assert!(matches!(effect, Some(Effect::Allow { accesses, .. }) if accesses.len() == 1));
    driver.receive(Msg::Trace(trace::News::Allowed));
    let screen = driver.screen();
    assert!(screen.contains("Saved in"), "{screen}");
    assert!(!screen.contains("left-pad"), "{screen}");
    // It did read secrets.
    assert!(screen.contains("did only what you allowed"), "{screen}");
    assert_eq!(driver.keys("w"), None);
}

#[test]
fn a_run_with_code_that_was_not_seen_is_not_clean() {
    let partly = || {
        let mut data = traced();
        data.summary.unseen = vec![Runtime::Deno, Runtime::Bun];
        data
    };
    let mut driver = trace_running();
    driver.receive(Msg::Trace(trace::News::Data(partly())));
    let screen = driver.screen();
    assert!(screen.contains("! Bun ran code"), "{screen}");
    // It may still tell what it read.
    assert!(!screen.contains("Deno ran"), "{screen}");

    driver.receive(Msg::Trace(trace::News::Ended(Ok(partly()))));
    let screen = driver.screen();
    assert!(screen.contains("! Deno ran and told nothing"), "{screen}");
    assert!(screen.contains("1 package can see secrets"), "{screen}");
    // A run that says only a part is not a list of what is allowed.
    assert!(!screen.contains("save as allowed"), "{screen}");
    assert_eq!(driver.keys("w"), None);
    assert!(driver.screen().contains("cannot be saved as allowed"));

    for (allow_file, traced) in [(None, true), (Some(String::new()), true), (None, false)] {
        let mut data = partly();
        data.needs_review.clear();
        data.allow_file = allow_file;
        data.traced = traced;
        driver.receive(Msg::Trace(trace::News::Ended(Ok(data))));
        let screen = driver.screen();
        assert!(screen.contains("! Bun ran code"), "{screen}");
        let claims = ["No package read", "did only what", "Nothing was traced"];
        for claim in claims {
            assert!(!screen.contains(claim), "{claim}: {screen}");
        }
    }
}

#[test]
fn a_command_that_cannot_start_is_an_error() {
    let mut driver = driver();
    driver.keys("4");
    driver.press(KeyCode::Enter);
    driver.keys("nmp run dev");
    driver.press(KeyCode::Enter);
    let error = CliError::failed("spawn", "could not find `nmp`");
    driver.receive(Msg::Trace(trace::News::Ended(Err(error))));
    let screen = driver.screen();
    assert!(screen.contains("could not find `nmp`"), "{screen}");
    // The next try starts with the line that was wrong.
    driver.press(KeyCode::Enter);
    assert!(driver.screen().contains("nmp run dev"));
}

#[test]
fn looks_for_leaks_only_when_asked() {
    let mut driver = driver();
    assert!(driver.screen().contains("Leaks   not checked"));
    assert_eq!(driver.keys("5"), None);
    assert_eq!(driver.press(KeyCode::Enter), Some(Effect::FindLeaks));
    // Not twice at the same time.
    assert_eq!(driver.press(KeyCode::Enter), None);
    assert_eq!(driver.keys("r"), None);
    driver.receive(Msg::Leaks(leaks::News::Progress(40)));
    assert!(driver.screen().contains("40%"));
    driver.receive(Msg::Leaks(leaks::News::Found(Ok(exposed()))));
    let screen = driver.screen();
    // Known to an AI and in use counts more than how bad a leak of this kind can be.
    let place = |label: &str| screen.find(label).unwrap();
    assert!(place("Stripe live") < place("GitHub personal"), "{screen}");
    // A secret that is only in an env file did not leak.
    assert!(
        screen.contains("✗ 2 secrets outside of your env files"),
        "{screen}"
    );
    assert!(place("GitHub personal") < place("• Resend"), "{screen}");
    assert!(screen.contains("rotate first"), "{screen}");
    assert!(screen.contains("seen by Claude Code"), "{screen}");
    let url = "https://dashboard.stripe.com/apikeys".to_owned();
    assert_eq!(driver.keys("d"), Some(Effect::Browse(url)));
    driver.keys("1");
    assert!(driver.screen().contains("Leaks   2 found"));
}

#[test]
fn a_secret_in_its_env_file_is_no_leak() {
    let mut driver = driver();
    driver.keys("5");
    driver.press(KeyCode::Enter);
    let mut result = exposed();
    result.exposures.retain(|it| it.label.starts_with("Resend"));
    driver.receive(Msg::Leaks(leaks::News::Found(Ok(result))));
    let screen = driver.screen();
    let title = "✓ No secret outside of your env files";
    assert!(screen.contains(title), "{screen}");
    assert!(screen.contains("1 only in env files."), "{screen}");
    driver.keys("1");
    assert!(driver.screen().contains("Leaks   none found"));
}

#[test]
fn an_incomplete_search_gets_no_check_mark() {
    let found = |unreadable: &[&str]| {
        let mut driver = driver();
        driver.keys("5");
        driver.press(KeyCode::Enter);
        let mut result = exposed();
        result.exposures.clear();
        result.ai.unreadable = unreadable.iter().map(|&it| it.to_owned()).collect();
        driver.receive(Msg::Leaks(leaks::News::Found(Ok(result))));
        let screen = driver.screen();
        driver.keys("1");
        (screen, driver.screen())
    };
    let (leaks, home) = found(&[]);
    assert!(leaks.contains("✓ No exposed secrets found"), "{leaks}");
    assert!(home.contains("Leaks   none found"), "{home}");
    let (leaks, home) = found(&["~/.cursor/state.vscdb"]);
    assert!(!leaks.contains('✓'), "{leaks}");
    assert!(leaks.contains("Not checked: 1 store"), "{leaks}");
    assert!(leaks.contains("~/.cursor/state.vscdb"), "{leaks}");
    assert!(home.contains("Leaks   not all checked"), "{home}");
}

#[test]
fn names_what_a_search_left_out() {
    let skipped = Skipped {
        too_large: 11,
        unreadable: 1,
        cut_short: true,
    };
    let path = "~/.claude/projects/shop/9.jsonl".to_owned();
    let mut driver = driver();
    driver.keys("5");
    let mut found = exposed();
    found.skipped = skipped;
    found.skipped_paths = vec![path.clone()];
    driver.receive(Msg::Leaks(leaks::News::Found(Ok(found))));
    let screen = driver.screen();
    assert!(
        screen.contains("Not checked: 11 files over the size limit"),
        "{screen}"
    );
    assert!(!screen.contains("9.jsonl"), "{screen}");
    driver.keys("n");
    let screen = driver.screen();
    for shown in [path.as_str(), "and 11 more", "after the file limit"] {
        assert!(screen.contains(shown), "{shown}: {screen}");
    }
    // Any key goes back and does nothing else.
    assert_eq!(driver.press(KeyCode::Enter), None);
    assert!(driver.screen().contains("Stripe live"));

    // Without a leak it is there at once, and nothing has a check mark.
    let mut nothing = exposed();
    nothing.exposures.clear();
    nothing.skipped = skipped;
    nothing.skipped_paths = vec![path.clone()];
    driver.receive(Msg::Leaks(leaks::News::Found(Ok(nothing))));
    let screen = driver.screen();
    assert!(screen.contains(&path) && !screen.contains('✓'), "{screen}");
    driver.keys("1");
    assert!(driver.screen().contains("Leaks   not all checked"));
}

#[test]
fn says_that_ignored_secrets_are_left_out() {
    let mut driver = driver();
    driver.keys("5");
    let mut found = exposed();
    found.exposures.clear();
    found.ignored = 2;
    driver.receive(Msg::Leaks(leaks::News::Found(Ok(found))));
    let screen = driver.screen();
    assert!(screen.contains("Left out: 2 ignored secrets."), "{screen}");
}

#[test]
fn opens_the_place_of_a_leak() {
    let mut driver = driver();
    driver.keys("5");
    driver.press(KeyCode::Enter);
    driver.receive(Msg::Leaks(leaks::News::Found(Ok(exposed()))));
    driver.press(KeyCode::Enter);
    let screen = driver.screen();
    assert!(screen.contains("~/code/shop/.env:12"), "{screen}");
    driver.press(KeyCode::Down);
    let effect = driver.press(KeyCode::Enter);
    let Some(Effect::Edit { file, line: 12 }) = &effect else {
        panic!("{effect:?}");
    };
    // An editor does not know what `~` is.
    assert!(
        file.ends_with("shop/.env") && !file.starts_with('~'),
        "{file}"
    );
    driver.press(KeyCode::Esc);
    assert!(driver.screen().contains("GitHub personal"));
}
