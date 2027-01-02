#![forbid(unsafe_code)]

//! Complete Format 2.0–2.5 on-disk wire registry, page envelope & pre-commit
//! validators, 128-bit measure masks, daymasks, ver 1/2 key marks, Block 0
//! planner synopses (`PCSY`, `CPSY`, `SPSY`), derived ledger `DerivedRootV0..V4`
//! / `EpochKey` / `SortedEpochs`, and `TRME` ver 1/2 `TransformLog` codecs.

pub mod abi_base_abi_types;
pub mod abi_consts;
pub mod abi_granule_gp_wire_types;
pub mod abi_granule_wire_types;
pub mod abi_structs_abi_types;
pub mod alprd_encode;
pub mod caps;
pub mod codec_cfilt_wire_types;
pub mod common;
pub mod cost_est;
pub mod daymask;
pub mod derived_core_abi_types;
pub mod epoch_wire;
pub mod key_journal;
pub mod key_marks;
pub mod le;
pub mod lookup_deps;
pub mod meas_mask;
pub mod page_append;
pub mod rdep;
pub mod root_dml_heap_probe_wire_types;
pub mod root_dml_track_records;
pub mod root_dml_write_records;
pub mod root_journal_prims_abi_types;
pub mod root_outputs;
pub mod root_plan_choices_records;
pub mod root_tail_prims_abi_types;
pub mod scan_cost;
pub mod scan_wire_types;
pub mod scope_abi_types;
pub mod size_census;
pub mod store_abi_types;
pub mod store_op_dispatch_scan_records;
pub mod synopses;
pub mod tags;
pub mod tail_pass;
pub mod tail_plan;
pub mod tier_core_wire_types;
pub mod transform_log;
pub mod tstride;

pub use sift_page::page;

