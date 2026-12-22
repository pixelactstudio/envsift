//! Leaks: secrets that lie around on this machine, and the ones AI tools have seen.
//!
//! Nothing is read before the person asks for it, because it looks through their home folder. A
//! secret is only ever shown masked.

use ratatui_core::layout::Rect;
use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent};

use super::{split, step_for};
use crate::commands::exposed::{not_checked, place_lines, seen_by_ai};
use crate::error::CliError;
use crate::ops::ai::Tool;
use crate::ops::exposed::{Exposed, Exposure, Location, Skipped, Source, places};
use crate::ops::home_dir;
use crate::tui::app::{Action, Effect};
use crate::tui::look::{Canvas, List, ListId, Rows, behind, cells, ends, focus};
use crate::tui::project::tone;
use crate::ui::{
    Block, Pairs, Text, Tone, accent, bad, bar, dim, good, mark, plural, score, strong, warn,
};

/// Lines of the details below the list, with the border.
const DETAILS: u16 = 9;

/// Something new about leaks.
pub enum News {
    /// How much of the AI files was read, in percent.
    Progress(u8),
    Found(Result<Box<Exposed>, CliError>),
}

#[derive(Debug, Default)]
enum State {
    /// Nobody asked yet.
    #[default]
    Idle,
    /// The percentage is only known while AI files are read.
    Looking(Option<u8>),
    Found(Box<Exposed>),
}

/// The state of the screen.
#[derive(Debug, Default)]
pub struct Leaks {
    state: State,
    list: List,
    /// Every place of the selected secret, instead of the list.
    places: Option<List>,
    /// Whether what the search left out is on the screen instead of the list.
    has_left_out: bool,
}

impl Leaks {
    /// Takes in news. Returns an error to show.
    pub fn receive(&mut self, news: News) -> Option<CliError> {
        self.state = match news {
            News::Progress(percent) => State::Looking(Some(percent)),
            News::Found(Ok(mut found)) => {
                self.list = List::default();
                // An AI got it and it still works: nothing is more urgent.
                let urgency = |it: &Exposure| (is_in_place(it), !is_urgent(it), !seen_by_ai(it));
                found.exposures.sort_by_key(urgency);
                State::Found(found)
            }
            News::Found(Err(error)) => {
                self.state = State::Idle;
                return Some(error);
            }
        };
        None
    }

    fn found(&self) -> &[Exposure] {
        match &self.state {
            State::Found(result) => &result.exposures,
            State::Idle | State::Looking(_) => &[],
        }
    }

