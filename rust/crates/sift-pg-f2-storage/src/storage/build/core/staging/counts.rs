//! What a build tells the tests about its staged rows.

use core::sync::atomic::{AtomicU64, Ordering};

/// The numbers that `sift._test_build_stats` shows, by their place in the statistics of a build.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum Count {
    Held = 0,
    HeldPeak = 1,
    Bytes = 2,
    Files = 3,
    Slices = 4,
    Seeks = 5,
    Encoded = 6,
    Decoded = 7,
    Evictions = 8,
    Reductions = 9,
    KeyBytes = 11,
    MergedRows = 12,
    FirstClaim = 14,
}

pub const COUNTS: usize = 15;

/// The statistics of a build for tests, which its workers share, or none of them.
#[derive(Copy, Clone, Debug)]
pub struct StageCounts(Option<&'static [AtomicU64; COUNTS]>);

impl StageCounts {
    /// # Safety
    /// `at` must be null or the statistics of a build that outlives every use of this value.
    pub unsafe fn new(at: *mut u8) -> Self {
        // SAFETY: the caller promises it.
        Self(if cfg!(feature = "testing") { unsafe { at.cast::<[AtomicU64; COUNTS]>().as_ref() } } else { None })
    }

    pub fn add(self, which: Count, count: usize) {
        if let Some(counts) = self.0 {
            counts[which as usize].fetch_add(count as u64, Ordering::Relaxed);
        }
    }

    pub fn set(self, which: Count, count: usize) {
        if let Some(counts) = self.0 {
            counts[which as usize].store(count as u64, Ordering::Relaxed);
        }
    }

    /// Notes that the slices in memory grew by so many bytes.
    pub fn held(self, bytes: i64) {
        if let Some(counts) = self.0 {
            let before = counts[Count::Held as usize].fetch_add(bytes as u64, Ordering::Relaxed);
            counts[Count::HeldPeak as usize].fetch_max(before.wrapping_add(bytes as u64), Ordering::Relaxed);
        }
    }
}
