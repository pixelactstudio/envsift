//! Reads one line, which can be very long, from a terminal that hands over every key.

use std::io;
use std::time::Duration;

use zeroize::Zeroizing;

/// The next key of a paste comes sooner than this, one from a person later.
const PAUSE: Duration = Duration::from_millis(200);

const ESCAPE: u8 = 0x1b;

/// What the terminal sent, `None` when that was nothing in the given time.
type Typed = Option<Zeroizing<Vec<u8>>>;

enum Key<'a> {
    Text(&'a str),
    Enter,
    Erase,
    /// Ctrl-U: clear the whole line.
    Clear,
    /// Ctrl-W: delete the previous word.
    DeleteWord,
    Stop,
    /// The terminal marks where a paste starts (`true`) and ends.
    Paste(bool),
    Other,
}

/// Reads keys up to Enter, and calls `show` when there is something new to see. `None` when the
/// person stopped. `next` waits for more, or for as long as it is told.
///
/// Some terminals do not mark a paste, and then its line breaks look like Enter. The one at its end
/// counts as Enter, and one with more behind it does not.
pub fn read_line(
    mut next: impl FnMut(Option<Duration>) -> io::Result<Typed>,
    show: impl Fn(&str) -> io::Result<()>,
) -> io::Result<Option<Zeroizing<String>>> {
    let mut text = Zeroizing::new(String::new());
    let mut bytes = Zeroizing::new(Vec::<u8>::new());
    let mut is_pasting = false;
    loop {
        let mut used = 0;
        let mut is_entered = false;
        while let Some((key, length)) = first_key(&bytes[used..]) {
            used += length;
            is_entered = false;
            match key {
                Key::Text(new) => text.push_str(new),
                Key::Paste(starts) => is_pasting = starts,
                Key::Enter if is_pasting => text.push('\n'),
                Key::Enter => is_entered = true,
                Key::Stop if !is_pasting => return Ok(None),
                Key::Erase if !is_pasting => {
                    text.pop();
                }
                Key::Clear if !is_pasting => {
                    text.clear();
                }
                Key::DeleteWord if !is_pasting => {
                    let end = text.trim_end_matches(' ').len();
                    let start = text[..end].rfind(' ').map_or(0, |i| i + 1);
                    text.truncate(start);
                }
                Key::Stop | Key::Erase | Key::Clear | Key::DeleteWord | Key::Other => {}
            }
        }
        bytes.drain(..used);
        show(&text)?;

        // Only what comes next says whether this is Enter, or Escape, or the start of more.
        let is_open = !is_pasting && (is_entered || !bytes.is_empty());
        match next(is_open.then_some(PAUSE))? {
            Some(more) => bytes.extend_from_slice(&more),
            None if bytes.first() == Some(&ESCAPE) => return Ok(None),
            None if is_entered && !text.trim().is_empty() => return Ok(Some(text)),
            None => bytes.clear(),
        }
    }
}

/// The first key in `bytes` and its length, `None` when the rest of it did not come yet.
fn first_key(bytes: &[u8]) -> Option<(Key<'_>, usize)> {
    let first = *bytes.first()?;
    let length = match first {
        ESCAPE => return escape(bytes),
        b'\r' | b'\n' => return Some((Key::Enter, 1)),
        0x08 | 0x7f => return Some((Key::Erase, 1)),
        // Ctrl-C and Ctrl-D.
        0x03 | 0x04 => return Some((Key::Stop, 1)),
        // Ctrl-U and Ctrl-W.
        0x15 => return Some((Key::Clear, 1)),
        0x17 => return Some((Key::DeleteWord, 1)),
        _ if first.is_ascii_control() => return Some((Key::Other, 1)),
        _ if first.is_ascii() => 1,
        0xe0..=0xef => 3,
        0xf0..=0xff => 4,
        _ => 2,
    };
    let text = std::str::from_utf8(bytes.get(..length)?);
    Some(text.map_or((Key::Other, 1), |text| (Key::Text(text), length)))
}

/// A key that starts with Escape: an arrow, a mark of a paste, or a letter with Alt.
fn escape(bytes: &[u8]) -> Option<(Key<'_>, usize)> {
    let length = match bytes.get(1)? {
        b'[' => {
            let end = bytes[2..].iter().position(|it| matches!(it, 0x40..=0x7e));
            end? + 3
        }
        b'O' => 3,
        // The letter is a key of its own.
        _ => 1,
    };
    let key = match bytes.get(..length)? {
        b"\x1b[200~" => Key::Paste(true),
        b"\x1b[201~" => Key::Paste(false),
        _ => Key::Other,
    };
    Some((key, length))
}

