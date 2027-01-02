/// C-ABI mirror of `SiftF2Bound` in `src/core/scan_types.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF2Bound {
    pub active: bool,
    pub desc: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub worst_null: bool,
    pub value: i64,
}
pub use crate::abi::sift_types::CTimeStride;
