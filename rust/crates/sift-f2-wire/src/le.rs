//! Shared little-endian byte helpers, sequential wire cursors, and fixed-layout
//! struct codec traits/macros used across `sift-f2-*` crates.

use sift_host::SiftError;

pub use sift_abi::bytes::{
    i16_at, i32_at, i64_at, put_i16_at, put_i32_at, put_i64_at, put_u16_at, put_u32_at, put_u64_at,
    try_i16_at, try_i32_at, try_i64_at, try_u16_at, try_u32_at, try_u64_at, u16_at, u32_at, u64_at,
};

#[inline]
pub fn f32_at(buf: &[u8], off: usize) -> f32 {
    f32::from_bits(u32_at(buf, off))
}

#[inline]
pub fn f64_at(buf: &[u8], off: usize) -> f64 {
    f64::from_bits(u64_at(buf, off))
}

#[inline]
pub fn put_f32_at(buf: &mut [u8], off: usize, v: f32) {
    put_u32_at(buf, off, v.to_bits());
}

#[inline]
pub fn put_f64_at(buf: &mut [u8], off: usize, v: f64) {
    put_u64_at(buf, off, v.to_bits());
}

#[inline]
pub fn check_len<'a>(bytes: &'a [u8], min: usize, what: &str) -> Result<&'a [u8], SiftError> {
    bytes
        .get(..min)
        .ok_or_else(|| SiftError::corrupt_data(format!("truncated {what}")))
}

#[inline]
pub fn check_decode_len(
    bytes: &[u8],
    need: usize,
    msg: &str,
    with_detail: bool,
) -> Result<(), SiftError> {
    if bytes.len() < need {
        return Err(SiftError::new(sift_host::SiftErrorKind::CorruptIndex {
            msg: msg.to_owned(),
            detail: if with_detail {
                format!("need {need} bytes, got {}", bytes.len())
            } else {
                String::new()
            },
        }));
    }
    Ok(())
}

#[inline]
pub fn check_encode_len(dst: &[u8], need: usize, msg: &str) -> Result<(), SiftError> {
    if dst.len() < need {
        return Err(SiftError::new(sift_host::SiftErrorKind::InvalidParam {
            msg: msg.to_owned(),
        }));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Offset-based codec traits (used by `sift-f2-wire` fixed-offset structs)
// ---------------------------------------------------------------------------

pub trait WireCodec: Sized {
    const WIRE_SIZE: usize;
    fn decode_wire(bytes: &[u8]) -> Result<Self, SiftError>;
    fn encode_wire(&self, dst: &mut [u8]) -> Result<(), SiftError>;
}

pub trait WireField: Sized {
    fn read_wire(buf: &[u8], off: usize) -> Result<Self, SiftError>;
    fn write_wire(&self, dst: &mut [u8], off: usize) -> Result<(), SiftError>;
}

impl WireField for u8 {
    #[inline]
    fn read_wire(buf: &[u8], off: usize) -> Result<Self, SiftError> {
        Ok(buf[off])
    }
    #[inline]
    fn write_wire(&self, dst: &mut [u8], off: usize) -> Result<(), SiftError> {
        dst[off] = *self;
        Ok(())
    }
}

macro_rules! impl_scalar_wire_field {
    ($($ty:ty => $get:ident, $put:ident;)*) => {
        $(
            impl WireField for $ty {
                #[inline]
                fn read_wire(buf: &[u8], off: usize) -> Result<Self, SiftError> {
                    Ok($get(buf, off))
                }
                #[inline]
                fn write_wire(&self, dst: &mut [u8], off: usize) -> Result<(), SiftError> {
                    $put(dst, off, *self);
                    Ok(())
                }
            }
        )*
    };
}

impl_scalar_wire_field! {
    u16 => u16_at, put_u16_at;
    i16 => i16_at, put_i16_at;
    u32 => u32_at, put_u32_at;
    i32 => i32_at, put_i32_at;
    u64 => u64_at, put_u64_at;
    i64 => i64_at, put_i64_at;
    f32 => f32_at, put_f32_at;
    f64 => f64_at, put_f64_at;
}

impl<const N: usize> WireField for [u8; N] {
    #[inline]
    fn read_wire(buf: &[u8], off: usize) -> Result<Self, SiftError> {
        let mut out = [0u8; N];
        out.copy_from_slice(&buf[off..off + N]);
        Ok(out)
    }
    #[inline]
    fn write_wire(&self, dst: &mut [u8], off: usize) -> Result<(), SiftError> {
        dst[off..off + N].copy_from_slice(self);
        Ok(())
    }
}

impl<const N: usize> WireField for [u16; N] {
    #[inline]
    fn read_wire(buf: &[u8], off: usize) -> Result<Self, SiftError> {
        let mut out = [0u16; N];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = u16_at(buf, off + i * 2);
        }
        Ok(out)
    }
    #[inline]
    fn write_wire(&self, dst: &mut [u8], off: usize) -> Result<(), SiftError> {
        for (i, &v) in self.iter().enumerate() {
            put_u16_at(dst, off + i * 2, v);
        }
        Ok(())
    }
}

impl<T: WireCodec + Copy + Default, const N: usize> WireField for [T; N] {
    #[inline]
    fn read_wire(buf: &[u8], off: usize) -> Result<Self, SiftError> {
        let mut out = [T::default(); N];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = T::decode_wire(&buf[off + i * T::WIRE_SIZE..])?;
        }
        Ok(out)
    }
    #[inline]
    fn write_wire(&self, dst: &mut [u8], off: usize) -> Result<(), SiftError> {
        for (i, item) in self.iter().enumerate() {
            item.encode_wire(&mut dst[off + i * T::WIRE_SIZE..])?;
        }
        Ok(())
    }
}

