//! What `env_describe` and `env_missing` tell an agent.
//!
//! An answer fills the agent's context, and a large repository has hundreds of variables. So an
//! answer never gets longer than a limit: when there is too much to say, it has the names alone.
//! Arguments of the call narrow it down.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use envsift_core::automatic;
use envsift_core::envfiles::EnvFile;
use envsift_core::scrub::{is_secret_name, is_sensitive};
use envsift_core::shape::ShapeKind;
use envsift_core::workspace::Workspace;

use crate::broker::display::printable;
use crate::broker::values::{self, EnvValues, Variable};
use crate::commands::project::{Project, label};
use crate::commands::scan::{self, ScanArgs, ScannedVariable};
use crate::commands::why;
use crate::ui::{Theme, plural};

/// Longest answer in bytes, about 1,500 tokens.
const SHORT: usize = 4_800;
/// Longest answer to a call that asks for details.
const LONG: usize = 24_000;
/// Files, apps and usages named one by one. More are counted.
const NAMED: usize = 3;
/// The same with details.
const NAMED_IN_DETAIL: usize = 8;
/// Room for ` and 1234 more` and the end of the line.
const COUNT: usize = 18;

/// What `only` can be for `env_describe`, with the title of that part of the answer.
pub const SORTS: [(&str, &str); 3] = [
    ("secrets", "Secrets"),
    ("config", "Configuration"),
    ("empty", "Without a value"),
];
/// The same for `env_missing`.
pub const NEEDS: [(&str, &str); 4] = [
    ("required", "The code stops without these"),
    ("unclear", "The code reads these, and no default was found"),
    ("optional", "The code can do without these"),
    (
        "example",
        "An example file lists these, but no code reads them",
    ),
];
/// Position of `optional` in [`NEEDS`].
const OPTIONAL: usize = 2;

/// What a call asks for.
#[derive(Debug, Default)]
pub struct Filter {
    /// Parts of names. Empty means all of them.
    pub names: Vec<String>,
    /// Position in [`SORTS`] or [`NEEDS`].
    pub only: Option<usize>,
    pub details: bool,
}

impl Filter {
    fn takes(&self, name: &str) -> bool {
        self.names.is_empty() || self.names.iter().any(|wanted| scan::matches(wanted, name))
    }

    fn shows(&self, part: usize) -> bool {
        self.only.is_none_or(|only| only == part)
    }

    /// The first few of `items`, and how many more there are.
    fn list(&self, items: &[&str]) -> String {
        let limit = if self.details { NAMED_IN_DETAIL } else { NAMED };
        let shown = items.len().min(limit);
        let more = match items.len() - shown {
            0 => String::new(),
            left => format!(" and {left} more"),
        };
        items[..shown].join(", ") + &more
    }
}

/// One part of an answer: a title, and names with what there is to say about each.
#[derive(Debug, Default)]
struct Part {
    title: &'static str,
    items: Vec<(String, String)>,
}

impl Part {
    fn lines(&self) -> String {
        let mut text = format!("\n{} ({})\n", self.title, self.items.len());
        for (name, about) in &self.items {
            let gap = if about.is_empty() { "" } else { ": " };
            let _ = writeln!(text, "  {}{gap}{}", printable(name), printable(about));
        }
        text
    }

    /// The names alone, as many as fit into `room`.
    fn names(&self, room: usize) -> String {
        let mut text = format!("\n{} ({})", self.title, self.items.len());
        for (position, (name, _)) in self.items.iter().enumerate() {
            let gap = if position == 0 { ": " } else { ", " };
            let name = printable(name);
            if text.len() + gap.len() + name.len() + COUNT > room {
                if position > 0 {
                    let _ = write!(text, " and {} more", self.items.len() - position);
                }
                break;
            }
            text = text + gap + &name;
        }
        text + "\n"
    }
}

