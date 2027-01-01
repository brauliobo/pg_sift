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
pub unsafe extern "C" fn sift_preagg_cd_granule_digest(
    gm: *const SiftColDeltaGranMap,
    att_bloom: u64,
    inputs: *const sift_abi::PgBitmapset,
    store: *const SiftF2Store,
) -> CdDigest {
    unsafe { super::exec_read::cd_granule_digest_exec(gm.cast(), att_bloom, inputs, store.cast()) }
}

/// The changed columns of a part of a base, as the summaries of an index see them.
#[derive(Clone, Copy, Debug)]
pub(super) struct SourceDeltas<'a> {
    pub(super) map: *const c_void,
    pub(super) spec: &'a CPreaggIndexSpec,
    pub(super) base: &'a CDerivedBase,
}

impl SourceDeltas<'_> {
    /// # Safety
    /// The map is one of the base or null, and a guard catches the errors that PostgreSQL raises.
    pub(super) unsafe fn digest(&self, granule: u32) -> CdDigest {
        if self.map.is_null() {
            return CdDigest::default();
        }
        let (spec, store) = (self.spec, self.base.store.cast());
        // SAFETY: the caller upholds the same contract.
        unsafe {
            let changes = sift_col_delta_gran_map(self.map.cast(), granule).cast();
            sift_preagg_cd_granule_digest(changes, spec.att_bloom, spec.input_leaves, store)
        }
    }
}

/// Reads the stamps of a part into the current context, or returns null if it has none.
///
/// # Safety
/// The index is open, and `part` is the part of `record`.
pub(super) unsafe fn read_stamps(
    index: &HostRel,
    record: &SiftDerivedRecord,
    part: *const CSiftPart,
) -> Result<*mut c_void, SiftError> {
    f2c_phase_visit(F2C_PV_CD_READ);
    if record.link.flags & SIFT_DERIVED_BATCH_CD == 0 {
        return Ok(ptr::null_mut());
    }
    // SAFETY: the caller upholds the same contract.
    let section = unsafe { read_granule_states(index.as_ptr(), part) }?;
    if !section.is_null() {
        return Ok(section);
    }
    let mut len = 0;
    // SAFETY: as above.
    let old = guard(|| unsafe {
        sift_part_read_section(index.as_ptr(), part, SiftSectionTag::SecPreaggCdStamps as u16, &mut len).cast::<u8>()
    })?;
    if old.is_null() {
        return Ok(ptr::null_mut());
    }
    // SAFETY: the section was read with its length, and nothing refers to it afterwards.
    let states: Option<Vec<_>> = unsafe {
        let states = legacy_cd_states(opt_slice(old, len as usize)).map(Iterator::collect);
        sift_host_free(old);
        states
    };
    if let Some(states) = states {
        return Ok(write_granule_states(&states, &[], SIFT_GSTATE_HDR_APPLIED)?.0);
    }
    let detail = c"The pre-aggregate column delta stamp section is invalid.";
    // SAFETY: as above.
    Ok(guard(|| unsafe {
        sift_host_derived_seg_corrupt(index.as_ptr(), (*part.cast::<CPart>()).hdr().part_gen, detail.as_ptr())
    })?)
}

pub unsafe extern "C" fn sift_preagg_cd_read(
    index: *mut HostRel,
    record: *const SiftDerivedRecord,
    part: *const CSiftPart,
) -> *mut SiftGranuleStateSec {
    // SAFETY: the caller passes an open index and a part of the record.
    unsafe {
        let Some(record) = record.as_ref() else {
            return ptr::null_mut();
        };
        crate::pg_result_val(index.cast::<sift_abi::HostRel>().as_ref(), || read_stamps(&*index, record, part)).cast()
    }
}

/// The digest of the changes that the summary of a granule was made with.
pub(super) fn stamp_at(stamps: Option<GranuleStates<'_>>, slot: u32) -> CdDigest {
    f2c_phase_visit(F2C_PV_CD_SLOT);
    let state = stamps.and_then(|stamps| stamps.find(slot)).filter(|state| state.flags & SIFT_GSTATE_HAS_DELTA != 0);
    state.map_or_else(CdDigest::default, |state| CdDigest {
        delta_cut: state.delta_cut,
        h0: state.hash_lo,
        h1: state.hash_hi,
    })
}
pub unsafe fn sift_preagg_cd_slot(sec: *const c_void, slot: u32) -> CdDigest {
    // SAFETY: the caller passes a section that `sift_preagg_cd_read` returned, or null.
    stamp_at(unsafe { GranuleStates::from_section(sec) }, slot)
}

/// Makes the stamps of some granules of a base part, and says whether one is about changed columns.
/// Returns `None` when the granules have neither changed columns nor deletes.
///
/// # Safety
/// The index is open, the deletes are those of the part or null, and the current context outlives `'a`.
pub(super) unsafe fn stamp_section<'a>(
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
    let (data, len) = write_granule_states(&states, &[], SIFT_GSTATE_HDR_APPLIED)?;
    // SAFETY: as above.
    let bytes = unsafe {
        sift_f2d_ensure_gstate_compat_try(index)?;
        opt_slice(data.cast::<u8>(), len as usize)
    };
    let changed = states.iter().any(|state| state.flags & SIFT_GSTATE_HAS_DELTA != 0);
    Ok(Some((PayloadSection::new(SiftSectionTag::SecGranuleState, bytes), changed)))
}

pub unsafe extern "C" fn sift_preagg_cd_prior_granule(
    base: *mut HostRel,
    entry: *const SiftPartitionEntry,
    tail: *const SiftPartTailView,
    version: u64,
    part_gen: u64,
    ngranules: u32,
    g: u32,
    snap: *mut sift_abi::HostSnap,
    att_bloom: u64,
    inputs: *const sift_abi::PgBitmapset,
    store: *const SiftF2Store,
    applied: CdDigest,
) -> *mut SiftColDeltaPartMap {
    unsafe {
        crate::f2::preagg::pdl::preagg::sift_host_preagg_cd_prior_granule(
            base.cast(),
            entry.cast(),
            tail.cast(),
            version,
            part_gen,
            ngranules,
            g,
            snap.cast::<sift_abi::HostSnap>().as_ref(),
            att_bloom,
            inputs.cast(),
            store,
            crate::f2::preagg::common::pod_cast(applied),
        )
        .cast()
    }
}
pub(crate) unsafe fn read_derived_part_section(
    index: &HostRel,
    rec: *const SiftDerivedRecord,
    tag: u16,
    len_out: &mut u64,
) -> (*mut CSiftPart, *mut c_void) {
    unsafe {
        let part = sift_part_open_desc(index.as_ptr(), &(*rec).part, SIFT_DERIVED_PART_ID);
        let data = sift_part_read_section(index.as_ptr(), part, tag, len_out);
        (part, data)
    }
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
    unsafe {
        let part = sift_preagg_section_open(&opener, partials, rows, ngranules);
        let whole = CPreaggMergePart::whole(index.as_ptr(), part, ptr::null());
        merge_parts(&[whole], SIFT_PREAGG_PART as i32, Some(&dictionaries))
    }
}
