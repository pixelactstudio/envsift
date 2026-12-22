//! Which names this process was already seen reading: one line per name is enough, and a dev
//! server asks for the same ones thousands of times. Nothing here allocates or locks.

use std::sync::atomic::{AtomicU64, Ordering};

/// Names remembered. A process that reads more writes the rest every time.
const SLOTS: usize = 4096;
/// Slots tried before giving up on remembering a name.
const PROBES: usize = 16;

/// Hashes of (process id, name); zero is a free slot. The id keeps a forked child apart.
pub struct Seen([AtomicU64; SLOTS]);

impl Seen {
    pub const fn new() -> Self {
        Self([const { AtomicU64::new(0) }; SLOTS])
    }

    /// Whether this is the first time `name` is read in process `pid`.
    pub fn first(&self, pid: u32, name: &[u8]) -> bool {
        // FNV-1a.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325 ^ u64::from(pid);
        for &byte in name {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
        let hash = hash.max(1);
        let start = usize::try_from(hash % SLOTS as u64).unwrap_or(0);
        for step in 0..PROBES {
            let slot = &self.0[(start + step) % SLOTS];
            match slot.compare_exchange(0, hash, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return true,
                Err(found) if found == hash => return false,
                Err(_) => {}
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_once_per_process_and_name() {
        let seen = Seen::new();
        assert!(seen.first(1, b"HOME"));
        assert!(!seen.first(1, b"HOME"));
        assert!(seen.first(1, b"PATH"));
        assert!(seen.first(2, b"HOME"));
    }
}
