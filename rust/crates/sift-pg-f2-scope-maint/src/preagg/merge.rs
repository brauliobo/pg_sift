use super::api::engine_v2::{sift_preagg_dist_span_read, sift_preagg_gran_dist_read};
use super::distinct::SiftDictEnc;
use crate::host::part_buf_append;
use crate::shared::{CPreaggGran, SiftPartBuf, SiftPreaggDistRef};
use core::ffi::c_int;
use core::ptr;
use sift_f2_preagg::merge_exec::MergeGroupsState;
use sift_f2_preagg::wire::{PreaggDistRef, SIFT_DERIVED_LEAF_BASE, SIFT_PDIST_PATCHED};
use sift_host::SiftError;
use sift_pg_base::guard::{free_opt, opt_slice};
use sift_pg_base::pg::pg_try_call;
/// C-ABI mirror of `SiftPreaggMergeDicts` in `src/col/f2/preagg/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggMergeDictsC {
    pub base: *const *const SiftDictEnc,
    pub derived: *const *const SiftDictEnc,
    pub ncols: c_int,
    pub nderived: c_int,
}
impl SiftPreaggMergeDictsC {
    /// Returns the number of strings in the merged dictionary of `leaf`, or `None` if the leaf has no dictionary.
    pub(crate) unsafe fn dict_len(&self, leaf: u16) -> Option<u32> {
        let (dicts, n, at) = if leaf >= SIFT_DERIVED_LEAF_BASE {
            (self.derived, self.nderived, leaf - SIFT_DERIVED_LEAF_BASE)
        } else {
            (self.base, self.ncols, leaf)
        };
        unsafe { opt_slice(dicts, n.max(0) as usize).get(usize::from(at))?.as_ref().map(|d| d.n) }
    }
}
/// Maps the dictionary codes of one input part to the merged dictionaries. A null map keeps the codes.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct PartCodes {
    /// One map per base column.
    pub base: *mut *const u32,
    pub derived: [*const u32; 2],
}
impl PartCodes {
    pub(crate) unsafe fn map(&self, leaf: u16, code: u32) -> u32 {
        unsafe {
            let map = if leaf >= SIFT_DERIVED_LEAF_BASE {
                self.derived.get(usize::from(leaf - SIFT_DERIVED_LEAF_BASE)).copied().unwrap_or(ptr::null())
            } else {
                *self.base.add(usize::from(leaf))
            };
            if map.is_null() { code } else { *map.add(code as usize) }
        }
    }
}
/// Reads the distinct sets and sketches that the cells of one granule refer to.
pub(crate) struct SidecarReader {
    rel: *mut sift_abi::HostRel,
    gran: *const CPreaggGran,
}
impl SidecarReader {
    /// # Safety
    /// `rel` must be the open relation of `gran`, and both must outlive the reader.
    pub(crate) unsafe fn new(rel: *mut sift_abi::HostRel, gran: *const CPreaggGran) -> Self {
        Self { rel, gran }
    }
    pub(crate) fn sketch(&self, off: u32, len: u32) -> Result<Vec<u8>, SiftError> {
        unsafe {
            let data =
                pg_try_call(|| sift_preagg_dist_span_read(self.rel, (*self.gran).pp, u64::from(off), u64::from(len)))?;
            let bytes = opt_slice(data, len as usize).to_vec();
            free_opt(data);
            Ok(bytes)
        }
    }
    pub(crate) fn distinct(&self, dref: PreaggDistRef) -> Result<Vec<u8>, SiftError> {
        let cref = SiftPreaggDistRef { off: dref.off, len: dref.len, mode: dref.mode, count: dref.count };
        unsafe {
            let data = pg_try_call(|| sift_preagg_gran_dist_read(self.rel, self.gran, &cref))?;
            let bytes = opt_slice(data, usize::from(dref.len)).to_vec();
            if dref.mode & SIFT_PDIST_PATCHED == 0 {
                free_opt(data);
            }
            Ok(bytes)
        }
    }
}
/// Appends the merged groups to `cells` and `dist` and empties `groups`.
/// Returns false if the result is larger than a section may be.
pub(crate) unsafe fn emit_merged_groups(
    groups: &mut MergeGroupsState,
    dicts: Option<&SiftPreaggMergeDictsC>,
    cells: &mut SiftPartBuf,
    dist: &mut SiftPartBuf,
) -> Result<bool, SiftError> {
    let (mut cell_bytes, mut dist_bytes) = (Vec::new(), Vec::new());
    let dict_len = |leaf| dicts.and_then(|d| unsafe { d.dict_len(leaf) });
    if groups.emit_groups(&dict_len, cells.len, dist.len, &mut cell_bytes, &mut dist_bytes).is_none() {
        return Ok(false);
    }
    unsafe { append_sections(cells, &cell_bytes, dist, &dist_bytes) }
}
pub(crate) unsafe fn append_sections(
    cells: &mut SiftPartBuf,
    cell_bytes: &[u8],
    dist: &mut SiftPartBuf,
    dist_bytes: &[u8],
) -> Result<bool, SiftError> {
    unsafe { pg_try_call(|| part_buf_append(cells, cell_bytes) && part_buf_append(dist, dist_bytes)) }
}
