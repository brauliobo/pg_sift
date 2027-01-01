//! Little-endian field access at byte offsets.
//!
//! `*_at` / `put_*_at` (and their `read_*_le` / `write_*_le` aliases) panic when the field
//! ends past the slice; `try_*_at`, [`ByteReader`] and [`ByteWriter`] return `None`, which the
//! caller turns once into the corruption error of the structure it decodes.

use alloc::vec::Vec;

use crate::SIFT_RS_BLCKSZ;

/// The bytes of one PostgreSQL page.
pub type PageBytes = [u8; SIFT_RS_BLCKSZ];

#[inline]
pub const fn range_within(off: u64, len: u64, total: u64) -> bool {
    off <= total && len <= total - off
}

/// 32-bit FNV-1a checksum.
pub fn fnv1a_32(data: &[u8]) -> u32 {
    data.iter().fold(2_166_136_261, |h, &b| (h ^ u32::from(b)).wrapping_mul(16_777_619))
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
    f32: f32_at, try_f32_at, put_f32_at, push_f32_le;
    f64: f64_at, try_f64_at, put_f64_at, push_f64_le;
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
    if let Some(word) = bytes.first_chunk() {
        return u64::from_le_bytes(*word);
    }
    let mut buf = [0u8; 8];
    buf[..bytes.len()].copy_from_slice(bytes);
    u64::from_le_bytes(buf)
}

/// A fixed-width little-endian scalar.
pub trait LeScalar: Copy {
    fn read_from(r: &mut ByteReader<'_>) -> Option<Self>;
    fn write_to(self, w: &mut ByteWriter<'_>) -> Option<()>;
}

macro_rules! le_scalar {
    ($($ty:ty),*) => {
        $(
            impl LeScalar for $ty {
                #[inline(always)]
                fn read_from(r: &mut ByteReader<'_>) -> Option<Self> {
                    r.array().map(Self::from_le_bytes)
                }

                #[inline(always)]
                fn write_to(self, w: &mut ByteWriter<'_>) -> Option<()> {
                    w.bytes(&self.to_le_bytes())
                }
            }
        )*
    };
}

le_scalar!(u8, i8, u16, i16, u32, i32, u64, i64, f32, f64);

/// Bounds-checked sequential reader. A failed read leaves the position unchanged.
#[derive(Copy, Clone, Debug)]
pub struct ByteReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    #[inline]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline]
    pub const fn pos(&self) -> usize {
        self.pos
    }

    #[inline]
    pub const fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.pos == self.data.len()
    }

    #[inline]
    pub fn rest(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }

    #[inline]
    pub fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let s = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(s)
    }

    #[inline]
    pub fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        let a = *self.data.get(self.pos..)?.first_chunk()?;
        self.pos += N;
        Some(a)
    }

    #[inline]
    pub fn read<T: LeScalar>(&mut self) -> Option<T> {
        T::read_from(self)
    }

    /// Skips to the next multiple of `align` from the start of the data.
    #[inline]
    pub fn align(&mut self, align: usize) -> Option<()> {
        self.take(self.pos.next_multiple_of(align) - self.pos).map(drop)
    }

    #[inline(always)]
    pub fn read_varint(&mut self) -> Option<u64> {
        let b = *self.data.get(self.pos)?;
        if b < 0x80 {
            self.pos += 1;
            return Some(u64::from(b));
        }
        let second = *self.data.get(self.pos + 1)?;
        if second < 0x80 {
            self.pos += 2;
            return Some(u64::from(b & 0x7f) | (u64::from(second) << 7));
        }
        let third = *self.data.get(self.pos + 2)?;
        let low = u64::from(b & 0x7f) | (u64::from(second & 0x7f) << 7) | (u64::from(third & 0x7f) << 14);
        if third < 0x80 {
            self.pos += 3;
            return Some(low);
        }
        self.read_varint_slow(low)
    }

    #[inline(never)]
    fn read_varint_slow(&mut self, mut x: u64) -> Option<u64> {
        let data = self.data;
        let mut pos = self.pos + 3;
        for shift in (21u32..64).step_by(7) {
            let b = *data.get(pos)?;
            pos += 1;
            x |= u64::from(b & 0x7F) << shift;
            if b < 0x80 {
                self.pos = pos;
                return Some(x);
            }
        }
        None
    }

    #[inline(always)]
    pub fn read_varint32(&mut self) -> Option<u32> {
        let v = self.read_varint()?;
        u32::try_from(v).ok()
    }
}

