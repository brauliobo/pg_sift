use core::sync::atomic::AtomicU8;
pub const SIFT_NAN_NOPS: usize = 4;
#[unsafe(no_mangle)]
pub static sift_nan_next: [AtomicU8; SIFT_NAN_NOPS] =
    [const { core::sync::atomic::AtomicU8::new(0) }; SIFT_NAN_NOPS];
