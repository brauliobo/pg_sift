//! C-ABI data shared by aggregate execution and `sift-ffi` (plan abi unnest).

use core::ffi::c_void;
use core::ptr;

/// C-ABI mirror of `SiftAggInCol` (`src/agg/batch_source.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggInCol {
    pub attno: i16,
    pub typid: u32,
    pub r#type: u32,
    pub scale: i16,
    pub prec: u8,
    pub path: *const c_void,
    pub numeric_match: *const c_void,
    pub jsonb_cast: bool,
    pub jint: bool,
}

impl Default for CSiftAggInCol {
    fn default() -> Self {
        Self {
            attno: 0,
            typid: 0,
            r#type: 0,
            scale: 0,
            prec: 0,
            path: ptr::null(),
            numeric_match: ptr::null(),
            jsonb_cast: false,
            jint: false,
        }
    }
}
