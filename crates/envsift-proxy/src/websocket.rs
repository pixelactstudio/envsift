//! Replacing keys in WebSocket messages (RFC 6455).
//!
//! A message can come in several frames, and a key can be split over two of them. Every frame is
//! passed on with the length and mask it came with, and in the same order. Only its content
//! changes, which works because a fake is as long as its key.
//!
//! Compression is an extension that both sides agree on first. The proxy takes the offer out of
//! requests to hosts that take a key, so a compressed frame breaks the agreement. It could hide a
//! key and is refused.

use std::collections::VecDeque;

use crate::keys::{Pair, Rewriter};

/// Longest content of a ping, pong or close frame.
const MAX_CONTROL: u64 = 125;

/// A frame is compressed or breaks the rules, so nobody can say what is in it.
#[derive(Debug, PartialEq, Eq)]
pub struct Unreadable;

/// The messages of one direction.
pub struct Messages<'a> {
    rewriter: Rewriter<'a>,
    /// Bytes that came in and do not make a whole header or control frame yet.
    received: Vec<u8>,
    /// The content that is coming in.
    reading: Option<Content>,
    /// Whether the message goes on after the current frame.
    goes_on: bool,
    /// Frames that have not been passed on completely, in order.
    frames: VecDeque<Frame>,
}

/// A frame on its way out.
struct Frame {
    /// The header, until it has been passed on. A control frame is complete in here.
    head: Vec<u8>,
    content: Content,
}

/// The content of a frame, piece by piece.
#[derive(Clone, Default)]
struct Content {
    /// Starts with the part for the next byte.
    mask: [u8; 4],
    left: u64,
}

impl Content {
    /// How many of the next `available` bytes belong to it.
    fn share(&self, available: usize) -> usize {
        usize::try_from(self.left).map_or(available, |left| left.min(available))
    }

    /// Takes the mask off the next bytes, or puts it on.
    fn mask(&mut self, bytes: &mut [u8]) {
        // Zeros change nothing, and that is what everything from a server has.
        if self.mask != [0; 4] {
            for part in bytes.chunks_mut(4) {
                for (byte, mask) in part.iter_mut().zip(self.mask) {
                    *byte ^= mask;
                }
            }
            self.mask.rotate_left(bytes.len() % 4);
        }
        self.left -= bytes.len() as u64;
    }
}

/// The start of a frame.
struct Header {
    length: usize,
    kind: u8,
    last: bool,
    content: Content,
}

impl Header {
    /// `None` while it is incomplete.
    fn parse(bytes: &[u8]) -> Result<Option<Self>, Unreadable> {
        let [first, second, ..] = bytes else {
            return Ok(None);
        };
        // The reserved bits only mean something to an extension, for example "compressed".
        if first & 0x70 != 0 {
            return Err(Unreadable);
        }
        let short = second & 0x7f;
        let size = match short {
            126 => 2,
            127 => 8,
            _ => 0,
        };
        let length = 2 + size + if second & 0x80 == 0 { 0 } else { 4 };
        let Some(header) = bytes.get(..length) else {
            return Ok(None);
        };
        let (size, mask) = header[2..].split_at(size);
        let left = if size.is_empty() {
            u64::from(short)
        } else {
            size.iter()
                .fold(0, |left, byte| (left << 8) | u64::from(*byte))
        };
        Ok(Some(Self {
            length,
            kind: first & 0x0f,
            last: first & 0x80 != 0,
            content: Content {
                // Servers send without a mask, which is the same as one of zeros.
                mask: mask.try_into().unwrap_or_default(),
                left,
            },
        }))
    }
}

impl<'a> Messages<'a> {
    /// Replaces what `rewriter` looks for, in every message.
    pub fn new(rewriter: Rewriter<'a>) -> Self {
        Self {
            rewriter,
            received: Vec::new(),
            reading: None,
            goes_on: false,
            frames: VecDeque::new(),
        }
    }

