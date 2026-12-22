//! The screens. Each one keeps its own state, turns keys into an
//! [`Action`](super::app::Action) and draws itself.

pub mod agents;
pub mod home;
pub mod leaks;
pub mod trace;
pub mod variables;

use ratatui_core::layout::Rect;
use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::input::Input;
use super::look::{Canvas, Step};
use crate::ui::accent;

/// From this width on details are next to a list instead of below it.
const WIDE: u16 = 110;

/// Fewest lines of a list with details below it.
const LIST: u16 = 8;

/// The move in a list that a key stands for.
pub fn step_for(key: KeyEvent) -> Option<Step> {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Up | KeyCode::Char('k') if !control => Some(Step::Up),
        KeyCode::Down | KeyCode::Char('j') if !control => Some(Step::Down),
        KeyCode::Char('u') if control => Some(Step::PageUp),
        KeyCode::Char('d') if control => Some(Step::PageDown),
        KeyCode::PageUp => Some(Step::PageUp),
        KeyCode::PageDown => Some(Step::PageDown),
        KeyCode::Home => Some(Step::First),
        KeyCode::End => Some(Step::Last),
        _ => None,
    }
}

/// The part of a screen for a list, and the one for more about the selected row: next to the
/// list in a wide window, else `height` lines below it. `None` when the window is too small.
fn split(area: Rect, height: u16) -> (Rect, Option<Rect>) {
    let (list, details) = if area.width >= WIDE {
        let width = area.width * 3 / 5;
        let x = area.x + width;
        let right = area.width - width;
        (
            Rect { width, ..area },
            Rect {
                x,
                width: right,
                ..area
            },
        )
    } else if area.height >= height + LIST {
        let above = area.height - height;
        let y = area.y + above;
        (
            Rect {
                height: above,
                ..area
            },
            Rect { y, height, ..area },
        )
    } else {
        return (area, None);
    };
    (list, Some(details))
}

/// Draws what is searched for into the first line of `area`.
fn search_line(canvas: &mut Canvas<'_, '_>, area: Rect, query: &Input, is_typing: bool) {
    canvas.text(area, 0, &accent("/ "));
    let mut field = area;
    field.x += 2;
    field.width = field.width.saturating_sub(2);
    let (shown, column) = query.shown(usize::from(field.width), false);
    canvas.text(field, 0, &shown);
    if is_typing {
        canvas.cursor(field, column, 0);
    }
}