/// An answer with the parts that have something in them. When not everything fits, the first parts
/// go first.
fn render(heading: &str, parts: &[Part], note: &str, filter: &Filter) -> String {
    let limit = if filter.details { LONG } else { SHORT };
    let narrow = "\nNames only where there are too many to say more. Use `query`, `only` or `app` \
                  to ask about fewer.";
    let mut room = limit.saturating_sub(heading.len() + note.len() + narrow.len() + 2);
    let parts: Vec<&Part> = parts.iter().filter(|part| !part.items.is_empty()).collect();
    let mut text = format!("{heading}\n");
    let mut is_short = false;
    for (position, part) in parts.iter().enumerate() {
        let later = |each: usize| -> usize {
            let parts = parts[position + 1..].iter();
            parts.map(|part| part.names(each).len()).sum()
        };
        let mut shown = part.lines();
        if shown.len() + later(usize::MAX) > room {
            is_short = true;
            shown = part.names(room.saturating_sub(later(0)));
        }
        room = room.saturating_sub(shown.len());
        text += &shown;
    }
    if !note.is_empty() {
        text = text + "\n" + note;
    }
    if is_short {
        text += narrow;
    }
    text.trim_end().to_owned()
}

/// The answer of `env_describe`.
pub fn described(loaded: &EnvValues, filter: &Filter) -> String {
    let mut parts = SORTS.map(|(_, title)| Part {
        title,
        items: Vec::new(),
    });
    for variable in &loaded.variables {
        if !filter.takes(&variable.name) {
            continue;
        }
        let (part, about) = describe(variable, loaded.files.len(), filter);
        if filter.shows(part) {
            parts[part].items.push((variable.name.clone(), about));
        }
    }
    let shown: usize = parts.iter().map(|part| part.items.len()).sum();
    let all = loaded.variables.len();
    let count = if shown == all {
        plural(all, "variable")
    } else {
        format!("{shown} of {}", plural(all, "variable"))
    };
    let from = match loaded.files.as_slice() {
        [] => String::new(),
        files => {
            let files: Vec<&str> = files.iter().map(String::as_str).collect();
            format!(" from {}", filter.list(&files))
        }
    };
    let heading = format!("{}: {count}{from}.", loaded.env);
    let elsewhere = loaded.workspace.as_ref();
    let elsewhere = elsewhere.and_then(|workspace| other_apps(workspace, &loaded.files, filter));
    render(&heading, &parts, &elsewhere.unwrap_or_default(), filter)
}

/// Where a variable belongs in [`SORTS`], and what its value looks like.
fn describe(variable: &Variable, files: usize, filter: &Filter) -> (usize, String) {
    let (name, value) = (&variable.name, &variable.value);
    let shape = variable.shape();
    let held = variable.secrets_from().into_iter();
    let held: Vec<&str> = held.filter(|it| it != name).collect();
    // What `agent status` counts as a secret is one here too.
    let is_secret = !held.is_empty()
        || shape.kind == ShapeKind::Secret
        || is_secret_name(name)
        || is_sensitive(name, value);
    let part = match shape.kind {
        ShapeKind::Empty => 2,
        _ if is_secret => 0,
        _ => 1,
    };
    // The title says it already.
    let about = if part == 2 {
        String::new()
    } else {
        Theme::plain().paint(&why::describe(&shape))
    };
    let mut more = Vec::new();
    if filter.details && part != 2 && !about.ends_with(" long") {
        more.push(format!("{} long", shape.length));
    }
    if shape.public {
        more.push("public".to_owned());
    }
    if !held.is_empty() {
        more.push(format!("has the secret of {}", filter.list(&held)));
    }
    if filter.details {
        more.push(format!("in {}", variable.defined_in.join(", then ")));
    } else if let Some(winner) = variable.defined_in.first().filter(|_| files > 1) {
        more.push(format!("in {winner}"));
    }
    if !about.is_empty() {
        more.insert(0, about);
    }
    (part, more.join(", "))
}