pub fn encode_slice<T: WireCodec>(
    items: &[T],
    dst: &mut [u8],
    at: &mut usize,
) -> Result<(), SiftError> {
    for item in items {
        item.encode_wire(&mut dst[*at..])?;
        *at += T::WIRE_SIZE;
    }
    Ok(())
}

pub fn decode_vec<T: WireCodec>(
    src: &[u8],
    at: &mut usize,
    count: usize,
) -> Result<Vec<T>, SiftError> {
    if count > src.len().saturating_sub(*at) / T::WIRE_SIZE {
        return Err(SiftError::corrupt_data("truncated wire array"));
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(T::decode_wire(&src[*at..])?);
        *at += T::WIRE_SIZE;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Sequential little-endian wire cursor & fixed-layout struct codec traits
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct WireReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    #[inline]
    pub fn new(buf: &'a [u8], min_len: usize, name: &str) -> Result<Self, SiftError> {
        if buf.len() < min_len {
            return Err(SiftError::corrupt_index(format!("{name} truncated")));
        }
        Ok(Self { buf, pos: 0 })
    }

    #[inline]
    pub fn new_with_detail(
        buf: &'a [u8],
        min_len: usize,
        msg: &str,
        with_detail: bool,
    ) -> Result<Self, SiftError> {
        check_decode_len(buf, min_len, msg, with_detail)?;
        Ok(Self { buf, pos: 0 })
    }

    #[inline]
    pub fn new_data(buf: &'a [u8], min_len: usize, name: &str) -> Result<Self, SiftError> {
        if buf.len() < min_len {
            return Err(SiftError::corrupt_data(format!("truncated {name}")));
        }
        Ok(Self { buf, pos: 0 })
    }

    #[inline]
    pub fn raw(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    #[inline]
    pub fn slice(&mut self, n: usize) -> &'a [u8] {
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        s
    }

    #[inline]
    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], SiftError> {
        let end = self
            .pos
            .checked_add(N)
            .ok_or_else(|| SiftError::corrupt_data("wire field offset overflow"))?;
        let arr: [u8; N] = self
            .buf
            .get(self.pos..end)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| SiftError::corrupt_data("truncated wire field"))?;
        self.pos = end;
        Ok(arr)
    }

    #[inline]
    pub fn skip(&mut self, n: usize) {
        self.pos += n;
    }

    #[inline]
    pub fn read<T: WireSeqField>(&mut self) -> Result<T, SiftError> {
        T::read_seq(self)
    }
}

