//! The screens. Each one keeps its own state, turns keys into an
//! [`Action`](super::app::Action) and draws itself.

pub mod agents;
pub mod home;
pub mod variables;

use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::look::Step;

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