/// Apps with env files that are not among `files`. An agent at the root of a repository has to
/// know that the values of an app are elsewhere.
fn other_apps(workspace: &Workspace, files: &[String], filter: &Filter) -> Option<String> {
    let others = workspace.env_files.iter();
    let others = others.filter(|file| !file.is_example() && !files.contains(&file.path));
    let others = others.filter_map(|file| workspace.app_for_path(&file.path));
    let mut others: BTreeSet<&str> = others.map(label).collect();
    // The files of an app that are for other environments are no news.
    let here = files.iter().filter_map(|file| workspace.env_file(file));
    let here: BTreeSet<&str> = here.map(EnvFile::directory).collect();
    others.retain(|app| *app != "." && !here.contains(app));
    if others.is_empty() {
        return None;
    }
    let others: Vec<&str> = others.into_iter().collect();
    let others = filter.list(&others);
    Some(format!(
        "Other apps with env files: {others}. Use `app` to ask about one."
    ))
}

/// The answer of `env_missing`. `defined` are the names that the environment has, for an
/// environment that does not depend on the app. Without it, every app is asked about the files it
/// loads in development.
pub fn missing(
    project: &Project,
    env: &str,
    defined: Option<&BTreeSet<String>>,
    filter: &Filter,
) -> String {
    let mut parts = missing_parts(project, defined, filter);
    let place = project.app().filter(|_| project.has_many());
    let place = place.map_or_else(String::new, |app| format!(" for {}", label(app)));
    let counts = parts.each_ref().map(|part| part.items.len());
    let count = filter
        .only
        .map_or(counts[0] + counts[1], |only| counts[only]);
    let heading = if count > 0 {
        let count = plural(count, "variable");
        format!("{env}{place}: {count} without a value.")
    } else if let Some(only) = filter.only {
        let sort = NEEDS[only].0;
        format!("{env}{place}: no variable without a value is `{sort}`.")
    } else if filter.names.is_empty() {
        format!("{env}{place}: everything that the code needs has a value.")
    } else {
        format!("{env}{place}: no variable with such a name needs a value.")
    };
    let mut note = String::new();
    let optional = counts[OPTIONAL];
    if let Some(only) = filter.only {
        let others = NEEDS.iter().zip(counts).enumerate();
        let others = others.filter(|(position, (_, count))| *position != only && *count > 0);
        let others = others.map(|(_, ((sort, _), count))| format!("{count} `{sort}`"));
        let others: Vec<String> = others.collect();
        if !others.is_empty() {
            note = format!("Others without a value: {}.", others.join(", "));
        }
    } else if optional > 0 {
        parts[OPTIONAL].items.clear();
        let optional = plural(optional, "optional variable");
        note = format!("Left out: {optional} without a value. `only`: \"optional\" lists them.");
    }
    for (position, part) in parts.iter_mut().enumerate() {
        if !filter.shows(position) {
            part.items.clear();
        }
    }
    render(&heading, &parts, &note, filter)
}

/// What has no value, sorted into [`NEEDS`].
fn missing_parts(
    project: &Project,
    defined: Option<&BTreeSet<String>>,
    filter: &Filter,
) -> [Part; 4] {
    let args = ScanArgs {
        names: filter.names.clone(),
        ..ScanArgs::default()
    };
    let read = scan::collect(project, &args, &values::in_process_env).variables;
    // Nobody has to set `NODE_ENV`, although an app may have a value of its own for it.
    let is_yours = |variable: &ScannedVariable| automatic::set_by(&variable.name).is_none();
    let is_missing = |variable: &&ScannedVariable| match defined {
        _ if !is_yours(variable) => false,
        None => variable.status.lacks_a_value(),
        Some(defined) => {
            let is_wanted = variable.status.lacks_a_value() || !variable.set_in.is_empty();
            is_wanted && !variable.in_shell && !defined.contains(&variable.name)
        }
    };
    let open: Vec<&ScannedVariable> = read.iter().filter(is_missing).collect();
    let names: BTreeSet<String> = open.iter().map(|variable| variable.name.clone()).collect();
    let mut needs = project.inventory.needs(&names);

    let mut parts = NEEDS.map(|(_, title)| Part {
        title,
        items: Vec::new(),
    });
    for variable in open {
        let need = needs.remove(&variable.name).filter(|need| need.required);
        let need = need.map(|need| format!("{}:{}", need.file, need.line));
        let part = match &need {
            Some(_) => 0,
            None if variable.optional => OPTIONAL,
            None => 1,
        };
        let about = usage(project, variable, need, defined.is_none(), filter);
        parts[part].items.push((variable.name.clone(), about));
    }
    let args = ScanArgs {
        unused: true,
        ..args
    };
    let unused = scan::collect(project, &args, &|_| false).variables;
    let only_listed = unused.into_iter().filter(|variable| match defined {
        _ if !is_yours(variable) => false,
        None => variable.set_in.is_empty(),
        Some(defined) => variable.documented && !defined.contains(&variable.name),
    });
    parts[3].items = only_listed
        .map(|variable| (variable.name, String::new()))
        .collect();
    parts
}

