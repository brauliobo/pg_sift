//! C-ABI data shared by aggregate execution and `sift-ffi` (exec vexpr expr str).

use core::ffi::c_int;

/// C-ABI mirror of `SiftAggCol` in `src/agg/engine.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggCol {
    pub attno: c_int,
    pub typid: u32,
    pub scale: c_int,
    pub jleaf: c_int,
    pub jmember: c_int,
    pub jtype: bool,
    pub jsonb_cast: bool,
    pub jint: bool,
    pub src: u32,
    pub dim: c_int,
    pub slot: c_int,
    pub derive: c_int,
    pub collid: u32,
}

#[cfg(feature = "host-pg")]
impl CSiftAggCol {
    #[inline]
    pub const fn zeroed() -> Self {
        Self {
            attno: 0,
            typid: 0,
            collid: 0,
            scale: 0,
            jleaf: 0,
            jmember: 0,
            jtype: false,
            jsonb_cast: false,
            jint: false,
            src: 0,
            dim: 0,
            slot: 0,
            derive: 0,
        }
    }
}