    fn selected(&self) -> Option<&Exposure> {
        self.found().get(self.list.at)
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Action> {
        if matches!(self.state, State::Looking(_)) || std::mem::take(&mut self.has_left_out) {
            return None;
        }
        if let Some(step) = step_for(key) {
            let count = self.selected().map_or(0, |it| it.locations.len());
            let secrets = self.found().len();
            match &mut self.places {
                Some(places) => places.step(step, count),
                None => self.list.step(step, secrets),
            }
            return None;
        }
        match key.code {
            KeyCode::Esc => self.places = None,
            KeyCode::Char('r') => return Some(self.look()),
            KeyCode::Char('n') if self.places.is_none() => {
                let State::Found(result) = &self.state else {
                    return None;
                };
                self.has_left_out = !result.exposures.is_empty() && !is_complete(result);
            }
            KeyCode::Enter if self.found().is_empty() => return Some(self.look()),
            KeyCode::Enter if self.places.is_none() => self.places = Some(List::default()),
            KeyCode::Enter | KeyCode::Char('o') => return self.open(),
            KeyCode::Char('d') => {
                let url = self.selected()?.revoke_url.clone();
                return Some(match url {
                    Some(url) => Action::Effect(Effect::Browse(url)),
                    None => Action::Notice("No web page is known for it."),
                });
            }
            _ => {}
        }
        None
    }

    fn look(&mut self) -> Action {
        self.state = State::Looking(None);
        self.places = None;
        Action::Effect(Effect::FindLeaks)
    }

    /// Opens the selected place, or the first one, in the editor.
    fn open(&self) -> Option<Action> {
        let at = self.places.map_or(0, |places| places.at);
        let place = self.selected()?.locations.get(at)?;
        let Some(line) = place.line else {
            return Some(Action::Notice("That is not a text file."));
        };
        let file = absolute(&place.path);
        Some(Action::Effect(Effect::Edit { file, line }))
    }

    /// Selects what was clicked. A second click opens it.
    pub fn click(&mut self, list: ListId, row: usize) -> Option<Action> {
        let selected = match (list, &mut self.places) {
            (ListId::Places, Some(places)) => places,
            (ListId::Leaks, None) => &mut self.list,
            _ => return None,
        };
        let was_selected = selected.at == row;
        selected.at = row;
        if !was_selected {
            return None;
        }
        if self.places.is_some() {
            return self.open();
        }
        self.places = Some(List::default());
        None
    }

    /// The keys for the bottom line.
    pub fn keys(&self) -> Vec<(&'static str, &'static str)> {
        match &self.state {
            State::Looking(_) => Vec::new(),
            State::Idle => vec![("↵", "look for them")],
            State::Found(found) if found.exposures.is_empty() => vec![("r", "look again")],
            State::Found(_) if self.has_left_out => vec![("esc", "back")],
            State::Found(found) => {
                let mut keys = if self.places.is_some() {
                    vec![("↵", "open"), ("esc", "back")]
                } else {
                    vec![("↵", "every place")]
                };
                let secret = self.selected();
                if secret.is_some_and(|it| it.revoke_url.is_some()) {
                    keys.push(("d", "where to rotate it"));
                }
                if self.places.is_some() {
                    return keys;
                }
                if !is_complete(found) {
                    keys.push(("n", "not checked"));
                }
                keys.push(("r", "look again"));
                keys
            }
        }
    }

    /// One or two words for Home.
    pub fn summary(&self) -> Text {
        match &self.state {
            State::Idle => dim("not checked"),
            State::Looking(_) => dim("looking"),
            State::Found(found) => match outside(found) {
                0 if found.ignored > 0 && is_complete(found) => {
                    dim(format!("{} ignored", found.ignored))
                }
                0 if is_complete(found) => good("none found"),
                0 => warn("not all checked"),
                count => bad(format!("{count} found")),
            },
        }
    }

    pub fn draw(&mut self, canvas: &mut Canvas<'_, '_>, area: Rect) {
        let State::Found(result) = &self.state else {
            let inner = canvas.panel(area, &Text::from("Leaks"), &Text::new(), focus(true));
            canvas.lines(inner, &self.before(usize::from(inner.width)));
            return;
        };
        let Some(exposure) = result.exposures.get(self.list.at) else {
            let inner = canvas.panel(area, &Text::from("Leaks"), &Text::new(), focus(true));
            canvas.lines(inner, &nothing(result, usize::from(inner.width)));
            return;
        };
        if self.has_left_out {
            let title = Text::from("Not checked");
            let inner = canvas.panel(area, &title, &Text::new(), focus(true));
            canvas.lines(inner, &left_out(result, usize::from(inner.width)));
            return;
        }
        if let Some(list) = &mut self.places {
            let note = dim(places(exposure.locations.len()));
            let inner = canvas.panel(area, &strong(&exposure.label), &note, focus(true));
            let rows = Rows {
                count: exposure.locations.len(),
                height: 1,
                draw: &|row, width| vec![place_line(&exposure.locations[row], width)],
            };
            canvas.list(inner, list, ListId::Places, true, &rows);
            return;
        }
        let (above, details) = split(area, DETAILS);
        let inner = canvas.panel(above, &Text::from("Leaks"), &Text::new(), focus(true));
        let width = usize::from(inner.width);
        let mut head = headline(result, width);
        head.push(Text::new());
        canvas.lines(inner, &head);
        let used = cells(head.len());
        let list = Rect {
            y: inner.y + used,
            height: inner.height.saturating_sub(used),
            ..inner
        };
        let rows = Rows {
            count: result.exposures.len(),
            height: 2,
            draw: &|row, width| leak_lines(&result.exposures[row], width),
        };
        canvas.list(list, &mut self.list, ListId::Leaks, true, &rows);
        if let Some(below) = details {
            let title = strong(&exposure.label);
            let inner = canvas.panel(below, &title, &dim(&exposure.masked), focus(false));
            canvas.lines(inner, &details_of(exposure, usize::from(inner.width)));
        }
    }

    /// What stands there before there is a result.
    fn before(&self, width: usize) -> Vec<Text> {
        let mut lines = vec![Text::new()];
        match self.state {
            State::Looking(Some(percent)) => {
                lines.push(strong("Reading what AI tools kept"));
                lines.push(Text::new());
                let meter = bar(usize::from(percent), 100, Tone::Accent);
                lines.push(meter + format!(" {percent}%"));
            }
            State::Looking(None) => lines.push(strong("Looking for secrets…")),
            State::Idle | State::Found(_) => {
                lines.push(strong("Secrets that lie around on this machine"));
                let about = "envsift looks in your env files, shell history and tool configs, and \
                             in what AI tools kept of your chats. It only reads, and nothing \
                             leaves this machine.";
                lines.extend(dim(about).wrap(width));
                lines.push(Text::new());
                lines.push(accent("↵") + " look for them");
            }
        }
        lines
    }
}

/// What stands there when no secret was found. Only a complete search gets a check mark.
fn nothing(result: &Exposed, width: usize) -> Vec<Text> {
    let title = if is_complete(result) {
        good("✓ ") + strong("No exposed secrets found")
    } else {
        warn("! ") + strong("No exposed secrets found in what could be read")
    };
    let looked = dim(format!("  Looked at {}.", plural(result.files, "file")));
    let mut lines = vec![Text::new(), title, looked];
    lines.extend(on_purpose(result));
    lines.extend(left_out(result, width));
    lines
}

/// Says what a person chose to leave out, so that it is not forgotten.
fn on_purpose(result: &Exposed) -> Option<Text> {
    let secrets = plural(result.ignored, "ignored secret");
    (result.ignored > 0).then(|| dim(format!("  Left out: {secrets}.")))
}

/// Whether the search could look at everything.
fn is_complete(result: &Exposed) -> bool {
    result.ai.unreadable.is_empty() && result.skipped == Skipped::default()
}

/// Says that envsift could not read everything, so that nobody takes silence for an answer.
fn unread(result: &Exposed, width: usize) -> Vec<Text> {
    let stores = result.ai.unreadable.len();
    let stores = (stores > 0).then(|| {
        let stores = plural(stores, "store");
        format!("Not checked: {stores} of AI tools that envsift cannot read.")
    });
    let lines = stores.into_iter().chain(not_checked(result.skipped));
    lines
        .flat_map(|line| behind(&Text::from("  "), &warn(line), width))
        .collect()
}

/// The same with the paths, as many as the search names.
fn left_out(result: &Exposed, width: usize) -> Vec<Text> {
    let mut lines = unread(result, width);
    let named = &result.skipped_paths;
    let paths = result.ai.unreadable.iter().chain(named);
    lines.extend(paths.map(|path| dim(format!("  {path}")).shorten_path(width)));
    let count = result.skipped.too_large + result.skipped.unreadable;
    if count > named.len() {
        lines.push(dim(format!("  and {} more", count - named.len())));
    }
    lines
}

/// How many secrets there are and what is worst about them.
fn headline(result: &Exposed, width: usize) -> Vec<Text> {
    let found = outside(result);
    let first = match found {
        0 if is_complete(result) => good("✓ ") + strong("No secret outside of your env files"),
        0 => warn("! ") + strong("No secret outside of your env files in what could be read"),
        _ => {
            let line = bad("✗ ") + strong(plural(found, "secret")) + " outside of your env files";
            let bar = score(result.score.value);
            let is_wide = line.width() + bar.width() < width;
            let short = dim(format!("{}/100", result.score.value));
            ends(&line, if is_wide { bar } else { short }, width)
        }
    };
    let mut lines = vec![first.shorten(width)];
    let count = |is: fn(&Exposure) -> bool| result.exposures.iter().filter(|it| is(it)).count();
    let (seen, urgent) = (count(seen_by_ai), count(is_urgent));
    if urgent > 0 {
        let line =
            format!("{seen} went to an AI, {urgent} of them still in use. Rotate those first.");
        lines.extend(behind(&Text::from("  "), &bad(line), width));
    } else if seen > 0 {
        lines.push(dim(format!(
            "  {seen} went to an AI, none is in your env files any more."
        )));
    }
    let kept = result.exposures.len() - found;
    if kept > 0 {
        let more = if found > 0 { " more" } else { "" };
        lines.push(dim(format!("  {kept}{more} only in env files.")));
    }
    lines.extend(on_purpose(result));
    lines.extend(unread(result, width));
    lines
}

/// Whether only env files have it, which is where a secret belongs.
fn is_in_place(exposure: &Exposure) -> bool {
    let mut places = exposure.locations.iter();
    places.all(|place| place.source == Source::EnvFile)
}

/// How many secrets are somewhere else than in an env file.
fn outside(result: &Exposed) -> usize {
    let exposures = result.exposures.iter();
    exposures.filter(|it| !is_in_place(it)).count()
}

/// Whether an AI got it in a chat and an env file still has it.
fn is_urgent(exposure: &Exposure) -> bool {
    seen_by_ai(exposure) && !exposure.in_use.is_empty()
}

/// A secret in the list.
fn leak_lines(exposure: &Exposure, width: usize) -> Vec<Text> {
    let tone = if is_in_place(exposure) {
        Tone::Dim
    } else {
        tone(exposure.severity)
    };
    let title = mark(tone) + " " + strong(&exposure.label);
    let mut about = dim(format!("  {}", exposure.masked));
    let tools = tools(exposure);
    if !tools.is_empty() {
        about += bad(format!("  seen by {tools}"));
    }
    if !exposure.in_use.is_empty() && !is_in_place(exposure) {
        about += dim("  still in use");
    }
    let note = if is_urgent(exposure) {
        bad("rotate first")
    } else {
        dim(places(exposure.locations.len()))
    };
    vec![ends(&title, note, width), about.shorten(width)]
}

/// The AI tools whose chats have it.
fn tools(exposure: &Exposure) -> String {
    let tools = exposure.seen_by().into_iter().map(Tool::name);
    tools.collect::<Vec<_>>().join(", ")
}

fn details_of(exposure: &Exposure, width: usize) -> Vec<Text> {
    let mut pairs = Pairs::new();
    pairs.row("Do", exposure.action.as_str());
    if let Some(day) = &exposure.ignored_on {
        let seen = exposure.last_chat().unwrap_or_default();
        pairs.row("Ignored", format!("on {day}, seen again on {seen}"));
    }
    if let Some(first) = exposure.in_use.first() {
        let others = match exposure.in_use.len() {
            1 => Text::new(),
            count => dim(format!(" and {} more", count - 1)),
        };
        pairs.row("In use", Text::from(first) + others);
    }
    for (index, line) in place_lines(&exposure.locations).into_iter().enumerate() {
        let label = if index == 0 { "Found" } else { "" };
        pairs.row(label, line);
    }
    pairs.lines(width)
}

/// A place in the list of all places: the file, and how it got there.
fn place_line(place: &Location, width: usize) -> Text {
    let how = place.seen.as_ref().map(|seen| {
        let how = format!("{}: {}", seen.tool.name(), seen.how.phrase(None));
        dim(how).shorten(width / 2)
    });
    let how = how.unwrap_or_default();
    let room = width.saturating_sub(how.width() + 1);
    ends(&Text::from(place.label()).shorten_path(room), how, width)
}

/// The path of a file that is shown with `~` for the home folder.
fn absolute(path: &str) -> String {
    let home = path.strip_prefix("~/").zip(home_dir(None));
    home.map_or_else(
        || path.to_owned(),
        |(inside, home)| home.join(inside).to_string_lossy().into_owned(),
    )
}
