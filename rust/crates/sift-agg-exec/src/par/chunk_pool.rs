//! Reservation of space in the shared chunk pool of a parallel radix exchange.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Chunk index of a partition that has no chunk yet.
pub const NO_CHUNK: u32 = u32::MAX;
const CHUNK_BATCH: u32 = 4;
const BATCH_POOL: u32 = 32;

/// Packs the head word of a partition: its current chunk and the bytes reserved in it.
#[inline]
pub const fn head_word(chunk: u32, used: u32) -> u64 {
    ((chunk as u64) << 32) | used as u64
}

#[inline]
pub const fn head_chunk(head: u64) -> u32 {
    (head >> 32) as u32
}

/// Reserve `len` bytes in the current chunk of a partition: `Ok((chunk, offset))`, or the current
/// chunk when it has no room left.
#[inline]
pub fn reserve(head: &AtomicU64, len: u32, payload_max: u32) -> Result<(u32, u32), u32> {
    let mut word = head.load(Ordering::Acquire);
    loop {
        let (chunk, used) = (head_chunk(word), word as u32);
        if chunk == NO_CHUNK || used.saturating_add(len) > payload_max {
            return Err(chunk);
        }
        let next = head_word(chunk, used + len);
        match head.compare_exchange_weak(word, next, Ordering::SeqCst, Ordering::Acquire) {
            Ok(_) => return Ok((chunk, used)),
            Err(actual) => word = actual,
        }
    }
}

/// Chunks one participant took from the shared pool and has not used yet.
#[repr(C)]
#[derive(Debug, Default)]
pub struct ChunkPool {
    next: u32,
    end: u32,
}

impl ChunkPool {
    /// Take one chunk that no other participant holds, `None` when the pool is used up.
    pub fn take(&mut self, next_free: &AtomicU32, max: u32, n_participants: u32) -> Option<u32> {
        if self.next >= max {
            return None;
        }
        if self.next == self.end {
            let batch = if max >= BATCH_POOL * n_participants { CHUNK_BATCH } else { 1 };
            self.next = next_free.fetch_add(batch, Ordering::SeqCst);
            self.end = self.next.saturating_add(batch);
        }
        let idx = self.next;
        (idx < max).then(|| {
            self.next += 1;
            idx
        })
    }
}
