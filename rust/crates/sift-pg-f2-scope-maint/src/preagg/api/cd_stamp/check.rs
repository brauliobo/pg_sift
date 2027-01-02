//! Compares what the records of an index were made with to what their base part holds now.
use super::super::abi::{CColDeltaGranMap, CPreaggPartInput};
use super::*;
use crate::f2::consts::{
    F2C_PV_CD_DICTS_MATCH, F2C_PV_CD_DIRTY_GRANULES, F2C_PV_CD_IMAGE_DELETES, F2C_PV_CD_PART_DV,
    F2C_PV_CD_RECORD_CURRENT, F2C_PV_CD_SAME_DICT, F2C_PV_CD_SOURCE_CURRENT,
};
use crate::f2::preagg::common::{
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_UNSETTLED_DV, bms_is_member,
    sift_col_delta_part_map_free,
};
use crate::f2::preagg::derived_host_plan::CPlanSnapshot;
use crate::f2::preagg::dict::{dict_enc_strings, part_dict_strings};
use crate::f2::preagg::pdl::preagg::{load_column_deltas, read_part_deletes};
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedSourcePart};
use crate::preagg::dict::load_part_dict;
use sift_abi::PgBitmapset;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_f2_preagg::cd_stamp::sorted_u16_subset;
use sift_pg_base::pg::ast::bms_iter;
use sift_pg_base::pg::mcxt::PgMemCtx;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_f2_storage::host::SiftPartDictC;
use sift_pg_f2_storage::storage::abi::Deletes;
use sift_pg_f2_storage::storage::lookup::impact::mark_granules;

crate::scope::store::pg::pg_safe_fns! {
    /// Finds the granules of a part whose changed columns are not those that the records were made with.
    /// Marks each of them in `dirty`, or stops at the first when there is none. Without a spec or a snapshot all are stale.
    ///
    /// # Safety
    /// The relations are open, and what the base and the records point to is valid.
    pub(crate) stale_granules(index: &HostRel, base: &CDerivedBase, spec: Option<&CPreaggIndexSpec>, snapshot: Option<&CPlanSnapshot>, ledger: &SiftDerivedLedger, source: &SiftDerivedSourcePart, mut dirty: Option<&mut [u64]>,) -> Result<bool, SiftError> => {
f2c_phase_visit(if dirty.is_some() { F2C_PV_CD_DIRTY_GRANULES } else { F2C_PV_CD_SOURCE_CURRENT });
    let (Some(spec), Some(_)) = (spec, snapshot) else {
        return Ok(true);
    };
    let (part, by_granule) = (&source.part, ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS);
    // SAFETY: the caller has the base open.
    let base_rel = { &*base.rel };
    let map = load_column_deltas(base_rel, snapshot, source.part_id, part.part_gen, part.ngranules, spec.att_bloom)?;
    let deltas = SourceDeltas { map: map.cast_const().cast(), spec, base };
    let (mut at, mut stale) = (ledger.lower(part.part_gen)?, false);
    while let Some(record) = ledger.next_of(part.part_gen, &mut at)? {
        let granules =
            if by_granule { record.granule..record.granule + record.granule_span() } else { 0..part.ngranules };
        stale |= dirty.is_none() && record.link.derived_gen == 0
            // SAFETY: as above.
            || record_stale(index, &deltas, &record, granules, dirty.as_deref_mut())?;
        if !by_granule || (stale && dirty.is_none()) {
            break;
        }
    }
    if !map.is_null() {
        // SAFETY: the map was made above.
        guard(|| { sift_col_delta_part_map_free(map.cast::<sift_abi::handles::SiftColDeltaPartMap>().as_mut()) })?;
    }
    Ok(stale)
    };
}

crate::scope::store::pg::pg_safe_fns! {
    /// # Safety
    /// As for [`stale_granules`].
    record_stale(index: &HostRel, deltas: &SourceDeltas<'_>, record: &SiftDerivedRecord, granules: Range<u32>, mut dirty: Option<&mut [u64]>,) -> Result<bool, SiftError> => {
if dirty.is_none() {
        f2c_phase_visit(F2C_PV_CD_RECORD_CURRENT);
    }
    let stamped = record.link.derived_gen != 0 && record.link.flags & SIFT_DERIVED_BATCH_CD != 0;
    if !stamped && deltas.map.is_null() {
        return Ok(false);
    }
    // SAFETY: the current context outlives the call.
    let current = { McxtRef::from_raw(ptr::null_mut()) };
    let scratch = if stamped { Some(PgMemCtx::small(current, c"sift preagg cd check")?) } else { None };
    let stamps = match &scratch {
        // SAFETY: the caller upholds the same contract, and the stamps live as long as `scratch`.
        Some(scratch) => scratch.mcxt().switch(|| {
            let index = index.as_ptr();
            let part = guard(|| sift_part_open_desc(index, &record.part, SIFT_DERIVED_PART_ID))?;
            Ok::<_, SiftError>(GranuleStates::from_section(sift_pg_base::pg::borrow::PgRef::from_raw(
                read_stamps(sift_pg_base::pg::held(index), record, &*part)?.cast(),
            )))
        })?,
        None => None,
    };
    let first = record.granule - record.slice_offset();
    // SAFETY: the caller upholds the same contract.
    Ok(guard(|| {
        let mut stale = false;
        for g in granules {
            if cd_equal(deltas.digest(g), stamp_at(stamps, g - first)) {
                continue;
            }
            stale = true;
            match &mut dirty {
                Some(dirty) => mark_granules(dirty, g..g + 1),
                None => break,
            }
        }
        stale
    })?)
    };
}

