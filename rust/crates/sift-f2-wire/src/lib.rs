#![forbid(unsafe_code)]

//! Complete Format 2.0–2.5 on-disk wire registry, page envelope & pre-commit
//! validators, 128-bit measure masks, daymasks, ver 1/2 key marks, Block 0
//! planner synopses (`PCSY`, `CPSY`, `SPSY`), derived ledger `DerivedRootV0..V4`
//! / `EpochKey` / `SortedEpochs`, and `TRME` ver 1/2 `TransformLog` codecs.

pub mod caps;
pub mod common;
pub mod cost_est;
pub mod daymask;
pub mod epoch_wire;
pub mod key_journal;
pub mod key_marks;
pub mod meas_mask;
pub mod page;
pub mod rdep;
pub mod scan_cost;
pub mod size_census;
pub mod synopses;
pub mod tags;
pub mod tail_pass;
pub mod tail_plan;
pub mod transform_log;

pub(crate) mod le {
    pub(crate) use sift_abi::bytes::{
        i16_at, i32_at, i64_at, put_i16_at, put_i32_at, put_i64_at, put_u16_at, put_u32_at,
        put_u64_at, u16_at, u32_at, u64_at,
    };

    #[inline]
    pub(crate) fn f32_at(buf: &[u8], off: usize) -> f32 {
        f32::from_bits(u32_at(buf, off))
    }

    #[inline]
    pub(crate) fn f64_at(buf: &[u8], off: usize) -> f64 {
        f64::from_bits(u64_at(buf, off))
    }

    #[inline]
    pub(crate) fn put_f32_at(buf: &mut [u8], off: usize, v: f32) {
        put_u32_at(buf, off, v.to_bits());
    }

    #[inline]
    pub(crate) fn put_f64_at(buf: &mut [u8], off: usize, v: f64) {
        put_u64_at(buf, off, v.to_bits());
    }

    pub(crate) trait WireCodec: Sized {
        const WIRE_SIZE: usize;
        fn decode_wire(bytes: &[u8]) -> Result<Self, sift_host::SiftError>;
        fn encode_wire(&self, dst: &mut [u8]) -> Result<(), sift_host::SiftError>;
    }

    pub(crate) trait WireField: Sized {
        fn read_wire(buf: &[u8], off: usize) -> Result<Self, sift_host::SiftError>;
        fn write_wire(&self, dst: &mut [u8], off: usize) -> Result<(), sift_host::SiftError>;
    }

    impl WireField for u8 {
        #[inline]
        fn read_wire(buf: &[u8], off: usize) -> Result<Self, sift_host::SiftError> {
            Ok(buf[off])
        }
        #[inline]
        fn write_wire(&self, dst: &mut [u8], off: usize) -> Result<(), sift_host::SiftError> {
            dst[off] = *self;
            Ok(())
        }
    }

