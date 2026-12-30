pub mod abi;
pub mod am;
pub mod build_cd;
pub mod build_cube;
pub mod build_idx;
pub mod build_read;
pub mod cd_stamp;
pub mod contrib_tree;
pub mod delta_merge;
pub mod engine_v2;
pub mod exec_read;
pub mod merge_exec;
pub mod merge_idx;
pub mod merge_parts;
pub mod merge_relink;
pub mod merge_runs;
pub mod spec_build;
pub mod stream_img;
pub mod synopsis_kll;
#[cfg(feature = "testing")]
pub mod test_oracle;
#[cfg(feature = "testing")]
pub mod test_stats;
use super::distinct::SiftDictEnc;
use super::merge::PartCodes;
use crate::shared::{CPreaggPart, SiftPartDesc};
use core::ffi::{c_int, c_void};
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
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggPriorImageRemap {
    pub images: *mut c_void,
    pub prior_dicts: *const *const SiftDictEnc,
    pub local: *const c_void,
    pub ncols: c_int,
    pub _pad0: u32,
}
/// C-ABI mirror of `SiftPreaggDvGran` (`src/col/f2/journal.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggDvGran {
    pub granule: u32,
    pub nrows: u16,
    pub _pad0: u16,
    pub rows: *mut u16,
}
/// C-ABI mirror of `SiftPreaggDvPart` (`src/col/f2/journal.h`, 328 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggDvPart {
    pub desc: SiftPartDesc,
    pub part_id: u32,
    pub ngrans: c_int,
    pub grans: *mut CPreaggDvGran,
}
/// C-ABI mirror of `SiftPreaggSoaSample` (`src/col/f2/journal.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPreaggSoaSample {
    pub cells: f64,
    pub blocks: u32,
    pub lead_keys: u32,
}
/// C-ABI mirror of `SiftContribTreeOut` (`src/col/f2/journal.h`, 24 bytes).
#[derive(Copy, Clone, Debug, Default)]
#[repr(C)]
pub struct CContribTreeOut {
    pub nodes: *mut crate::preagg::derived::abi::SiftDerivedRecord,
    pub carried: *mut bool,
    pub nnodes: c_int,
    pub cap: c_int,
}
pub(super) unsafe fn try_append_copied_sec(
    index: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
    secs: *mut crate::shared::CSecInput,
    nsecs: &mut c_int,
    read_fn: unsafe extern "C" fn(
        *mut sift_abi::HostRel,
        *const sift_pg_col::host::types::CSiftPart,
        u16,
        *mut u64,
    ) -> *mut c_void,
) {
    unsafe {
        let mut len = 0u64;
        let data = read_fn(index, part, tag, &mut len);
        if !data.is_null() && len > 0 {
            let idx = *nsecs as usize;
            *secs.add(idx) =
                crate::shared::CSecInput { tag, data: data.cast(), len, ..crate::shared::CSecInput::default() };
            *nsecs += 1;
        }
    }
}

sift_pg_base::from_zeros!(CContribTreeOut);
