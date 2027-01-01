use super::dict::{dict_enc_strings, part_dict_strings};
use super::distinct::SiftDictEnc;
use super::format_24_ext_write_allowed;
use super::meta::SiftPreaggFamilyMeta;
use crate::guard::opt_slice;
use crate::preagg::api::abi::CPreaggIndexSpec;
use crate::preagg::derived::abi::SiftDerivedLinkHeader;
use crate::shared::CSiftTransformPreaggCorrs;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
pub use sift_f2_preagg::corr_abi_types::{SiftPreaggCorrFilterC, SiftPreaggCostSynopsisCubeC};
use sift_f2_preagg::corr_apply::{
    ApplyCorrectionsSectionArgs, ContribPatchPart, CorrFilter, CorrRecord, apply_corrections_section,
    patch_contrib_sections,
};
use sift_f2_preagg::wire::SIFT_PREAGG_MAX_CUBES;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_f2_storage::host::SiftPartDictC;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftContribPatchInputC {
    pub sec_data: *const u8,
    pub sec_len: u64,
    pub dicts: *const *const SiftPartDictC,
    pub ndicts: c_int,
}
/// C-ABI mirror of `SiftPreaggCostSynopsisHdr` in `src/col/f2/journal.h` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggCostSynopsisHdrC {
    pub magic: u32,
    pub version: u16,
    pub ncubes: u16,
    pub flags: u32,
    pub crc32c: u32,
    pub derived_link_gen: u64,
    pub derived_link_blk: u32,
    pub nderived_links: u32,
    pub link_hdr: SiftDerivedLinkHeader,
    pub sample_part_bytes: u64,
    pub fm_total_stream_bytes: u64,
    pub fm_grain: u8,
    pub pad0: u8,
    pub fm_ncond_preds: u16,
    pub fm_flags: u32,
}
const _: () = assert!(size_of::<SiftPreaggCostSynopsisHdrC>() == 104);
use crate::f2::consts::{
    SIFT_PAG_FAMILY_META_MAGIC, SIFT_PAG_FAMILY_META_VERSION, SIFT_PSYN_HAS_FAMILY_META, SIFT_PSYN_IS_GLOBAL,
};
/// C-ABI mirror of `SiftPreaggCostSynopsis` in `src/col/f2/journal.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggCostSynopsisC {
    pub hdr: SiftPreaggCostSynopsisHdrC,
    pub cube: [SiftPreaggCostSynopsisCubeC; SIFT_PREAGG_MAX_CUBES],
}
/// Copies a section into the current memory context.
///
/// # Safety
/// The context outlives `'a`.
unsafe fn copy_section<'a>(section: Option<Vec<u8>>) -> Result<Option<&'a [u8]>, SiftError> {
    let Some(bytes) = section.filter(|bytes| !bytes.is_empty()) else {
        return Ok(None);
    };
    // SAFETY: the caller upholds the same contract.
    Ok(Some(unsafe { McxtRef::from_raw(ptr::null_mut()) }.alloc_slice(&bytes)?))
}
/// Applies the row corrections of a compaction to a serialized section of an index without a predicate.
/// Returns `None` if the section does not keep enough state for them.
///
/// # Safety
/// The dictionaries and the corrections are those of the index, and the current context outlives `'a`.
pub(crate) unsafe fn sift_preagg_apply_corrections<'a>(
    spec: &CPreaggIndexSpec,
    section: &[u8],
    dicts: *const *const SiftDictEnc,
    ngranules: u32,
    by_granule: bool,
    corrs: *const CSiftTransformPreaggCorrs,
    filters: &[SiftPreaggCorrFilterC],
) -> Option<&'a [u8]> {
    unsafe {
        let corrs = corrs.as_ref().filter(|corrs| corrs.complete)?;
        if !spec.predicate.is_null() || section.is_empty() {
            return None;
        }
        crate::pg_result_val(core::ptr::null_mut(), || {
            let ncols = spec.plan.ncols.max(0) as usize;
            let dicts: Vec<_> =
                opt_slice(dicts, ncols).iter().map(|d| d.as_ref().map(|d| dict_enc_strings(d))).collect();
            let rows = opt_slice(corrs.corrs, corrs.ncorrs as usize);
            let rows: Vec<CorrRecord> = rows.iter().map(CorrRecord::from).collect();
            let filters: Vec<CorrFilter> = filters.iter().map(CorrFilter::from).collect();
            copy_section(apply_corrections_section(ApplyCorrectionsSectionArgs {
                pa_data: section,
                group_leaf: spec.group_leaf,
                dicts: &dicts,
                ngranules,
                by_granule,
                corrs: &rows,
                payload: opt_slice(corrs.payload, corrs.payload_bytes as usize),
                filters: &filters,
                allow_seek: format_24_ext_write_allowed(),
            }))
        })
    }
}
/// Adds and subtracts the sections of children to and from the section of a prior node.
///
/// # Safety
/// The inputs have their sections and dictionaries, and the current context outlives `'a`.
pub(crate) unsafe fn patched_contrib_section<'a>(
    prior: &SiftContribPatchInputC,
    added: &[SiftContribPatchInputC],
    retired: &[SiftContribPatchInputC],
) -> Result<Option<&'a [u8]>, SiftError> {
    let part = |input: &SiftContribPatchInputC| unsafe {
        let dicts = opt_slice(input.dicts, input.ndicts.max(0) as usize);
        ContribPatchPart {
            sec_bytes: opt_slice(input.sec_data, input.sec_len as usize),
            dicts: dicts.iter().map(|d| d.as_ref().map(|d| part_dict_strings(d))).collect(),
        }
    };
    let parts = |inputs: &[SiftContribPatchInputC]| -> Vec<_> { inputs.iter().map(part).collect() };
    let patched = patch_contrib_sections(&part(prior), &parts(added), &parts(retired), format_24_ext_write_allowed());
    // SAFETY: the caller upholds the same contract.
    unsafe { copy_section(patched) }
}
impl SiftPreaggCostSynopsisC {
    /// The family statistics that the synopsis carries, or empty ones.
    pub(crate) fn family_meta(&self) -> SiftPreaggFamilyMeta {
        let mut out: SiftPreaggFamilyMeta = sift_pg_base::zero::FromZeros::new_zeroed();
        let (hdr, ncubes) = (&self.hdr, usize::from(self.hdr.ncubes));
        if (hdr.flags & SIFT_PSYN_HAS_FAMILY_META) == 0 || !(1..=SIFT_PREAGG_MAX_CUBES).contains(&ncubes) {
            return out;
        }
        out.hdr.magic = SIFT_PAG_FAMILY_META_MAGIC;
        out.hdr.version = SIFT_PAG_FAMILY_META_VERSION;
        out.hdr.ncubes = hdr.ncubes;
        out.hdr.grain = hdr.fm_grain;
        out.hdr.ncond_preds = hdr.fm_ncond_preds;
        out.hdr.flags = hdr.fm_flags;
        out.hdr.total_stream_bytes = hdr.fm_total_stream_bytes;
        for (k, (dc, sc)) in out.cube.iter_mut().zip(&self.cube).take(ncubes).enumerate() {
            dc.cube_idx = k as u8;
            dc.ndims = sc.fm_ndims;
            dc.nmeasures = sc.fm_nmeasures;
            dc.ncond_streams = sc.fm_ncond_streams;
            dc.cell_count = sc.fm_cell_count;
            dc.elem_count = sc.fm_elem_count;
            dc.member_row_count = sc.fm_member_row_count;
            dc.stream_bytes = sc.fm_stream_bytes;
            dc.block_count = sc.fm_block_count;
        }
        out
    }
    /// Stores family statistics if they describe the same cubes.
    pub(crate) fn set_family_meta(&mut self, fm: &SiftPreaggFamilyMeta, is_global: bool) {
        let ncubes = fm.hdr.ncubes;
        if !(1..=SIFT_PREAGG_MAX_CUBES).contains(&usize::from(ncubes)) {
            return;
        }
        if self.hdr.ncubes == 0 {
            self.hdr.ncubes = ncubes;
        }
        if ncubes != self.hdr.ncubes {
            return;
        }
        self.hdr.flags |= SIFT_PSYN_HAS_FAMILY_META | if is_global { SIFT_PSYN_IS_GLOBAL } else { 0 };
        self.hdr.fm_total_stream_bytes = fm.hdr.total_stream_bytes;
        self.hdr.fm_grain = fm.hdr.grain;
        self.hdr.fm_ncond_preds = fm.hdr.ncond_preds;
        self.hdr.fm_flags = fm.hdr.flags;
        for (dc, sc) in self.cube.iter_mut().zip(&fm.cube).take(usize::from(ncubes)) {
            dc.fm_cell_count = sc.cell_count;
            dc.fm_elem_count = sc.elem_count;
            dc.fm_member_row_count = sc.member_row_count;
            dc.fm_stream_bytes = sc.stream_bytes;
            dc.fm_block_count = sc.block_count;
            dc.fm_ndims = sc.ndims;
            dc.fm_nmeasures = sc.nmeasures;
            dc.fm_ncond_streams = sc.ncond_streams;
        }
    }
}
sift_pg_base::from_zeros!(SiftPreaggCostSynopsisC);

sift_pg_base::from_zeros!(SiftPreaggCostSynopsisHdrC);