    macro_rules! impl_scalar_wire_field {
        ($($ty:ty => $get:ident, $put:ident;)*) => {
            $(
                impl WireField for $ty {
                    #[inline]
                    fn read_wire(buf: &[u8], off: usize) -> Result<Self, sift_host::SiftError> {
                        Ok($get(buf, off))
                    }
                    #[inline]
                    fn write_wire(&self, dst: &mut [u8], off: usize) -> Result<(), sift_host::SiftError> {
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
        fn read_wire(buf: &[u8], off: usize) -> Result<Self, sift_host::SiftError> {
            let mut out = [0u8; N];
            out.copy_from_slice(&buf[off..off + N]);
            Ok(out)
        }
        #[inline]
        fn write_wire(&self, dst: &mut [u8], off: usize) -> Result<(), sift_host::SiftError> {
            dst[off..off + N].copy_from_slice(self);
            Ok(())
        }
    }

    impl<const N: usize> WireField for [u16; N] {
        #[inline]
        fn read_wire(buf: &[u8], off: usize) -> Result<Self, sift_host::SiftError> {
            let mut out = [0u16; N];
            for (i, slot) in out.iter_mut().enumerate() {
                *slot = u16_at(buf, off + i * 2);
            }
            Ok(out)
        }
        #[inline]
        fn write_wire(&self, dst: &mut [u8], off: usize) -> Result<(), sift_host::SiftError> {
            for (i, &v) in self.iter().enumerate() {
                put_u16_at(dst, off + i * 2, v);
            }
            Ok(())
        }
    }

    impl<T: WireCodec + Copy + Default, const N: usize> WireField for [T; N] {
        #[inline]
        fn read_wire(buf: &[u8], off: usize) -> Result<Self, sift_host::SiftError> {
            let mut out = [T::default(); N];
            for (i, slot) in out.iter_mut().enumerate() {
                *slot = T::decode_wire(&buf[off + i * T::WIRE_SIZE..])?;
            }
            Ok(out)
        }
        #[inline]
        fn write_wire(&self, dst: &mut [u8], off: usize) -> Result<(), sift_host::SiftError> {
            for (i, item) in self.iter().enumerate() {
                item.encode_wire(&mut dst[off + i * T::WIRE_SIZE..])?;
            }
            Ok(())
        }
    }

    #[inline]
    pub(crate) fn check_decode_len(
        bytes: &[u8],
        need: usize,
        msg: &str,
        with_detail: bool,
    ) -> Result<(), sift_host::SiftError> {
        if bytes.len() < need {
            return Err(sift_host::SiftError::new(
                sift_host::SiftErrorKind::CorruptIndex {
                    msg: msg.to_owned(),
                    detail: if with_detail {
                        format!("need {need} bytes, got {}", bytes.len())
                    } else {
                        String::new()
                    },
                },
            ));
        }
        Ok(())
    }

    #[inline]
    pub(crate) fn check_encode_len(
        dst: &[u8],
        need: usize,
        msg: &str,
    ) -> Result<(), sift_host::SiftError> {
        if dst.len() < need {
            return Err(sift_host::SiftError::new(
                sift_host::SiftErrorKind::InvalidParam {
                    msg: msg.to_owned(),
                },
            ));
        }
        Ok(())
    }

    pub(crate) fn encode_slice<T: WireCodec>(
        items: &[T],
        dst: &mut [u8],
        at: &mut usize,
    ) -> Result<(), sift_host::SiftError> {
        for item in items {
            item.encode_wire(&mut dst[*at..])?;
            *at += T::WIRE_SIZE;
        }
        Ok(())
    }

    pub(crate) fn decode_vec<T: WireCodec>(
        src: &[u8],
        at: &mut usize,
        count: usize,
    ) -> Result<Vec<T>, sift_host::SiftError> {
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(T::decode_wire(&src[*at..])?);
            *at += T::WIRE_SIZE;
        }
        Ok(out)
    }
}

macro_rules! impl_wire_codec {
    (
        $ty:ty,
        size = $size:expr,
        decode_msg = $dmsg:expr,
        decode_detail = $ddet:expr,
        fields = [ $( $field:ident : $fty:ty => $off:expr ),* $(,)? ]
        $(, validate = |$v:ident| $check:block )?
    ) => {
        impl $ty {
            pub const WIRE_SIZE: usize = $size;

            pub fn decode(bytes: &[u8]) -> Result<Self, sift_host::SiftError> {
                $crate::le::check_decode_len(bytes, Self::WIRE_SIZE, $dmsg, $ddet)?;
                let val = Self {
                    $( $field: <$fty as $crate::le::WireField>::read_wire(bytes, $off)?, )*
                };
                $(
                    let $v = &val;
                    $check
                )?
                Ok(val)
            }

            pub fn encode(&self, dst: &mut [u8]) -> Result<(), sift_host::SiftError> {
                $crate::le::check_encode_len(
                    dst,
                    Self::WIRE_SIZE,
                    concat!(stringify!($ty), " output buffer too short"),
                )?;
                $( <$fty as $crate::le::WireField>::write_wire(&self.$field, dst, $off)?; )*
                Ok(())
            }
        }

        impl $crate::le::WireCodec for $ty {
            const WIRE_SIZE: usize = Self::WIRE_SIZE;
            #[inline]
            fn decode_wire(bytes: &[u8]) -> Result<Self, sift_host::SiftError> {
                Self::decode(bytes)
            }
            #[inline]
            fn encode_wire(&self, dst: &mut [u8]) -> Result<(), sift_host::SiftError> {
                self.encode(dst)
            }
        }

        impl $crate::le::WireField for $ty {
            #[inline]
            fn read_wire(buf: &[u8], off: usize) -> Result<Self, sift_host::SiftError> {
                Self::decode(&buf[off..off + Self::WIRE_SIZE])
            }
            #[inline]
            fn write_wire(&self, dst: &mut [u8], off: usize) -> Result<(), sift_host::SiftError> {
                self.encode(&mut dst[off..off + Self::WIRE_SIZE])
            }
        }
    };
    (
        $ty:ty,
        size = $size:expr,
        fields = [ $( $field:ident : $fty:ty => $off:expr ),* $(,)? ]
        $(, validate = |$v:ident| $check:block )?
    ) => {
        $crate::impl_wire_codec!(
            $ty,
            size = $size,
            decode_msg = concat!(stringify!($ty), " truncated"),
            decode_detail = false,
            fields = [ $( $field : $fty => $off ),* ]
            $(, validate = |$v| $check )?
        );
    };
}

pub(crate) use impl_wire_codec;
