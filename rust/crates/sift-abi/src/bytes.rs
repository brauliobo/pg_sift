//! Little-endian field access at byte offsets.
//!
//! `*_at` / `put_*_at` (and their `read_*_le` / `write_*_le` aliases) panic when the field
//! ends past the slice; `try_*_at` returns `None` on out-of-bounds offsets.

use alloc::vec::Vec;

#[inline]
pub const fn range_within(off: u64, len: u64, total: u64) -> bool {
    off <= total && len <= total - off
}

macro_rules! le_access {
    ($($ty:ty: $get:ident, $try_get:ident, $put:ident, $push:ident;)*) => {
        $(
            #[inline]
            pub fn $get(b: &[u8], off: usize) -> $ty {
                let mut a = [0u8; size_of::<$ty>()];
                a.copy_from_slice(&b[off..off + size_of::<$ty>()]);
                <$ty>::from_le_bytes(a)
            }

            #[inline]
            pub fn $try_get(b: &[u8], off: usize) -> Option<$ty> {
                let end = off.checked_add(size_of::<$ty>())?;
                let slice = b.get(off..end)?;
                let mut a = [0u8; size_of::<$ty>()];
                a.copy_from_slice(slice);
                Some(<$ty>::from_le_bytes(a))
            }

            #[inline]
            pub fn $put(b: &mut [u8], off: usize, v: $ty) {
                b[off..off + size_of::<$ty>()].copy_from_slice(&v.to_le_bytes());
            }

            #[inline]
            pub fn $push(out: &mut Vec<u8>, v: $ty) {
                out.extend_from_slice(&v.to_le_bytes());
            }
        )*
    };
}

le_access!(
    u16: u16_at, try_u16_at, put_u16_at, push_u16_le;
    u32: u32_at, try_u32_at, put_u32_at, push_u32_le;
    u64: u64_at, try_u64_at, put_u64_at, push_u64_le;
    i16: i16_at, try_i16_at, put_i16_at, push_i16_le;
    i32: i32_at, try_i32_at, put_i32_at, push_i32_le;
    i64: i64_at, try_i64_at, put_i64_at, push_i64_le;
);

pub use self::put_u16_at as write_u16_le;
pub use self::put_u32_at as write_u32_le;
pub use self::put_u64_at as write_u64_le;
pub use self::u16_at as read_u16_le;
pub use self::u32_at as read_u32_le;
pub use self::u64_at as read_u64_le;

/// Reads up to 8 bytes from the start of `bytes` as a zero-padded little-endian `u64`.
#[inline]
pub fn word_at_le(bytes: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    let n = bytes.len().min(8);
    buf[..n].copy_from_slice(&bytes[..n]);
    u64::from_le_bytes(buf)
}
