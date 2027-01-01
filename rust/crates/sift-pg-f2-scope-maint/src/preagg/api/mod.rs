pub mod abi;
pub mod am;
pub mod build_cube;
pub mod build_idx;
pub mod build_read;
pub mod cd_stamp;
pub mod contrib_tree;
pub mod delta_merge;
pub mod engine_v2;
pub mod exec_read;
pub mod fold_changes;
pub mod merge;
pub mod merge_parts;
pub(crate) mod row_filter;
pub mod spec_build;
pub mod synopsis_kll;
#[cfg(feature = "testing")]
pub mod test_oracle;
#[cfg(feature = "testing")]
pub mod test_stats;
use super::merge::PartCodes;
use crate::shared::CPreaggPart;
use core::ffi::c_int;
/// C-ABI mirror of `SiftPreaggSectionOpener` (`src/col/f2/preagg/ffi.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggSectionOpener {
    pub index: *mut sift_abi::HostRel,
    pub ncols: c_int,
    pub level: u8,
    pub _pad0: [u8; 3],
    pub granule_rows: u32,
    pub _pad1: u32,
}
/// C-ABI mirror of `SiftPreaggMergePart` (`src/col/f2/preagg/ffi.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggMergePart {
    pub rel: *mut sift_abi::HostRel,
    pub part: *const CPreaggPart,
    pub first_gran: u32,
    /// Zero takes all granules of the part.
    pub ngrans: u32,
    pub(crate) codes: *const PartCodes,
}
impl CPreaggMergePart {
    pub(crate) fn whole(rel: *mut sift_abi::HostRel, part: *const CPreaggPart, codes: *const PartCodes) -> Self {
        Self { rel, part, first_gran: 0, ngrans: 0, codes }
    }
}
sift_pg_base::from_zeros!(CPreaggMergePart);
/// C-ABI mirror of `SiftPreaggSoaSample` (`src/col/f2/journal.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPreaggSoaSample {
    pub cells: f64,
    pub blocks: u32,
    pub lead_keys: u32,
}