/// Bounds-checked sequential writer. A failed write leaves the position unchanged.
#[derive(Debug)]
pub struct ByteWriter<'a> {
    data: &'a mut [u8],
    pos: usize,
}

impl<'a> ByteWriter<'a> {
    #[inline]
    pub const fn new(data: &'a mut [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline]
    pub const fn pos(&self) -> usize {
        self.pos
    }

    /// The next `n` bytes, for the caller to fill.
    #[inline]
    pub fn take(&mut self, n: usize) -> Option<&mut [u8]> {
        let end = self.pos.checked_add(n)?;
        let s = self.data.get_mut(self.pos..end)?;
        self.pos = end;
        Some(s)
    }

    #[inline]
    pub fn bytes(&mut self, src: &[u8]) -> Option<()> {
        self.take(src.len())?.copy_from_slice(src);
        Some(())
    }

    #[inline]
    pub fn write<T: LeScalar>(&mut self, v: T) -> Option<()> {
        v.write_to(self)
    }

    /// Zero-fills up to the next multiple of `align` from the start of the data.
    #[inline]
    pub fn align(&mut self, align: usize) -> Option<()> {
        self.take(self.pos.next_multiple_of(align) - self.pos)?.fill(0);
        Some(())
    }
}

/// What a [`Record`] is appended to, for [`record!`](crate::record) in crates without `alloc`.
pub type Buffer = Vec<u8>;

/// A value with a fixed length in bytes, as in a temporary file. [`record!`](crate::record) implements it for a struct.
pub trait Record: Copy {
    const LEN: usize;

    /// Appends the `LEN` bytes of the value.
    fn append_to(&self, bytes: &mut Vec<u8>);

    /// Reads what `append_to` wrote.
    fn get(from: &[u8]) -> Self;
}

macro_rules! number_records {
    ($($ty:ty)*) => { $(
        impl Record for $ty {
            const LEN: usize = size_of::<Self>();

            #[inline]
            fn append_to(&self, bytes: &mut Vec<u8>) {
                bytes.extend_from_slice(&self.to_ne_bytes());
            }

            #[inline]
            fn get(from: &[u8]) -> Self {
                let mut bytes = [0; size_of::<Self>()];
                bytes.copy_from_slice(from);
                Self::from_ne_bytes(bytes)
            }
        }
    )* };
}
number_records!(u8 u16 u32 i32 u64 i64 f64);

impl Record for bool {
    const LEN: usize = 1;

    #[inline]
    fn append_to(&self, bytes: &mut Vec<u8>) {
        bytes.push(u8::from(*self));
    }

    #[inline]
    fn get(from: &[u8]) -> Self {
        from[0] != 0
    }
}

impl<T: Record, const N: usize> Record for [T; N] {
    const LEN: usize = N * T::LEN;

    #[inline]
    fn append_to(&self, bytes: &mut Vec<u8>) {
        self.iter().for_each(|value| value.append_to(bytes));
    }

    #[inline]
    fn get(from: &[u8]) -> Self {
        core::array::from_fn(|i| T::get(&from[i * T::LEN..][..T::LEN]))
    }
}

/// Makes a struct a [`Record`](crate::bytes::Record) of the named fields. The others are zero again after reading.
#[macro_export]
macro_rules! record {
    ($ty:ty { $($field:ident: $of:ty),* $(,)? } $(.. $rest:ident)?) => {
        impl $crate::bytes::Record for $ty {
            const LEN: usize = 0 $(+ <$of as $crate::bytes::Record>::LEN)*;

            #[inline]
            fn append_to(&self, bytes: &mut $crate::bytes::Buffer) {
                $($crate::bytes::Record::append_to(&self.$field, bytes);)*
            }

            #[inline]
            fn get(from: &[u8]) -> Self {
                let mut left = from;
                $(
                    let (field, rest) = left.split_at(<$of as $crate::bytes::Record>::LEN);
                    let $field = <$of as $crate::bytes::Record>::get(field);
                    left = rest;
                )*
                debug_assert!(left.is_empty());
                Self { $($field,)* $(..<$ty as $rest>::default())? }
            }
        }
    };
}
