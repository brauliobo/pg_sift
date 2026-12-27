//! Compact sequential little-endian wire cursor & fixed-layout struct codec macro.

use sift_host::SiftError;

pub(crate) struct LeReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> LeReader<'a> {
    #[inline]
    pub(crate) fn open(buf: &'a [u8], min_len: usize, name: &str) -> Result<Self, SiftError> {
        if buf.len() < min_len {
            return Err(SiftError::CorruptIndex {
                msg: format!("{name} truncated"),
                detail: String::new(),
            });
        }
        Ok(Self { buf, pos: 0 })
    }

    #[inline]
    pub(crate) fn take(&mut self, n: usize) -> &'a [u8] {
        let out = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        out
    }

    #[inline]
    pub(crate) fn get<T: LeField>(&mut self) -> T {
        T::from_le_reader(self)
    }
}

pub(crate) struct LeWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> LeWriter<'a> {
    #[inline]
    pub(crate) fn open(buf: &'a mut [u8], min_len: usize, name: &str) -> Result<Self, SiftError> {
        if buf.len() < min_len {
            return Err(SiftError::InvalidParam {
                msg: format!("{name} buffer too short"),
            });
        }
        Ok(Self { buf, pos: 0 })
    }

    #[inline]
    pub(crate) fn take_mut(&mut self, n: usize) -> &mut [u8] {
        let start = self.pos;
        self.pos += n;
        &mut self.buf[start..self.pos]
    }

    #[inline]
    pub(crate) fn put<T: LeField>(&mut self, v: &T) {
        v.to_le_writer(self);
    }
}

pub(crate) trait LeField: Sized {
    fn from_le_reader(r: &mut LeReader<'_>) -> Self;
    fn to_le_writer(&self, w: &mut LeWriter<'_>);
}

impl LeField for u8 {
    #[inline]
    fn from_le_reader(r: &mut LeReader<'_>) -> Self {
        r.take(1)[0]
    }
    #[inline]
    fn to_le_writer(&self, w: &mut LeWriter<'_>) {
        w.take_mut(1)[0] = *self;
    }
}

macro_rules! impl_le_prim {
    ($($t:ty => $n:literal),* $(,)?) => {
        $(
            impl LeField for $t {
                #[inline]
                fn from_le_reader(r: &mut LeReader<'_>) -> Self {
                    <$t>::from_le_bytes(r.take($n).try_into().unwrap())
                }
                #[inline]
                fn to_le_writer(&self, w: &mut LeWriter<'_>) {
                    w.take_mut($n).copy_from_slice(&self.to_le_bytes());
                }
            }
        )*
    };
}

impl_le_prim!(u16 => 2, u32 => 4, u64 => 8, i64 => 8);

impl<const N: usize> LeField for [u8; N] {
    #[inline]
    fn from_le_reader(r: &mut LeReader<'_>) -> Self {
        let mut out = [0u8; N];
        out.copy_from_slice(r.take(N));
        out
    }
    #[inline]
    fn to_le_writer(&self, w: &mut LeWriter<'_>) {
        w.take_mut(N).copy_from_slice(self);
    }
}

macro_rules! impl_le_arr {
    ($($t:ty),* $(,)?) => {
        $(
            impl<const N: usize> LeField for [$t; N] {
                #[inline]
                fn from_le_reader(r: &mut LeReader<'_>) -> Self {
                    let mut out = [0; N];
                    for slot in &mut out {
                        *slot = r.get();
                    }
                    out
                }
                #[inline]
                fn to_le_writer(&self, w: &mut LeWriter<'_>) {
                    for v in self {
                        w.put(v);
                    }
                }
            }
        )*
    };
}

impl_le_arr!(u32, u64, i64);

macro_rules! impl_le_codec {
    ($ty:ident, $size:expr, { $($field:ident),* $(,)? }) => {
        impl $ty {
            #[allow(dead_code)]
            pub fn decode(bytes: &[u8]) -> Result<Self, sift_host::SiftError> {
                let mut r = crate::wire_io::LeReader::open(bytes, $size, stringify!($ty))?;
                Ok(Self {
                    $($field: r.get(),)*
                })
            }

            pub fn encode(&self, dst: &mut [u8]) -> Result<(), sift_host::SiftError> {
                let mut w = crate::wire_io::LeWriter::open(dst, $size, stringify!($ty))?;
                $(w.put(&self.$field);)*
                Ok(())
            }
        }
    };
}

pub(crate) use impl_le_codec;
