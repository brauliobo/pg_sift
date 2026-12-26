//! C-ABI data shared by aggregate execution and `sift-ffi` (ile keys src).

use crate::shared::f1_abi_src::SiftAggInputC;
use core::ffi::c_void;

/// C-ABI mirror of `SiftAggRelSource` (`src/agg/source_rel.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggRelSource {
    pub reloid: u32,
    pub heapoid: u32,
    pub is_table: bool,
    pub scan_relid: u32,
    pub input: SiftAggInputC,
    pub ix: *mut c_void,
    pub part_att: *const i16,
}
