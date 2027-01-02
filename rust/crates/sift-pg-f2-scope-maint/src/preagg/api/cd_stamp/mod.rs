//! The changes of columns that the summaries of a preaggregate were made with.
mod check;
mod folded;

use super::super::distinct::SiftDictEnc;
use super::super::merge::SiftPreaggMergeDictsC;
use super::super::payload::{PayloadSection, PayloadShape};
use super::abi::{CDerivedBase, CPart, CPreaggIndexSpec};
use super::delta_merge::{merge_parts, sift_preagg_section_open};
use super::{CPreaggMergePart, CPreaggSectionOpener};
use crate::c::sift_host_free;
use crate::f2::consts::{F2C_PV_CD_BEGIN, F2C_PV_CD_READ, F2C_PV_CD_SERIALIZE, F2C_PV_CD_SLOT, SIFT_GSTATE_HAS_DELTA};
pub(crate) use crate::f2::preagg::common::sift_part_open_desc;
use crate::f2::preagg::common::{SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_PART_ID, SIFT_PREAGG_PART, f2c_phase_visit};
use crate::f2::preagg::pdl::derived_run::sift_host_derived_seg_corrupt;
use crate::host::{sift_col_delta_gran_map, sift_part_read_section};
use crate::preagg::derived::abi::SiftDerivedRecord;
use crate::shared::SiftPartDesc;
pub(crate) use check::*;
use core::ffi::c_void;
use core::ops::Range;
use core::ptr;
pub(crate) use folded::*;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::handles::*;
use sift_f2_part::granule_state::SIFT_GSTATE_HDR_APPLIED;
use sift_f2_preagg::cd_stamp::{CdDigest, cd_states, legacy_cd_states};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_col::host::types::CSiftPart;
use sift_pg_f2_storage::storage::abi::base::sift_f2d_ensure_gstate_compat_try;
use sift_pg_f2_storage::storage::part::granule_state::{GranuleStates, read_granule_states, write_granule_states};

#[inline]
pub(crate) const fn cd_equal(a: CdDigest, b: CdDigest) -> bool {
    a.h0 == b.h0 && a.h1 == b.h1
}
/// A digest for each of `ngranules` granules, in the current context, if any of them has changed columns.
pub(super) fn sift_preagg_cd_begin<'a>(
    cd_map: *const c_void,
    ngranules: u32,
) -> Result<Option<&'a mut [CdDigest]>, SiftError> {
    f2c_phase_visit(F2C_PV_CD_BEGIN);
    if cd_map.is_null() {
        return Ok(None);
    }
    // SAFETY: null is the current context.
    let cx = unsafe { McxtRef::from_raw(ptr::null_mut()) };
    cx.alloc_slice(&vec![CdDigest::default(); ngranules as usize]).map(Some)
}
pub extern "C" fn sift_preagg_cd_granule_digest(
    gm: Option<&SiftColDeltaGranMap>,
    att_bloom: u64,
    inputs: Option<&sift_abi::PgBitmapset>,
    store: Option<&SiftF2Store>,
) -> CdDigest {
    unsafe {
        super::exec_read::cd_granule_digest_exec(
            gm.map(|g| &*ptr::from_ref(g).cast::<super::abi::CColDeltaGranMap>()),
            att_bloom,
            inputs,
            store.map(|s| &*ptr::from_ref(s).cast::<super::abi::CF2Store>()),
        )
    }
}

/// The changed columns of a part of a base, as the summaries of an index see them.
#[derive(Clone, Copy, Debug)]
pub(super) struct SourceDeltas<'a> {
    pub(super) map: *const c_void,
    pub(super) spec: &'a CPreaggIndexSpec,
    pub(super) base: &'a CDerivedBase,
}

impl SourceDeltas<'_> {
    crate::scope::store::pg::pg_safe_methods! {
            /// # Safety
            /// The map is one of the base or null, and a guard catches the errors that PostgreSQL raises.
            pub(super) digest(&self, granule: u32) -> CdDigest => {
    if self.map.is_null() {
                return CdDigest::default();
            }
            let (spec, store) = (self.spec, self.base.store.cast::<SiftF2Store>());
            // SAFETY: the caller upholds the same contract.
            {
                let changes = sift_col_delta_gran_map(self.map.cast(), granule).cast::<SiftColDeltaGranMap>().as_ref();
                sift_preagg_cd_granule_digest(changes, spec.att_bloom, spec.input_leaves.as_ref(), store.as_ref())
            }
            };
        }
}

crate::scope::store::pg::pg_safe_fns! {
    /// Reads the stamps of a part into the current context, or returns null if it has none.
    ///
    /// # Safety
    /// The index is open, and `part` is the part of `record`.
    pub(super) read_stamps(index: &HostRel, record: &SiftDerivedRecord, part: &CSiftPart,) -> Result<*mut c_void, SiftError> => { f2c_phase_visit(F2C_PV_CD_READ); if record.link.flags & SIFT_DERIVED_BATCH_CD == 0 { return Ok(ptr::null_mut()); } if let Some(section) = read_granule_states(index, Some(part))? { return Ok(section.into_raw().cast()); } let mut len = 0; let old = guard(|| { sift_part_read_section(index.as_ptr(), part, SiftSectionTag::SecPreaggCdStamps as u16, &mut len).cast::<u8>() })?; if old.is_null() { return Ok(ptr::null_mut()); } let states: Option<Vec<_>> = { let states = legacy_cd_states(opt_slice(old, len as usize)).map(Iterator::collect); sift_host_free(old); states }; if let Some(states) = states { return Ok({ write_granule_states(&states, &[], SIFT_GSTATE_HDR_APPLIED)?.leak().as_mut_ptr().cast() }); } let detail = c"The pre-aggregate column delta stamp section is invalid."; Ok(guard(|| { sift_host_derived_seg_corrupt( index.as_ptr(), (*ptr::from_ref(part).cast::<CPart>()).hdr().part_gen, detail.as_ptr(), ) })?) };
}