/// Generates sequential little-endian `decode`/`encode` methods for fixed-size wire structs.
#[macro_export]
macro_rules! impl_seq_wire_codec {
    ($ty:ident, $size:expr, { $($field:ident),* $(,)? }) => {
        impl $ty {
            pub fn decode(bytes: &[u8]) -> Result<Self, sift_host::SiftError> {
                let mut r = $crate::le::WireReader::new(bytes, $size, stringify!($ty))?;
                Ok(Self {
                    $($field: r.read()?,)*
                })
            }

            pub fn encode(&self, dst: &mut [u8]) -> Result<(), sift_host::SiftError> {
                let mut w = $crate::le::WireWriter::new(dst, $size, stringify!($ty))?;
                $(w.write(&self.$field)?;)*
                Ok(())
            }
        }
    };
    (infallible_encode $ty:ident, $size:expr, { $($field:ident),* $(,)? }) => {
        impl $ty {
            pub fn decode(bytes: &[u8]) -> Result<Self, sift_host::SiftError> {
                let mut r = $crate::le::WireReader::new(bytes, $size, stringify!($ty))?;
                Ok(Self {
                    $($field: r.read()?,)*
                })
            }

            pub fn encode(&self, dst: &mut [u8]) {
                let mut w = $crate::le::WireWriter::raw(dst);
                $(let _ = w.write(&self.$field);)*
            }
        }
    };
    (
        custom $ty:ident,
        size = $size:expr,
        trunc = $trunc:expr,
        detail = $det:expr,
        short = $short:expr,
        { $($field:ident),* $(,)? }
    ) => {
        impl $ty {
            pub fn decode(buf: &[u8]) -> Result<Self, sift_host::SiftError> {
                let mut r = $crate::le::WireReader::new_with_detail(buf, $size, $trunc, $det)?;
                Ok(Self {
                    $($field: r.read()?,)*
                })
            }

            pub fn encode(&self, dst: &mut [u8]) -> Result<(), sift_host::SiftError> {
                let mut w = $crate::le::WireWriter::new_msg(dst, $size, $short)?;
                $(w.write(&self.$field)?;)*
                Ok(())
            }
        }
    };
    (vec_encode_into $ty:ident, $size:expr, { $($body:tt)* }) => {
        impl $ty {
            pub const WIRE_SIZE: usize = $size;

            pub fn encode_into(&self, buf: &mut Vec<u8>) {
                let start = buf.len();
                buf.resize(start + Self::WIRE_SIZE, 0);
                let mut w = $crate::le::WireWriter::raw(&mut buf[start..]);
                $crate::impl_seq_wire_codec!(@write self, w; $($body)*);
            }

            pub fn decode(bytes: &[u8]) -> Result<Self, sift_host::SiftError> {
                let mut r = $crate::le::WireReader::new_data(bytes, Self::WIRE_SIZE, stringify!($ty))?;
                $crate::impl_seq_wire_codec!(@read r, []; $($body)*)
            }
        }
    };
    (vec_encode $ty:ident, $size:expr, { $($body:tt)* }) => {
        impl $ty {
            pub fn encode(&self, out: &mut Vec<u8>) {
                let start = out.len();
                out.resize(start + $size, 0);
                let mut w = $crate::le::WireWriter::raw(&mut out[start..]);
                $crate::impl_seq_wire_codec!(@write self, w; $($body)*);
            }

            pub fn decode(bytes: &[u8]) -> Result<Self, sift_host::SiftError> {
                let mut r = $crate::le::WireReader::new_data(bytes, $size, stringify!($ty))?;
                $crate::impl_seq_wire_codec!(@read r, []; $($body)*)
            }
        }
    };
    (@write $self:ident, $w:ident;) => {};
    (@write $self:ident, $w:ident; pad($n:expr) $(, $($rest:tt)*)?) => {
        $w.pad_zero($n);
        $crate::impl_seq_wire_codec!(@write $self, $w; $($($rest)*)?);
    };
    (@write $self:ident, $w:ident; $field:ident $(, $($rest:tt)*)?) => {
        let _ = $w.write(&$self.$field);
        $crate::impl_seq_wire_codec!(@write $self, $w; $($($rest)*)?);
    };
    (@read $r:ident, [$($acc:ident,)*];) => {
        Ok(Self { $($acc,)* })
    };
    (@read $r:ident, [$($acc:ident,)*]; pad($n:expr) $(, $($rest:tt)*)?) => {{
        $r.skip($n);
        $crate::impl_seq_wire_codec!(@read $r, [$($acc,)*]; $($($rest)*)?)
    }};
    (@read $r:ident, [$($acc:ident,)*]; $field:ident $(, $($rest:tt)*)?) => {{
        let $field = $r.read()?;
        $crate::impl_seq_wire_codec!(@read $r, [$($acc,)* $field,]; $($($rest)*)?)
    }};
    (tier $ty:ident, $size:expr, { $($field:ident),* $(,)? }) => {
        impl $ty {
            pub const WIRE_SIZE: usize = $size;

            pub fn encode(&self, dst: &mut [u8]) {
                let mut w = $crate::le::WireWriter::raw(dst);
                $(let _ = w.write(&self.$field);)*
            }

            pub fn decode(src: &[u8]) -> crate::TierResult<Self> {
                let mut r = $crate::le::WireReader::new(src, Self::WIRE_SIZE, stringify!($ty))?;
                Ok(Self {
                    $($field: r.read()?,)*
                })
            }
        }
    };
    (option_array $ty:ident, $size:expr, { $($field:ident),* $(,)? }) => {
        impl $ty {
            pub fn decode(bytes: &[u8]) -> Option<Self> {
                if bytes.len() < $size {
                    return None;
                }
                let mut r = $crate::le::WireReader::raw(bytes);
                Some(Self {
                    $($field: r.read().ok()?,)*
                })
            }

            pub fn encode(&self) -> [u8; $size] {
                let mut out = [0u8; $size];
                let mut w = $crate::le::WireWriter::raw(&mut out);
                $(let _ = w.write(&self.$field);)*
                out
            }
        }
    };
    (tier_array $ty:ident, $size:expr, { $($field:ident),* $(,)? }) => {
        impl $ty {
            pub const WIRE_SIZE: usize = $size;

            pub fn encode(&self) -> [u8; Self::WIRE_SIZE] {
                let mut out = [0u8; Self::WIRE_SIZE];
                let mut w = $crate::le::WireWriter::raw(&mut out);
                $(let _ = w.write(&self.$field);)*
                out
            }

            pub fn decode(src: &[u8]) -> crate::TierResult<Self> {
                let mut r = $crate::le::WireReader::new(src, Self::WIRE_SIZE, stringify!($ty))?;
                Ok(Self {
                    $($field: r.read()?,)*
                })
            }
        }
    };
    (tier_infallible $ty:ident, $size:expr, { $($field:ident),* $(,)? }) => {
        impl $ty {
            pub const WIRE_SIZE: usize = $size;

            pub fn encode(&self, dst: &mut [u8]) {
                let mut w = $crate::le::WireWriter::raw(dst);
                $(let _ = w.write(&self.$field);)*
            }

            pub fn decode(src: &[u8]) -> Self {
                let mut r = $crate::le::WireReader::raw(src);
                Self {
                    $($field: r.read().unwrap_or_default(),)*
                }
            }
        }
    };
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