#[derive(Debug)]
pub struct WireWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> WireWriter<'a> {
    #[inline]
    pub fn new(buf: &'a mut [u8], min_len: usize, name: &str) -> Result<Self, SiftError> {
        if buf.len() < min_len {
            return Err(SiftError::invalid(format!("{name} buffer too short")));
        }
        Ok(Self { buf, pos: 0 })
    }

    #[inline]
    pub fn new_msg(buf: &'a mut [u8], min_len: usize, msg: &str) -> Result<Self, SiftError> {
        check_encode_len(buf, min_len, msg)?;
        Ok(Self { buf, pos: 0 })
    }

    #[inline]
    pub fn raw(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    #[inline]
    pub fn slice_mut(&mut self, n: usize) -> &mut [u8] {
        let start = self.pos;
        self.pos += n;
        &mut self.buf[start..self.pos]
    }

    #[inline]
    pub fn pad_zero(&mut self, n: usize) {
        self.slice_mut(n).fill(0);
    }

    #[inline]
    pub fn write<T: WireSeqField>(&mut self, v: &T) -> Result<(), SiftError> {
        v.write_seq(self)
    }
}

pub trait WireSeqField: Sized {
    fn read_seq(r: &mut WireReader<'_>) -> Result<Self, SiftError>;
    fn write_seq(&self, w: &mut WireWriter<'_>) -> Result<(), SiftError>;
}

impl WireSeqField for u8 {
    #[inline]
    fn read_seq(r: &mut WireReader<'_>) -> Result<Self, SiftError> {
        Ok(r.slice(1)[0])
    }
    #[inline]
    fn write_seq(&self, w: &mut WireWriter<'_>) -> Result<(), SiftError> {
        w.slice_mut(1)[0] = *self;
        Ok(())
    }
}

macro_rules! impl_prim_seq_field {
    ($($ty:ty => $size:literal),* $(,)?) => {
        $(
            impl WireSeqField for $ty {
                #[inline]
                fn read_seq(r: &mut WireReader<'_>) -> Result<Self, SiftError> {
                    Ok(<$ty>::from_le_bytes(r.array::<$size>()?))
                }
                #[inline]
                fn write_seq(&self, w: &mut WireWriter<'_>) -> Result<(), SiftError> {
                    w.slice_mut($size).copy_from_slice(&self.to_le_bytes());
                    Ok(())
                }
            }
        )*
    };
}

impl_prim_seq_field!(
    u16 => 2,
    i16 => 2,
    u32 => 4,
    i32 => 4,
    u64 => 8,
    i64 => 8,
    f32 => 4,
    f64 => 8,
);

impl<const N: usize> WireSeqField for [u8; N] {
    #[inline]
    fn read_seq(r: &mut WireReader<'_>) -> Result<Self, SiftError> {
        let mut out = [0u8; N];
        out.copy_from_slice(r.slice(N));
        Ok(out)
    }
    #[inline]
    fn write_seq(&self, w: &mut WireWriter<'_>) -> Result<(), SiftError> {
        w.slice_mut(N).copy_from_slice(self);
        Ok(())
    }
}

macro_rules! impl_array_seq_field {
    ($($elem:ty => $zero:expr),* $(,)?) => {
        $(
            impl<const N: usize> WireSeqField for [$elem; N] {
                #[inline]
                fn read_seq(r: &mut WireReader<'_>) -> Result<Self, SiftError> {
                    let mut out = [$zero; N];
                    for slot in &mut out {
                        *slot = r.read()?;
                    }
                    Ok(out)
                }
                #[inline]
                fn write_seq(&self, w: &mut WireWriter<'_>) -> Result<(), SiftError> {
                    for elem in self {
                        w.write(elem)?;
                    }
                    Ok(())
                }
            }
        )*
    };
}

impl_array_seq_field!(
    u16 => 0,
    i16 => 0,
    u32 => 0,
    i32 => 0,
    u64 => 0,
    i64 => 0,
    f32 => 0.0,
    f64 => 0.0,
);

impl WireSeqField for crate::caps::SiftMetaCommon {
    #[inline]
    fn read_seq(r: &mut WireReader<'_>) -> Result<Self, SiftError> {
        Self::decode(r.slice(Self::WIRE_SIZE))
    }
    #[inline]
    fn write_seq(&self, w: &mut WireWriter<'_>) -> Result<(), SiftError> {
        self.encode(w.slice_mut(Self::WIRE_SIZE))
    }
}

pub use crate::impl_seq_wire_codec as impl_wire_codec;