pub extern "C" fn sift_preagg_cd_read(
    index: &HostRel,
    record: Option<&SiftDerivedRecord>,
    part: Option<&CSiftPart>,
) -> *mut SiftGranuleStateSec {
    let (Some(record), Some(part)) = (record, part) else {
        return ptr::null_mut();
    };
    crate::pg_result_val(Some(index), || read_stamps(index, record, part)).cast()
}

/// The digest of the changes that the summary of a granule was made with.
pub fn stamp_at(stamps: Option<GranuleStates<'_>>, slot: u32) -> CdDigest {
    f2c_phase_visit(F2C_PV_CD_SLOT);
    let state = stamps.and_then(|stamps| stamps.find(slot)).filter(|state| state.flags & SIFT_GSTATE_HAS_DELTA != 0);
    state.map_or_else(CdDigest::default, |state| CdDigest {
        delta_cut: state.delta_cut,
        h0: state.hash_lo,
        h1: state.hash_hi,
    })
}
/// Makes the stamps of some granules of a base part, and says whether one is about changed columns.
/// Returns `None` when the granules have neither changed columns nor deletes.
///
/// # Safety
/// The index is open, the deletes are those of the part or null, and the current context outlives `'a`.
pub(super) fn stamp_section<'a>(
    index: &HostRel,
    digests: Option<&[CdDigest]>,
    deletes: Option<sift_pg_f2_storage::storage::abi::Deletes<'_>>,
    part: &SiftPartDesc,
    granules: Range<u32>,
) -> Result<Option<(PayloadSection<'a>, bool)>, SiftError> {
    f2c_phase_visit(F2C_PV_CD_SERIALIZE);
    let settled = part.flags & SIFT_PART_FLAG_DV_SETTLED as u16 != 0;
    let dead_rows = |slot| deletes.map_or(0, |d| d.dead_count(granules.start + slot) as u32);
    let states: Vec<_> = cd_states(granules.len() as u32, digests, dead_rows, part.dv_gen, settled).collect();
    if states.is_empty() {
        return Ok(None);
    }
    let data = write_granule_states(&states, &[], SIFT_GSTATE_HDR_APPLIED)?;
    // SAFETY: as above.
    let bytes = unsafe {
        sift_f2d_ensure_gstate_compat_try(index)?;
        data.leak()
    };
    let changed = states.iter().any(|state| state.flags & SIFT_GSTATE_HAS_DELTA != 0);
    Ok(Some((PayloadSection::new(SiftSectionTag::SecGranuleState, bytes), changed)))
}

pub extern "C" fn sift_preagg_cd_prior_granule(
    base: &HostRel,
    entry: Option<&SiftPartitionEntry>,
    tail: Option<&SiftPartTailView>,
    version: u64,
    part_gen: u64,
    ngranules: u32,
    g: u32,
    snap: Option<&sift_abi::HostSnap>,
    att_bloom: u64,
    inputs: Option<&sift_abi::PgBitmapset>,
    store: Option<&SiftF2Store>,
    applied: CdDigest,
) -> *mut SiftColDeltaPartMap {
    crate::f2::preagg::pdl::preagg::sift_host_preagg_cd_prior_granule(
        base.as_ptr().cast(),
        entry.map_or(ptr::null(), ptr::from_ref).cast(),
        tail.map_or(ptr::null(), ptr::from_ref).cast(),
        version,
        part_gen,
        ngranules,
        g,
        snap,
        att_bloom,
        inputs.map_or(ptr::null(), ptr::from_ref).cast(),
        store.map_or(ptr::null(), ptr::from_ref),
        crate::f2::preagg::common::pod_cast(applied),
    )
    .cast()
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) read_derived_part_section(index: &HostRel, rec: &SiftDerivedRecord, tag: u16, len_out: &mut u64,) -> (*mut CSiftPart, *mut c_void) => { { let part = sift_part_open_desc(index.as_ptr(), &(*rec).part, SIFT_DERIVED_PART_ID); let data = sift_part_read_section(index.as_ptr(), part, tag, len_out); (part, data) } };
}
/// Merges the summaries of the granules of a part into the one of the part. Returns `None` if they cannot be merged.
///
/// # Safety
/// The index is open, `dicts` is null or has a dictionary or null for each column, and the current context
/// outlives `'a`.
pub(crate) unsafe fn sift_preagg_rollup_partials<'a>(
    index: &HostRel,
    dicts: *const *const SiftDictEnc,
    shape: PayloadShape,
    partials: &[u8],
) -> Option<&'a [u8]> {
    if partials.is_empty() {
        return None;
    }
    let PayloadShape { level, ncols, rows, ngranules, granule_rows } = shape;
    let opener = CPreaggSectionOpener {
        index: index.as_ptr(),
        ncols,
        level: level as u8,
        _pad0: [0; 3],
        granule_rows,
        _pad1: 0,
    };
    let dictionaries = SiftPreaggMergeDictsC { base: dicts, derived: ptr::null(), ncols, nderived: 0 };
    // SAFETY: the caller upholds the same contract.
    let part = sift_preagg_section_open(&opener, partials, rows, ngranules);
    let whole = CPreaggMergePart::whole(index.as_ptr(), part, ptr::null());
    merge_parts(&[whole], SIFT_PREAGG_PART as i32, Some(&dictionaries))
}
