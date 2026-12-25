//! Direct Rust orchestration replacing `src/col/f2/preagg/*.c` non-PG modules.

pub mod abi;
pub mod am_bridge;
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

use core::ffi::{c_int, c_void};

use crate::f2_derived_compact_ffi::SiftPartDesc;
use crate::r3_f2_pc_ffi::preagg_v2_wire::CPreaggPart;

use super::preagg_distinct::SiftDictEnc;

/// C-ABI mirror of `SiftPreaggSectionOpener` (`src/col/f2/preagg/merge.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggSectionOpener {
    pub index: *mut c_void,
    pub ncols: c_int,
    pub level: u8,
    pub _pad0: [u8; 3],
    pub granule_rows: u32,
    pub _pad1: u32,
}

/// C-ABI mirror of `SiftPreaggMergePart` (`src/col/f2/preagg/merge.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggMergePart {
    pub rel: *mut c_void,
    pub part: *const CPreaggPart,
    pub cube: c_int,
    pub first_gran: u32,
    pub ngrans: u32,
    pub _pad0: u32,
    pub remap: Option<unsafe extern "C" fn(*const c_void, u16, u32) -> u32>,
    pub remap_arg: *const c_void,
}

/// Callback type `SiftPreaggMergeRead`.
pub type CPreaggMergeRead = unsafe extern "C" fn(*const c_void, c_int) -> CPreaggMergePart;

/// C-ABI mirror of `SiftPreaggPriorImageRemap` (`src/col/f2/preagg/image.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggPriorImageRemap {
    pub images: *mut c_void,
    pub prior_dicts: *const *const SiftDictEnc,
    pub local: *const c_void,
    pub ncols: c_int,
    pub _pad0: u32,
}

/// C-ABI mirror of `SiftPreaggDvGran` (`src/col/f2/preagg/am.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggDvGran {
    pub granule: u32,
    pub nrows: u16,
    pub _pad0: u16,
    pub rows: *mut u16,
}

/// C-ABI mirror of `SiftPreaggDvPart` (`src/col/f2/preagg/am.h`, 328 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggDvPart {
    pub desc: SiftPartDesc,
    pub part_id: u32,
    pub ngrans: c_int,
    pub grans: *mut CPreaggDvGran,
}

/// C-ABI mirror of `SiftPreaggSoaSample` (`src/col/f2/preagg/cost_synopsis.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPreaggSoaSample {
    pub cells: f64,
    pub blocks: u32,
    pub lead_keys: u32,
}

/// C-ABI mirror of `SiftContribTreeOut` (`src/col/f2/preagg/contrib_tree.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CContribTreeOut {
    pub nodes: *mut super::derived_abi::SiftDerivedRecord,
    pub carried: *mut bool,
    pub nnodes: c_int,
    pub cap: c_int,
}

/// Reads `tag` from `part` and appends it to `secs[*nsecs]` if non-empty.
///
/// # Safety
/// All pointers must be valid.
pub(super) unsafe fn try_append_copied_sec(
    index: *mut c_void,
    part: *const c_void,
    tag: u16,
    secs: *mut crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::CSecInput,
    nsecs: *mut c_int,
    read_fn: unsafe extern "C" fn(*mut c_void, *const c_void, u16, *mut u64) -> *mut c_void,
) {
    // SAFETY: delegates section read and writes to `secs[*nsecs]`.
    unsafe {
        let mut len = 0u64;
        let data = read_fn(index, part, tag, &mut len);
        if !data.is_null() && len > 0 {
            let idx = *nsecs as usize;
            *secs.add(idx) = crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::CSecInput {
                tag,
                data,
                len,
                ..crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::CSecInput::default()
            };
            *nsecs += 1;
        }
    }
}
