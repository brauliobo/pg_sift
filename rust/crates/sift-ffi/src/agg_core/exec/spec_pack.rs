//! Flat integer buffer encoder/decoder for `SiftAggCol`, `SiftAggBin`, and `SiftAggExt`
//! replacing integer list packing boilerplate in `src/agg/spec_pack.c`.

use core::ffi::c_int;

pub use super::expr_str::CSiftAggCol;

/// C-ABI mirror of `SiftAggBin` (`src/agg/engine.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggBin {
    pub key: c_int,
    pub stride_us: i64,
    pub origin: i64,
    pub date_source: bool,
    pub out_date: bool,
    pub status: c_int,
}

const _: () = {
    assert!(core::mem::size_of::<CSiftAggCol>() == 44);
    assert!(core::mem::size_of::<CSiftAggBin>() == 32);
};
