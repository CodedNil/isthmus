//! The words one frame's draws use: their records and slices, and the words several draws share.
use core::hash::{BuildHasherDefault, Hasher};
use std::collections::HashMap;

/// Hashes the small, already-distinct integers that key shared words, without mixing them.
#[derive(Default)]
pub struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(byte);
        }
    }

    fn write_usize(&mut self, i: usize) {
        self.0 = (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

/// Identifies a set of shared words: the number of the thing they describe, and which of its forms they hold.
pub type Key = (usize, bool);

/// Per-frame draw words and reusable shared data.
#[derive(Default)]
pub struct Arena {
    /// Draw records and uploaded slices.
    pub words: Vec<u32>,
    /// Words that several draws share, written with [`resident`](Self::resident).
    pub shared: Vec<u32>,
    resident: HashMap<Key, u32, BuildHasherDefault<KeyHasher>>,
}

impl Arena {
    /// Starts a new frame, forgetting everything written in the last one.
    pub fn begin_frame(&mut self) {
        self.words.clear();
        self.shared.clear();
        self.resident.clear();
    }

    /// Writes shared data once per key per frame.
    pub fn resident(&mut self, key: Key, write: impl FnOnce(&mut Self) -> u32) -> u32 {
        if let Some(&at) = self.resident.get(&key) {
            return at;
        }
        let at = write(self);
        self.resident.insert(key, at);
        at
    }
}
