//! One line of typed text. What is typed can be a secret, so it is wiped from memory and can be
//! shown as dots.

use ratatui_crossterm::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use zeroize::Zeroizing;

use crate::ui::{Text, strong};

/// Longest text. Certificates fit; a pasted video does not.
const MAX_CHARS: usize = 64 * 1024;

/// The text and the place of the cursor.
#[derive(Clone, Default)]
pub struct Input {
    text: Zeroizing<String>,
    /// In characters.
    cursor: usize,
}

impl Input {
    /// Starts with a text and the cursor behind it.
    pub fn new(text: Zeroizing<String>) -> Self {
        Self {
            cursor: text.chars().count(),
            text,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The byte where the character at `index` starts.
    fn byte(&self, index: usize) -> usize {
        let mut starts = self.text.char_indices().map(|(at, _)| at);
        starts.nth(index).unwrap_or(self.text.len())
    }

    /// Inserts text at the cursor. A line break at the end comes from copying, not from the
    /// value.
    pub fn insert(&mut self, text: &str) {
        let text = text.trim_end_matches(['\r', '\n']);
        let room = MAX_CHARS.saturating_sub(self.text.chars().count());
        let end = text
            .char_indices()
            .nth(room)
            .map_or(text.len(), |(at, _)| at);
        // Terminals send a carriage return for a pasted line break.
        let text = Zeroizing::new(text[..end].replace("\r\n", "\n").replace('\r', "\n"));
        let at = self.byte(self.cursor);
        // A new string, so that growing leaves no copy behind.
        let mut longer = Zeroizing::new(String::with_capacity(self.text.len() + text.len()));
        longer.push_str(&self.text[..at]);
        longer.push_str(&text);
        longer.push_str(&self.text[at..]);
        self.cursor += text.chars().count();
        self.text = longer;
    }

    /// Handles a key. Returns whether it was one for editing text.
    pub fn key(&mut self, key: KeyEvent) -> bool {
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        // Windows reports both for AltGr, which types `@` and more on many keyboards.
        let control = key.modifiers.contains(KeyModifiers::CONTROL) && !alt;
        let alt = alt && !key.modifiers.contains(KeyModifiers::CONTROL);
        let length = self.text.chars().count();
        match key.code {
            KeyCode::Char('u') if control => self.clear(),
            KeyCode::Char('w') if control => self.remove_word(),
            KeyCode::Char('a') if control => self.cursor = 0,
            KeyCode::Char('e') if control => self.cursor = length,
            KeyCode::Char(_) if control || alt => return false,
            KeyCode::Char(c) => self.insert(c.encode_utf8(&mut [0; 4])),
            KeyCode::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                self.remove();
            }
            KeyCode::Backspace => {}
            KeyCode::Delete => self.remove(),
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(length),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = length,
            _ => return false,
        }
        true
    }

    fn remove(&mut self) {
        let at = self.byte(self.cursor);
        if at < self.text.len() {
            self.text.remove(at);
        }
    }

    fn remove_word(&mut self) {
        let before: Vec<char> = self.text.chars().take(self.cursor).collect();
        let is_space = |c: &&char| c.is_whitespace();
        let spaces = before.iter().rev().take_while(is_space).count();
        let letters = before.iter().rev().skip(spaces);
        let letters = letters.take_while(|c| !c.is_whitespace()).count();
        for _ in 0..spaces + letters {
            self.cursor -= 1;
            self.remove();
        }
    }

    /// The part around the cursor that fits in `width` columns, and the column of the cursor.
    /// `dots` hides the characters.
    pub fn shown(&self, width: usize, dots: bool) -> (Text, usize) {
        let draw = |c: char| match c {
            _ if dots => Text::from("•"),
            '\n' => Text::from("⏎"),
            c => Text::from(c.to_string()),
        };
        // The cursor needs a cell of its own at the end.
        let room = width.saturating_sub(1);
        let before = self.text.chars().take(self.cursor);
        let before: Vec<Text> = before.map(draw).collect();
        let mut column = 0;
        let mut first = before.len();
        while first > 0 && column + before[first - 1].width() <= room {
            first -= 1;
            column += before[first].width();
        }
        let mut shown = String::new();
        let from = self.text.chars().skip(first);
        let mut used = 0;
        for piece in from {
            let piece = if dots { '•' } else { piece };
            let piece = if piece == '\n' { '⏎' } else { piece };
            used += Text::from(piece.to_string()).width();
            if used > width {
                break;
            }
            shown.push(piece);
        }
        (strong(&shown), column)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Theme;

    fn input(text: &str) -> Input {
        Input::new(Zeroizing::new(text.to_owned()))
    }

    fn press(input: &mut Input, code: KeyCode) -> bool {
        input.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn shown(input: &Input, width: usize, dots: bool) -> (String, usize) {
        let (text, column) = input.shown(width, dots);
        (Theme::plain().paint(&text), column)
    }

    #[test]
    fn edits_in_the_middle() {
        let mut input = input("nam=");
        press(&mut input, KeyCode::Left);
        press(&mut input, KeyCode::Char('é'));
        assert_eq!(input.text(), "namé=");
        press(&mut input, KeyCode::Backspace);
        press(&mut input, KeyCode::Delete);
        press(&mut input, KeyCode::Delete);
        assert_eq!(input.text(), "nam");
        press(&mut input, KeyCode::Home);
        press(&mut input, KeyCode::Backspace);
        press(&mut input, KeyCode::Char('x'));
        assert_eq!(input.text(), "xnam");
        assert!(!press(&mut input, KeyCode::Enter));
    }

    #[test]
    fn control_keys_edit_and_never_type() {
        let mut input = input("one two  ");
        let control = |code| KeyEvent::new(KeyCode::Char(code), KeyModifiers::CONTROL);
        assert!(input.key(control('w')));
        assert_eq!(input.text(), "one ");
        assert!(!input.key(control('s')));
        let at = KeyModifiers::CONTROL | KeyModifiers::ALT;
        assert!(input.key(KeyEvent::new(KeyCode::Char('@'), at)));
        assert_eq!(input.text(), "one @");
        assert!(input.key(control('u')));
        assert_eq!((input.text(), input.cursor), ("", 0));
    }

    #[test]
    fn pastes_without_the_last_line_break() {
        let mut input = input("");
        input.insert("-----BEGIN-----\r\nabc\r-----END-----\r\n");
        assert_eq!(input.text(), "-----BEGIN-----\nabc\n-----END-----");
        assert_eq!(
            shown(&input, 80, false).0,
            "-----BEGIN-----⏎abc⏎-----END-----"
        );
    }

    #[test]
    fn keeps_the_cursor_visible() {
        let mut input = input("abcdefgh");
        assert_eq!(shown(&input, 5, false), ("efgh".to_owned(), 4));
        assert_eq!(shown(&input, 5, true), ("••••".to_owned(), 4));
        press(&mut input, KeyCode::Home);
        assert_eq!(shown(&input, 5, false), ("abcde".to_owned(), 0));
        assert_eq!(shown(&input, 40, false), ("abcdefgh".to_owned(), 0));
    }
}