/// Reads the deletes that a summary of a whole part was made without, or returns null when they are not known.
///
/// # Safety
/// The index is open, and `granules` are those of the base part.
pub(crate) fn part_deletes<'a>(
    index: &HostRel,
    record: &SiftDerivedRecord,
    granules: &[CSiftGranuleDesc],
) -> Result<Option<Deletes<'a>>, SiftError> {
    f2c_phase_visit(F2C_PV_CD_PART_DV);
    let link = &record.link;
    if link.derived_gen == 0 || link.src_dv_gen == 0 || link.flags & SIFT_DERIVED_UNSETTLED_DV != 0 {
        return Ok(None);
    }
    let mut len = 0;
    // SAFETY: the caller upholds the same contract. The list was read with its length.
    let list = guard(|| unsafe {
        let (_, list) = read_derived_part_section(index, record, SiftSectionTag::SecDelvec as u16, &mut len);
        opt_slice(list.cast::<u8>(), len as usize)
    })?;
    read_part_deletes(list, link.src_gen, link.src_dv_gen, granules)
}

fn same_dictionary(stored: Option<&SiftPartDictC>, base: Option<&SiftDictEnc>) -> bool {
    match (stored, base) {
        (Some(stored), Some(base)) => stored.n == base.n && part_dict_strings(stored) == dict_enc_strings(base),
        (stored, base) => stored.is_none() && base.is_none(),
    }
}

crate::scope::store::pg::pg_safe_fns! {
    /// Whether the codes of a stored part mean the same strings as those of its base.
    ///
    /// # Safety
    /// The index is open, and `part` is the part of `record`. A dictionary is valid or null, and so is `local`.
    pub(crate) dicts_match(index: *mut HostRel, record: &SiftDerivedRecord, part: *const CSiftPart, spec: &CPreaggIndexSpec, local: *const PgBitmapset, dicts: &[*const SiftDictEnc],) -> Result<bool, SiftError> => {
f2c_phase_visit(F2C_PV_CD_DICTS_MATCH);
    if record.link.flags & SIFT_DERIVED_BASE_DICT_REF != 0 {
        return Ok(local.is_null());
    }
    // SAFETY: the caller upholds the same contract.
    Ok(guard(|| {
        bms_iter(spec.dict_leaves.cast()).filter(|&leaf| !bms_is_member(leaf, local)).all(|leaf| {
            let stored = load_part_dict(index.cast::<sift_abi::HostRel>().as_ref(), &*part, leaf);
            f2c_phase_visit(F2C_PV_CD_SAME_DICT);
            same_dictionary(stored.as_ref(), dicts[leaf as usize].as_ref())
        })
    })?)
    };
}

/// A stored part with images of its dictionaries, and the deletes that it was made without.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StoredImages<'a> {
    pub(crate) record: &'a SiftDerivedRecord,
    pub(crate) part: *const CSiftPart,
    pub(crate) deletes: Option<Deletes<'a>>,
    /// The granule of the base that the first list of deletes is about.
    pub(crate) first: u32,
}

crate::scope::store::pg::pg_safe_fns! {
    /// Whether the images of a stored part still hold every string of some granules, as they are read now with `input`.
    ///
    /// # Safety
    /// The index is open, and what the arguments point to is valid.
    pub(crate) images_cover(index: &HostRel, images: StoredImages<'_>, input: &CPreaggPartInput, spec: &CPreaggIndexSpec, predicate_attrs: Option<&PgBitmapset>, granules: Range<u32>,) -> Result<bool, SiftError> => {
f2c_phase_visit(F2C_PV_CD_IMAGE_DELETES);
    let stored = images.deletes.map_or(&[][..], Deletes::dirty_granules);
    // SAFETY: `input.base` and `input.dv` are valid for this call.
    let (base, current) = { (&*input.base, input.dv.as_ref().map(|dv| Deletes::from_ref(dv))) };
    for dead in stored {
        let g = images.first + dead.granule_id;
        if !granules.contains(&g) {
            continue;
        }
        // SAFETY: `dead.rows` has `dead.ndead` entries.
        let old_rows = { opt_slice(dead.rows, dead.ndead.max(0) as usize) };
        let Some(now) = current.filter(|d| d.granule(g).is_some()) else {
            return Ok(false);
        };
        if !sorted_u16_subset(old_rows, now.dead_rows(g)) {
            return Ok(false);
        }
    }
    if input.cd_map.is_null() {
        return Ok(true);
    }
    let local = input.local_dicts.cast_const();
    // SAFETY: the caller upholds the same contract.
    let watch = guard(|| {
        super::super::exec_read::image_cd_watch_exec(&*base.store, local.as_ref(), predicate_attrs, base)
    })?;
    if watch == 0 {
        return Ok(true);
    }
    // SAFETY: as above.
    let stamps = {
        GranuleStates::from_section(sift_pg_base::pg::borrow::PgRef::from_raw(
            read_stamps(index, images.record, &*images.part)?.cast(),
        ))
    };
    let deltas = SourceDeltas { map: input.cd_map.cast_const(), spec, base };
    let first = images.record.granule - images.record.slice_offset();
    // SAFETY: as above.
    Ok(guard(|| {
        granules.into_iter().all(|g| {
            let changes = sift_col_delta_gran_map(deltas.map.cast(), g).cast::<CColDeltaGranMap>().as_ref();
            changes.is_none_or(|changes| changes.attnum_bloom & watch == 0)
                || cd_equal(deltas.digest(g), stamp_at(stamps, g - first))
        })
    })?)
    };
}