/// Where the code reads a variable, and for which apps.
fn usage(
    project: &Project,
    variable: &ScannedVariable,
    need: Option<String>,
    is_by_app: bool,
    filter: &Filter,
) -> String {
    let places = variable.usages.iter();
    let places = places.map(|usage| format!("{}:{}", usage.file, usage.line));
    // The place where the code stops says most.
    let mut places: Vec<String> = need.into_iter().chain(places).collect();
    let mut seen = BTreeSet::new();
    places.retain(|place| seen.insert(place.clone()));
    let mut about = if filter.details {
        let places: Vec<&str> = places.iter().map(String::as_str).collect();
        filter.list(&places)
    } else {
        let more = match places.len() {
            0 | 1 => String::new(),
            count => format!(" and {} more", count - 1),
        };
        places
            .first()
            .map_or_else(String::new, |first| first.clone() + &more)
    };
    if project.has_many() && project.app().is_none() {
        let lacking = variable.apps.iter();
        let lacking = lacking.filter(|app| !is_by_app || app.source.is_none());
        let lacking: Vec<&str> = lacking.map(|app| app.app.as_str()).collect();
        if !lacking.is_empty() {
            let _ = write!(about, ", for {}", filter.list(&lacking));
        }
    }
    if is_by_app && !variable.set_in.is_empty() {
        let files: Vec<&str> = variable.set_in.iter().map(|it| it.file.as_str()).collect();
        let _ = write!(about, ", only set in {}", filter.list(&files));
    }
    about
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use envsift_core::inventory::Inventory;

    use super::*;
    use crate::broker::fakes::Fakes;
    use crate::broker::policy::Policy;

    /// A secret, in two parts.
    const SESSION: [&str; 2] = ["v8Kq2Lm9", "Xw4Rt7Yp"];

    fn part(title: &'static str, count: usize) -> Part {
        let item = |n| (format!("{}_{n:03}", title.to_uppercase()), "x".repeat(60));
        Part {
            title,
            items: (0..count).map(item).collect(),
        }
    }

    #[test]
    fn an_answer_never_gets_too_long() {
        let filter = Filter::default();
        // Everything fits.
        let text = render("dev: 5", &[part("a", 2), part("b", 3)], "", &filter);
        assert!(text.starts_with("dev: 5\n\na (2)\n  A_000: xx"), "{text}");
        assert!(!text.contains("Names only"), "{text}");
        // The first part says more, the second still has every name.
        let text = render("dev", &[part("a", 5), part("b", 200)], "", &filter);
        assert!(text.contains("  A_004: xx"), "{text}");
        assert!(text.contains("b (200): B_000, B_001, "), "{text}");
        assert!(text.contains("B_199\n"), "{text}");
        assert!(text.contains("Names only"), "{text}");
        assert!(text.len() <= SHORT, "{}", text.len());
        // Not even the names fit.
        for count in [600, 5000] {
            let parts = [part("a", count), part("b", count)];
            let text = render("dev", &parts, "a note", &filter);
            assert!(text.len() <= SHORT, "{}", text.len());
            assert!(text.contains(" more\n"), "{text}");
            assert!(text.contains("a note"), "{text}");
        }
        let details = Filter {
            details: true,
            ..Filter::default()
        };
        let text = render("dev", &[part("a", 200)], "", &details);
        assert!(text.contains("  A_199: xx"), "{text}");
    }

    /// Two apps with env files of their own.
    fn repository() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write(".git/HEAD", "ref: refs/heads/main\n");
        write("package.json", r#"{ "workspaces": ["apps/*"] }"#);
        let next = r#"{ "name": "web", "dependencies": { "next": "16.0.0" } }"#;
        write("apps/web/package.json", next);
        let api = r#"{ "name": "api", "scripts": { "start": "node index.js" } }"#;
        write("apps/api/package.json", api);
        write("apps/web/.env", "API_URL=http://localhost:4000\nEMPTY=\n");
        let session = format!("SESSION_SECRET={}\n", SESSION.concat());
        write("apps/web/.env.local", &session);
        write("apps/api/.env", "PORT=4000\n");
        write("apps/web/.env.example", "SESSION_SECRET=\nOLD_NAME=\n");
        let web = "const url = process.env.API_URL;\nconst id = process.env.TENANT_ID;\n\
                   const size = process.env.PAGE_SIZE || '20';\n";
        write("apps/web/app/page.ts", web);
        let api = "if (!process.env.TOKEN_KEY) {\n  throw new Error('TOKEN_KEY is missing');\n}\n\
                   const url = process.env.API_URL;\n";
        write("apps/api/index.js", api);
        dir
    }

    fn describe_in(folder: &Path, filter: &Filter) -> String {
        described(&values::from_files(folder, "development").unwrap(), filter)
    }

    #[test]
    fn describes_the_variables_of_an_app() {
        let dir = repository();
        let web = dir.path().join("apps/web");
        let text = describe_in(&web, &Filter::default());
        assert!(
            text.contains("3 variables from apps/web/.env.local"),
            "{text}"
        );
        assert!(text.contains("Secrets (1)\n  SESSION_SECRET: "), "{text}");
        assert!(text.contains("  API_URL: URL on localhost"), "{text}");
        assert!(text.contains("Without a value (1)\n  EMPTY: "), "{text}");
        assert!(!text.contains(SESSION[0]), "{text}");
        assert!(
            text.contains("Other apps with env files: apps/api."),
            "{text}"
        );

        let filter = Filter {
            only: Some(1),
            ..Filter::default()
        };
        let text = describe_in(&web, &filter);
        assert!(text.contains("1 of 3 variables"), "{text}");
        assert!(!text.contains("SESSION_SECRET"), "{text}");
        let filter = Filter {
            names: vec!["session".into()],
            details: true,
            ..Filter::default()
        };
        let text = describe_in(&web, &filter);
        assert!(text.contains("16 long, in apps/web/.env.local"), "{text}");
        assert!(!text.contains("API_URL"), "{text}");

        // At the root there is nothing, but the answer says where to look.
        let text = describe_in(dir.path(), &Filter::default());
        assert!(text.starts_with("development: 0 variables."), "{text}");
        assert!(text.contains("apps/api, apps/web"), "{text}");
    }

    #[test]
    fn counts_the_same_secrets_as_the_status() {
        let dir = tempfile::tempdir().unwrap();
        let key = SESSION.concat();
        let names = ["ACME_CREDENTIAL_ENCRYPTION_KEY", "ACME_ENCRYPTION_KEY"];
        let lines = names.map(|name| format!("{name}={key}\n")).concat();
        fs::write(dir.path().join(".env"), lines + "PORT=3000\n").unwrap();
        let loaded = values::from_files(dir.path(), "development").unwrap();
        let fakes = Fakes::plan(&loaded.variables, &Policy::default(), &[]);
        assert_eq!(fakes.real, names);
        let text = described(&loaded, &Filter::default());
        assert!(text.contains("Secrets (2)\n  ACME_CREDENTIAL_"), "{text}");
        assert!(text.contains("Configuration (1)\n  PORT: "), "{text}");
    }

    #[test]
    fn variables_that_tools_set_are_not_missing() {
        let dir = repository();
        for app in ["api", "web"] {
            let code = dir.path().join("apps").join(app).join("mode.js");
            fs::write(code, "console.log(process.env.NODE_ENV);\n").unwrap();
        }
        // Only one of the two has it.
        fs::write(dir.path().join("apps/api/.env"), "NODE_ENV=test\n").unwrap();
        let project = Project::whole(Inventory::read(dir.path()).unwrap());
        let production = BTreeSet::new();
        for defined in [None, Some(&production)] {
            let text = missing(&project, "development", defined, &Filter::default());
            assert!(text.contains("TENANT_ID"), "{text}");
            assert!(!text.contains("NODE_ENV"), "{text}");
        }
    }

    #[test]
    fn says_whose_secret_a_value_has() {
        let dir = tempfile::tempdir().unwrap();
        let session = SESSION.concat();
        let text = format!("NOTE=\"key: ${{SESSION_SECRET}}\"\nSESSION_SECRET={session}\n");
        fs::write(dir.path().join(".env"), text).unwrap();
        // It fills in references.
        let package = r#"{ "dependencies": { "next": "16.0.0" } }"#;
        fs::write(dir.path().join("package.json"), package).unwrap();
        let text = describe_in(dir.path(), &Filter::default());
        assert!(text.contains("Secrets (2)\n  NOTE: "), "{text}");
        assert!(text.contains("has the secret of SESSION_SECRET"), "{text}");
        assert!(!text.contains(SESSION[0]), "{text}");
    }

    #[test]
    fn missing_variables_belong_to_an_app() {
        let dir = repository();
        let project = Project::whole(Inventory::read(dir.path()).unwrap());
        let ask = |filter: &Filter| missing(&project, "development", None, filter);
        let text = ask(&Filter::default());
        let required = "stops without these (1)\n  TOKEN_KEY: apps/api/index.js:";
        assert!(text.contains(required), "{text}");
        assert!(
            text.contains("  TENANT_ID: apps/web/app/page.ts:2, for apps/web\n"),
            "{text}"
        );
        // The web app has it, the API does not.
        let partly = "  API_URL: apps/api/index.js:4 and 1 more, for apps/api, only set in \
                      apps/web/.env\n";
        assert!(text.contains(partly), "{text}");
        assert!(
            !text.contains("PAGE_SIZE") && !text.contains("SESSION_SECRET"),
            "{text}"
        );
        assert!(text.contains("Left out: 1 optional variable"), "{text}");
        assert!(text.contains("OLD_NAME"), "{text}");

        let optional = Filter {
            only: Some(OPTIONAL),
            ..Filter::default()
        };
        let text = ask(&optional);
        assert!(
            text.contains("PAGE_SIZE") && !text.contains("TOKEN_KEY"),
            "{text}"
        );

        // Nothing of that sort, but something else.
        let filter = Filter {
            names: vec!["TENANT".into()],
            only: Some(0),
            ..Filter::default()
        };
        let text = ask(&filter);
        let expected = "development: no variable without a value is `required`.\n\n\
                        Others without a value: 1 `unclear`.";
        assert_eq!(text, expected);
        let required = Filter {
            only: Some(0),
            ..Filter::default()
        };
        let text = ask(&required);
        assert!(text.starts_with("development: 1 variable "), "{text}");
        assert!(text.contains("  TOKEN_KEY: "), "{text}");

        // An environment that is the same for every app.
        let defined = BTreeSet::from(["TOKEN_KEY".to_owned(), "TENANT_ID".to_owned()]);
        let text = missing(&project, "production", Some(&defined), &Filter::default());
        assert!(
            text.starts_with("production: 1 variable without a value."),
            "{text}"
        );
        assert!(
            text.contains("API_URL") && !text.contains("TENANT_ID"),
            "{text}"
        );
    }
}
