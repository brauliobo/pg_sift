//! Little-endian byte decoding and encoding helpers for on-disk wire formats.

use sift_host::SiftError;

pub(crate) use sift_abi::bytes::{
    i16_at, i64_at, put_i16_at, put_i64_at, put_u16_at, put_u32_at, put_u64_at, u16_at, u32_at,
    u64_at,
};

// ---------------------------------------------------------------------------
// Sequential little-endian wire cursor & fixed-layout struct codec macro
// ---------------------------------------------------------------------------

pub(crate) struct WireReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    #[inline]
    pub(crate) fn new(buf: &'a [u8], min_len: usize, name: &str) -> Result<Self, SiftError> {
        if buf.len() < min_len {
            return Err(SiftError::CorruptIndex {
                msg: format!("{name} truncated"),
                detail: String::new(),
            });
        }
        Ok(Self { buf, pos: 0 })
    }

    #[inline]
    pub(crate) fn slice(&mut self, n: usize) -> &'a [u8] {
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        s
    }

    #[inline]
    pub(crate) fn read<T: WireField>(&mut self) -> Result<T, SiftError> {
        T::read_wire(self)
    }
}

pub(crate) struct WireWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> WireWriter<'a> {
    #[inline]
    pub(crate) fn new(buf: &'a mut [u8], min_len: usize, name: &str) -> Result<Self, SiftError> {
        if buf.len() < min_len {
            return Err(SiftError::InvalidParam {
                msg: format!("{name} buffer too short"),
            });
        }
        Ok(Self { buf, pos: 0 })
    }

    #[inline]
    pub(crate) fn raw(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    #[inline]
    pub(crate) fn slice_mut(&mut self, n: usize) -> &mut [u8] {
        let start = self.pos;
        self.pos += n;
        &mut self.buf[start..self.pos]
    }

    #[inline]
    pub(crate) fn write<T: WireField>(&mut self, v: &T) -> Result<(), SiftError> {
        v.write_wire(self)
    }
}

pub(crate) trait WireField: Sized {
    fn read_wire(r: &mut WireReader<'_>) -> Result<Self, SiftError>;
    fn write_wire(&self, w: &mut WireWriter<'_>) -> Result<(), SiftError>;
}

impl WireField for u8 {
    #[inline]
    fn read_wire(r: &mut WireReader<'_>) -> Result<Self, SiftError> {
        Ok(r.slice(1)[0])
    }
    #[inline]
    fn write_wire(&self, w: &mut WireWriter<'_>) -> Result<(), SiftError> {
        w.slice_mut(1)[0] = *self;
        Ok(())
    }
}

macro_rules! impl_int_wire_field {
    ($($ty:ty => $size:literal),* $(,)?) => {
        $(
            impl WireField for $ty {
                #[inline]
                fn read_wire(r: &mut WireReader<'_>) -> Result<Self, SiftError> {
                    let s = r.slice($size);
                    Ok(<$ty>::from_le_bytes(s.try_into().unwrap()))
                }
                #[inline]
                fn write_wire(&self, w: &mut WireWriter<'_>) -> Result<(), SiftError> {
                    w.slice_mut($size).copy_from_slice(&self.to_le_bytes());
                    Ok(())
                }
            }
        )*
    };
}

impl_int_wire_field!(u16 => 2, i16 => 2, u32 => 4, u64 => 8, i64 => 8);

impl<const N: usize> WireField for [u8; N] {
    #[inline]
    fn read_wire(r: &mut WireReader<'_>) -> Result<Self, SiftError> {
        let mut out = [0u8; N];
        out.copy_from_slice(r.slice(N));
        Ok(out)
    }
    #[inline]
    fn write_wire(&self, w: &mut WireWriter<'_>) -> Result<(), SiftError> {
        w.slice_mut(N).copy_from_slice(self);
        Ok(())
    }
}

macro_rules! impl_array_wire_field {
    ($($elem:ty),* $(,)?) => {
        $(
            impl<const N: usize> WireField for [$elem; N] {
                #[inline]
                fn read_wire(r: &mut WireReader<'_>) -> Result<Self, SiftError> {
                    let mut out = [0; N];
                    for slot in &mut out {
                        *slot = r.read()?;
                    }
                    Ok(out)
                }
                #[inline]
                fn write_wire(&self, w: &mut WireWriter<'_>) -> Result<(), SiftError> {
                    for elem in self {
                        w.write(elem)?;
                    }
                    Ok(())
                }
            }
        )*
    };
}

impl_array_wire_field!(i16, u32, u64, i64);

impl WireField for sift_f2_wire::caps::SiftMetaCommon {
    #[inline]
    fn read_wire(r: &mut WireReader<'_>) -> Result<Self, SiftError> {
        Self::decode(r.slice(Self::WIRE_SIZE))
    }
    #[inline]
    fn write_wire(&self, w: &mut WireWriter<'_>) -> Result<(), SiftError> {
        self.encode(w.slice_mut(Self::WIRE_SIZE))
    }
}

/// Generates `decode(&[u8]) -> Result<Self, SiftError>` and
/// `encode(&self, &mut [u8]) -> Result<(), SiftError>` for a fixed-size wire struct
/// whose fields are stored sequentially in little-endian order.
macro_rules! impl_wire_codec {
    ($ty:ident, $size:expr, { $($field:ident),* $(,)? }) => {
        #[allow(dead_code)]
        impl $ty {
            pub fn decode(bytes: &[u8]) -> Result<Self, sift_host::SiftError> {
                let mut r = crate::le::WireReader::new(bytes, $size, stringify!($ty))?;
                Ok(Self {
                    $($field: r.read()?,)*
                })
            }

            pub fn encode(&self, dst: &mut [u8]) -> Result<(), sift_host::SiftError> {
                let mut w = crate::le::WireWriter::new(dst, $size, stringify!($ty))?;
                $(w.write(&self.$field)?;)*
                Ok(())
            }
        }
    };
    (infallible_encode $ty:ident, $size:expr, { $($field:ident),* $(,)? }) => {
        impl $ty {
            pub fn decode(bytes: &[u8]) -> Result<Self, sift_host::SiftError> {
                let mut r = crate::le::WireReader::new(bytes, $size, stringify!($ty))?;
                Ok(Self {
                    $($field: r.read()?,)*
                })
            }

            pub fn encode(&self, dst: &mut [u8]) {
                let mut w = crate::le::WireWriter::raw(dst);
                $(let _ = w.write(&self.$field);)*
            }
        }
    };
}

pub(crate) use impl_wire_codec;
