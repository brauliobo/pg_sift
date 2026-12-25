//! Flat integer buffer encoder/decoder for `SiftAggCol`, `SiftAggBin`, and `SiftAggExt`
//! replacing integer list packing boilerplate in `src/agg/spec_pack.c`.

use core::ffi::c_int;

/// C-ABI mirror of `SiftAggCol` (`src/agg/engine.h`, 44 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggCol {
    pub attno: c_int,
    pub typid: u32,
    pub scale: c_int,
    pub jleaf: c_int,
    pub jmember: c_int,
    pub jtype: bool,
    pub jsonb_cast: bool,
    pub jint: bool,
    pub src: c_int,
    pub dim: c_int,
    pub slot: c_int,
    pub derive: c_int,
    pub collid: u32,
}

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
