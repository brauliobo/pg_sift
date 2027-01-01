//! One cached answer about a JSONB path, in memory that all backends share.

use super::jsonb_key::jpath_key_bytes;
pub use super::types::JpathKey;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence};

const JPATH_KEY_WORDS: usize = size_of::<JpathKey>() / size_of::<u64>();
const _: () = assert!(size_of::<JpathShmSlot>() == size_of::<u64>() + size_of::<JpathKey>());

/// A sequence lock: the version is odd while a backend writes, and a reader takes an answer only when the version did
/// not move while it read. All zeros is an empty slot.
#[repr(C)]
#[derive(Debug, Default)]
pub struct JpathShmSlot {
    seq: AtomicU32,
    covered: AtomicBool,
    pad: [u8; 3],
    key: [AtomicU64; JPATH_KEY_WORDS],
}

fn words(key: &JpathKey) -> impl Iterator<Item = u64> {
    jpath_key_bytes(key).as_chunks().0.iter().map(|&word| u64::from_ne_bytes(word))
}

impl JpathShmSlot {
    pub fn is_empty(&self) -> bool {
        self.seq.load(Ordering::Relaxed) == 0
    }

    /// What the slot says for `key`, or `None` while it is written or when it holds another key.
    pub fn load(&self, key: &JpathKey) -> Option<bool> {
        let seen = self.seq.load(Ordering::Acquire);
        if seen == 0 || seen & 1 != 0 {
            return None;
        }
        let same = self.key.iter().zip(words(key)).all(|(held, word)| held.load(Ordering::Relaxed) == word);
        let covered = self.covered.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        (same && self.seq.load(Ordering::Relaxed) == seen).then_some(covered)
    }

    /// Keeps the answer for `key`, unless another backend writes the slot now.
    pub fn store(&self, key: &JpathKey, covered: bool) {
        let seen = self.seq.load(Ordering::Relaxed);
        let odd = seen.wrapping_add(1);
        if seen & 1 != 0 || self.seq.compare_exchange(seen, odd, Ordering::Acquire, Ordering::Relaxed).is_err() {
            return;
        }
        fence(Ordering::Release);
        for (held, word) in self.key.iter().zip(words(key)) {
            held.store(word, Ordering::Relaxed);
        }
        self.covered.store(covered, Ordering::Relaxed);
        self.seq.store(seen.wrapping_add(2).max(2), Ordering::Release);
    }
}
