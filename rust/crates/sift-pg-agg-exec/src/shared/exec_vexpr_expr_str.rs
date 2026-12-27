use core::ffi::c_int;
/// C-ABI mirror of `SiftAggCol` in `src/agg/engine.h`.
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
    pub src: u32,
    pub dim: c_int,
    pub slot: c_int,
    pub derive: c_int,
    pub collid: u32,
}