    /// Adds bytes that came in and appends what can be passed on to `out`.
    pub fn push(
        &mut self,
        bytes: &[u8],
        out: &mut Vec<u8>,
        decide: &mut dyn FnMut(&Pair) -> bool,
    ) -> Result<(), Unreadable> {
        self.received.extend_from_slice(bytes);
        let mut used = 0;
        loop {
            let rest = &mut self.received[used..];
            let Some(content) = &mut self.reading else {
                let Some(header) = Header::parse(rest)? else {
                    break;
                };
                let head = &rest[..header.length];
                match header.kind {
                    // A message starts with its type and goes on with zero.
                    0..=2 if (header.kind == 0) == self.goes_on => {
                        self.goes_on = !header.last;
                        self.frames.push_back(Frame {
                            head: head.to_vec(),
                            content: header.content.clone(),
                        });
                        self.reading = Some(header.content);
                        used += header.length;
                    }
                    // Control frames may come between the frames of a message.
                    8..=10 if header.last && header.content.left <= MAX_CONTROL => {
                        let Some(frame) = self.control(&header, used, decide) else {
                            break;
                        };
                        used += frame.head.len();
                        self.frames.push_back(frame);
                        self.pass_on(&mut [], out);
                    }
                    _ => return Err(Unreadable),
                }
                continue;
            };
            let count = content.share(rest.len());
            if count == 0 && content.left > 0 {
                break;
            }
            let piece = &mut rest[..count];
            content.mask(piece);
            let mut text = Vec::new();
            self.rewriter.push(piece, &mut text, decide);
            if content.left == 0 {
                self.reading = None;
                if !self.goes_on {
                    self.rewriter.finish(&mut text, decide);
                }
            }
            used += count;
            self.pass_on(&mut text, out);
        }
        self.received.drain(..used);
        Ok(())
    }

    /// The control frame at `start` of the received bytes, with its keys replaced. `None` while
    /// it is incomplete.
    fn control(
        &self,
        header: &Header,
        start: usize,
        decide: &mut dyn FnMut(&Pair) -> bool,
    ) -> Option<Frame> {
        let (head, rest) = self.received[start..].split_at(header.length);
        let mut content = rest.get(..header.content.share(usize::MAX))?.to_vec();
        header.content.clone().mask(&mut content);
        let mut text = Vec::new();
        let mut rewriter = self.rewriter.fresh();
        rewriter.push(&content, &mut text, decide);
        rewriter.finish(&mut text, decide);
        header.content.clone().mask(&mut text);
        Some(Frame {
            head: [head, text.as_slice()].concat(),
            content: Content::default(),
        })
    }

    /// Appends content to `out`, in the frames it came in.
    fn pass_on(&mut self, mut text: &mut [u8], out: &mut Vec<u8>) {
        while let Some(frame) = self.frames.front_mut() {
            out.append(&mut frame.head);
            let count = frame.content.share(text.len());
            let (piece, rest) = text.split_at_mut(count);
            frame.content.mask(piece);
            out.extend_from_slice(piece);
            text = rest;
            if frame.content.left > 0 {
                break;
            }
            self.frames.pop_front();
        }
    }

    /// Whether [`Messages::flush_idle`] would let bytes go.
    pub fn holds_back(&self) -> bool {
        self.rewriter.holds_back()
    }

    /// Lets go of a few held-back bytes when nothing comes in, see [`Rewriter::flush_idle`].
    pub fn flush_idle(&mut self, out: &mut Vec<u8>) {
        let mut text = Vec::new();
        self.rewriter.flush_idle(&mut text);
        self.pass_on(&mut text, out);
    }
}

#[cfg(test)]
mod tests {
    use zeroize::Zeroizing;

    use super::*;
    use crate::event::Reason;
    use crate::hosts::{HostPattern, Target};
    use crate::keys::{Findings, Key, Keyring, Places, always};

    const REAL: &str = "real.key-0000000000";
    const FAKE: &str = "fake.key-1111111111";
    const MASK: Option<[u8; 4]> = Some([0x11, 0x92, 0xa3, 0x74]);
    const TEXT: u8 = 1;
    const BINARY: u8 = 2;
    const MORE: u8 = 0;
    const CLOSE: u8 = 8;
    const PING: u8 = 9;
    const LAST: u8 = 0x80;

    fn ring() -> Keyring {
        Keyring::new(vec![Key {
            name: "KEY".to_owned(),
            real: Zeroizing::new(REAL.to_owned()),
            fake: FAKE.to_owned(),
            hosts: vec![HostPattern::parse("gateway.example.test").unwrap()],
            asked: Vec::new(),
            places: Places::from_rule(&["message:token".to_owned()]),
        }])
        .unwrap()
    }

    fn frame(first: u8, mask: Option<[u8; 4]>, content: &str) -> Vec<u8> {
        let masked = if mask.is_some() { 0x80 } else { 0 };
        let mut out = vec![first];
        let length = u16::try_from(content.len()).unwrap();
        if let Ok(short @ ..=125) = u8::try_from(length) {
            out.push(masked | short);
        } else {
            out.push(masked | 0x7e);
            out.extend(length.to_be_bytes());
        }
        out.extend(mask.iter().flatten());
        let mask = mask.unwrap_or_default();
        out.extend(content.bytes().zip(mask.iter().cycle()).map(|(a, b)| a ^ b));
        out
    }

