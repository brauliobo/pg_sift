//! C-ABI data shared by aggregate execution and `sift-ffi` (f2 two core).

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggPgIn {
    pub typid: u32,
    pub scale: i32,
}