/// Waits for what the terminal on stdin sends, at most for `wait`.
///
/// The events of crossterm are no way to do this: when a paste without marks ends, they leave the
/// rest of it in the terminal until the next key.
#[cfg(unix)]
pub fn typed(wait: Option<Duration>) -> io::Result<Typed> {
    use std::os::fd::AsFd;

    use nix::errno::Errno;
    use nix::sys::select::{FdSet, pselect};
    use nix::sys::time::TimeSpec;

    let stdin = io::stdin();
    let wait = wait.map(TimeSpec::from);
    loop {
        let mut ready = FdSet::new();
        ready.insert(stdin.as_fd());
        // Not `poll`, which does not know terminals on macOS.
        match pselect(None, &mut ready, None, None, wait.as_ref(), None) {
            Ok(0) => return Ok(None),
            Ok(_) => {}
            Err(Errno::EINTR) => continue,
            Err(error) => return Err(error.into()),
        }
        let mut bytes = Zeroizing::new(vec![0_u8; 4096]);
        match nix::unistd::read(&stdin, &mut bytes) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(length) => {
                bytes.truncate(length);
                return Ok(Some(bytes));
            }
            Err(Errno::EINTR | Errno::EAGAIN) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// Waits for what is typed in the console, at most for `wait`.
#[cfg(not(unix))]
pub fn typed(wait: Option<Duration>) -> io::Result<Typed> {
    use ratatui_crossterm::crossterm::event::{self, Event, KeyEventKind};

    let mut bytes = Zeroizing::new(Vec::new());
    loop {
        // A paste comes key by key: take all of it that is there.
        let wait = if bytes.is_empty() {
            wait
        } else {
            Some(Duration::ZERO)
        };
        if let Some(wait) = wait {
            if !event::poll(wait)? {
                return Ok((!bytes.is_empty()).then_some(bytes));
            }
        }
        // Letting go of Enter is an event too, but no key that follows it.
        if let Event::Key(key) = event::read()? {
            if key.kind == KeyEventKind::Press {
                bytes.extend(byte_form(key).unwrap_or_default().into_bytes());
            }
        }
    }
}

/// What a terminal on Unix sends for a key, `None` for one that means nothing here.
#[cfg(not(unix))]
fn byte_form(key: ratatui_crossterm::crossterm::event::KeyEvent) -> Option<String> {
    use ratatui_crossterm::crossterm::event::{KeyCode, KeyModifiers};

    let has = |modifier| key.modifiers.contains(modifier);
    // AltGr is Ctrl and Alt on Windows.
    let is_control = has(KeyModifiers::CONTROL) && !has(KeyModifiers::ALT);
    let sent = match key.code {
        KeyCode::Enter => '\r',
        KeyCode::Backspace => '\u{7f}',
        KeyCode::Esc => '\u{1b}',
        KeyCode::Char('c' | 'd') if is_control => '\u{3}',
        KeyCode::Char('u') if is_control => '\u{15}',
        KeyCode::Char('w') if is_control => '\u{17}',
        KeyCode::Char(c) if !is_control => c,
        _ => return None,
    };
    Some(sent.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing comes for a while.
    const PAUSED: &[u8] = b"";

    /// The answer when the terminal sends these parts, `None` when the person stopped.
    fn answer(parts: &[&[u8]]) -> Option<String> {
        let mut parts = parts.iter();
        let next = |wait: Option<Duration>| {
            let mut part = parts.next();
            while wait.is_none() && part.is_some_and(|part| part.is_empty()) {
                part = parts.next();
            }
            let part = part.expect("the line ends before the terminal has no more");
            Ok((!part.is_empty()).then(|| Zeroizing::new(part.to_vec())))
        };
        let line = read_line(next, |_| Ok(())).unwrap();
        line.map(|text| text.to_string())
    }

    /// The same bytes in parts of every size, and then a pause.
    fn in_any_parts(sent: &str) -> Option<String> {
        let sent = sent.as_bytes();
        let all = answer(&[sent, PAUSED]);
        for size in 1..sent.len() {
            let mut parts: Vec<&[u8]> = sent.chunks(size).collect();
            parts.push(PAUSED);
            assert_eq!(answer(&parts), all, "in parts of {size}");
        }
        all
    }

    #[test]
    fn a_paste_without_marks_ends_with_its_last_line_break() {
        let link = "https://envsift.dev/o#v2.é".repeat(400);
        let (start, end) = link.split_at(3000);
        for line_break in ["\r", "\n", "\r\n"] {
            let sent = format!("{start}{line_break}{end}{line_break}");
            assert_eq!(answer(&[sent.as_bytes(), PAUSED]).unwrap(), link);
        }
        assert_eq!(in_any_parts("one\rtwo é\r").unwrap(), "onetwo é");
        // Without a line break it waits for Enter.
        let parts: [&[u8]; 5] = [b"one", PAUSED, PAUSED, b"\r", PAUSED];
        assert_eq!(answer(&parts).unwrap(), "one");
    }

    #[test]
    fn a_marked_paste_needs_enter() {
        let sent = "\u{1b}[200~one\rtwo\r\u{1b}[201~\r";
        assert_eq!(in_any_parts(sent).unwrap(), "one\ntwo\n");
        let parts: [&[u8]; 7] = [
            b"\x1b[200~one\r",
            PAUSED,
            b"two\x1b[20",
            PAUSED,
            b"1~",
            b"\r",
            PAUSED,
        ];
        assert_eq!(answer(&parts).unwrap(), "one\ntwo");
    }

    #[test]
    fn keys_correct_the_line_or_stop() {
        assert_eq!(in_any_parts("env.sifz\u{7f}t\r").unwrap(), "env.sift");
        assert_eq!(in_any_parts("a\u{1b}[D\t\u{1b}OCb\r").unwrap(), "ab");
        // Enter alone is no answer.
        assert_eq!(answer(&[b"\r", PAUSED, b"a\r", PAUSED]).unwrap(), "a");
        assert_eq!(answer(&[b"a\x03"]), None);
        assert_eq!(answer(&[b"a\x1b", PAUSED]), None);
    }

    #[test]
    fn ctrl_u_clears_the_line() {
        assert_eq!(in_any_parts("hello\x15world\r").unwrap(), "world");
    }

    #[test]
    fn ctrl_w_deletes_last_word() {
        assert_eq!(in_any_parts("one two\x17\r").unwrap(), "one ");
    }

    #[test]
    fn ctrl_u_inside_paste_is_dropped() {
        let sent = "\x1b[200~hello\x15world\x1b[201~\r";
        assert_eq!(in_any_parts(sent).unwrap(), "helloworld");
    }

    #[test]
    fn ctrl_w_inside_paste_is_dropped() {
        let sent = "\x1b[200~one two\x17three\x1b[201~\r";
        assert_eq!(in_any_parts(sent).unwrap(), "one twothree");
    }
}