    /// Sends frames to the server, cut into pieces of `size` bytes.
    fn send(ring: &Keyring, frames: &[u8], size: usize) -> (Result<Vec<u8>, Unreadable>, Findings) {
        let target = Target::parse("gateway.example.test", 443).unwrap();
        let route = ring.route(&target, true);
        let mut findings = Findings::default();
        let mut messages = Messages::new(route.body());
        let mut out = Vec::new();
        for piece in frames.chunks(size) {
            let pushed = messages.push(piece, &mut out, &mut route.in_message(&mut findings));
            if let Err(error) = pushed {
                return (Err(error), findings);
            }
        }
        (Ok(out), findings)
    }

    #[test]
    fn frames_keep_their_shape_however_they_arrive() {
        let ring = ring();
        // Two messages: one in a single long frame, one that splits the key and has a ping in
        // the middle and an empty frame at the end.
        let frames = |key: &str| {
            let long = format!("{{\"token\":\"{key}\",\"x\":\"{}\"}}", "x".repeat(200));
            let (start, end) = key.split_at(7);
            [
                frame(LAST | TEXT, MASK, &long),
                frame(BINARY, MASK, &format!("{{\"token\": \"{start}")),
                frame(LAST | PING, MASK, "are you there"),
                frame(MORE, MASK, &format!("{end}\"}}")),
                frame(LAST, MASK, ""),
                frame(LAST | TEXT, None, "{}"),
            ]
            .concat()
        };
        let (asked, expected) = (frames(FAKE), frames(REAL));
        for size in 1..=asked.len() {
            let (sent, findings) = send(&ring, &asked, size);
            assert_eq!(sent.unwrap(), expected, "{size}");
            assert_eq!(ring.summary(&findings)[&None], ["KEY"]);
        }
    }

    #[test]
    fn a_key_in_another_field_stays_fake() {
        let ring = ring();
        let quoted = format!("{{\\\"token\\\":\\\"{FAKE}\\\"}}");
        for text in [
            format!("{{\"name\":\"{FAKE}\"}}"),
            format!("{{\"name\":\"{quoted}\"}}"),
            format!("{{\"my_token\":\"{FAKE}\"}}"),
            FAKE.to_owned(),
        ] {
            let message = frame(LAST | TEXT, MASK, &text);
            let (sent, findings) = send(&ring, &message, message.len());
            assert_eq!(sent.unwrap(), message, "{text}");
            assert_eq!(ring.summary(&findings)[&Some(Reason::WrongPlace)], ["KEY"]);
        }
    }

    #[test]
    fn answers_lose_the_real_key() {
        let ring = ring();
        // Also in the reason for closing, which starts with two bytes for the code.
        let frames = |key: &str| {
            let (start, end) = key.split_at(4);
            [
                frame(TEXT, None, &format!("you are {start}")),
                frame(LAST, None, end),
                frame(LAST | CLOSE, None, &format!("\u{3}!bad token {key}")),
            ]
            .concat()
        };
        let mut messages = Messages::new(ring.hiding());
        let mut findings = Findings::default();
        let mut out = Vec::new();
        messages
            .push(&frames(REAL), &mut out, &mut always(&mut findings))
            .unwrap();
        assert_eq!(out, frames(FAKE));
    }

    #[test]
    fn a_pause_lets_go_of_the_start_of_a_key_only() {
        let ring = ring();
        let mut messages = Messages::new(ring.hiding());
        let mut findings = Findings::default();
        let mut out = Vec::new();
        let start = frame(TEXT, None, "r");
        messages
            .push(&start, &mut out, &mut always(&mut findings))
            .unwrap();
        assert_eq!(out, start[..2], "the header does not wait");
        assert!(messages.holds_back());
        messages.flush_idle(&mut out);
        assert_eq!(out, start);
        assert!(!messages.holds_back());
    }

    #[test]
    fn unreadable_frames_are_refused() {
        let ring = ring();
        let ping = "x".repeat(126);
        for frames in [
            frame(LAST | 0x40 | TEXT, MASK, "compressed"),
            frame(LAST | 0x03, MASK, "unknown type"),
            frame(LAST, MASK, "goes on without a start"),
            [frame(TEXT, MASK, "a"), frame(TEXT, MASK, "b")].concat(),
            frame(PING, MASK, "in parts"),
            frame(LAST | PING, MASK, &ping),
        ] {
            let (sent, _) = send(&ring, &frames, frames.len());
            assert_eq!(sent, Err(Unreadable));
        }
    }
}
