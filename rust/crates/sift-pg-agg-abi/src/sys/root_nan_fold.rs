use core::sync::atomic::{AtomicU8, Ordering};
pub const SIFT_NAN_NOPS: usize = 4;
#[unsafe(no_mangle)]
pub static sift_nan_next: [AtomicU8; SIFT_NAN_NOPS] = [const { core::sync::atomic::AtomicU8::new(0) }; SIFT_NAN_NOPS];

/// For each operation, which of two NaN values the server keeps.
#[must_use]
pub fn nan_rules() -> [u8; SIFT_NAN_NOPS] {
    sift_nan_next.each_ref().map(|rule| rule.load(Ordering::Relaxed))
}
