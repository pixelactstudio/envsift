//! JSON lines built in a fixed stack buffer. Nothing here allocates, so it is safe to use inside
//! an interposed `getenv`.

/// Longest line the shim writes. Longer events are dropped.
pub const CAPACITY: usize = 1024;

/// A JSON line built in a stack buffer.
pub struct Line {
    buf: [u8; CAPACITY],
    len: usize,
    overflow: bool,
}

impl Default for Line {
    fn default() -> Self {
        Self {
            buf: [0; CAPACITY],
            len: 0,
            overflow: false,
        }
    }
}

impl Line {
    /// The finished line, or `None` when it did not fit.
    pub fn as_bytes(&self) -> Option<&[u8]> {
        (!self.overflow).then_some(&self.buf[..self.len])
    }

    fn push(&mut self, bytes: &[u8]) {
        let end = self.len + bytes.len();
        if end > CAPACITY {
            self.overflow = true;
            return;
        }
        self.buf[self.len..end].copy_from_slice(bytes);
        self.len = end;
    }

    fn push_json_string(&mut self, value: &[u8]) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        self.push(b"\"");
        for &byte in value {
            match byte {
                b'"' => self.push(b"\\\""),
                b'\\' => self.push(b"\\\\"),
                0..=0x1f => {
                    let high = HEX[usize::from(byte >> 4)];
                    let low = HEX[usize::from(byte & 0x0f)];
                    self.push(b"\\u00");
                    self.push(&[high, low]);
                }
                _ => self.push(&[byte]),
            }
        }
        self.push(b"\"");
    }

    fn push_u64(&mut self, mut value: u64) {
        let mut digits = [0_u8; 20];
        let mut start = digits.len();
        loop {
            start -= 1;
            digits[start] = b'0' + u8::try_from(value % 10).unwrap_or(0);
            value /= 10;
            if value == 0 {
                break;
            }
        }
        self.push(&digits[start..]);
    }
}

/// Builds a `read` event line, ending in a newline.
pub fn read_event(name: &[u8], program: &[u8], pid: u32, ts: u64) -> Line {
    let mut line = Line::default();
    line.push(b"{\"t\":\"read\",\"var\":");
    line.push_json_string(name);
    line.push(b",\"by\":");
    line.push_json_string(program);
    line.push(b",\"runtime\":\"native\",\"pid\":");
    line.push_u64(u64::from(pid));
    line.push(b",\"ts\":");
    line.push_u64(ts);
    line.push(b"}\n");
    line
}

/// The program name from `/proc/self/comm`, without the trailing newline and padding.
pub fn trim_program(raw: &[u8]) -> &[u8] {
    let end = raw
        .iter()
        .position(|byte| matches!(byte, b'\n' | 0))
        .unwrap_or(raw.len());
    &raw[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &Line) -> serde_json::Value {
        let bytes = line.as_bytes().unwrap();
        assert_eq!(bytes.last(), Some(&b'\n'));
        serde_json::from_slice(bytes).unwrap()
    }

    #[test]
    fn writes_read_events() {
        let value = parse(&read_event(b"HOME", b"bash", 42, 1_700_000_000_123));
        assert_eq!(value["t"], "read");
        assert_eq!(value["var"], "HOME");
        assert_eq!(value["by"], "bash");
        assert_eq!(value["runtime"], "native");
        assert_eq!(value["pid"], 42);
        assert_eq!(value["ts"], 1_700_000_000_123_u64);
    }

    #[test]
    fn escapes_names() {
        let value = parse(&read_event(b"A\"B\\C\n\x01", b"my prog", 0, 0));
        assert_eq!(value["var"], "A\"B\\C\n\u{1}");
        assert_eq!(value["pid"], 0);
        assert_eq!(value["ts"], 0);
    }

    #[test]
    fn drops_lines_that_do_not_fit() {
        let name = vec![b'A'; CAPACITY];
        assert!(read_event(&name, b"bash", 1, 1).as_bytes().is_none());
    }

    #[test]
    fn trims_program_names() {
        assert_eq!(trim_program(b"python3\n"), b"python3");
        assert_eq!(trim_program(b"node\0\0"), b"node");
        assert_eq!(trim_program(b""), b"");
    }
}
