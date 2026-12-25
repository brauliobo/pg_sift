//! Split submodule of `cd_stamp`.

use super::*;

unsafe fn cd_check_record_granules(
    index: *mut c_void,
    base: *const c_void,
    spec: *const c_void,
    record: *const SiftDerivedRecord,
    cd_map: *const c_void,
    start: u32,
    ng: u32,
    dirty_bits: *mut u64,
    stop_first: bool,
) -> u32 {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let cspec = spec.cast::<super::super::abi::CPreaggIndexSpec>();
        let att_bloom = (*cspec).att_bloom;
        let inputs = (*cspec).input_leaves as *const c_void;
        let store = (*base.cast::<super::super::abi::CDerivedBase>())
            .store
            .cast::<c_void>();
        let old_cx = sift_f2c_current_mem_ctx().cast::<c_void>();
        let mut cx: *mut c_void = ptr::null_mut();
        let mut sec: *mut c_void = ptr::null_mut();
        if (*record).link.derived_gen != 0 && ((*record).link.flags & SIFT_DERIVED_BATCH_CD) != 0 {
            cx = sift_mem_allocset_create(old_cx, c"sift preagg cd check".as_ptr());
            MemoryContextSwitchTo(cx);
            let part = sift_part_open_desc(index, &(*record).part, SIFT_DERIVED_PART_ID);
            sec = sift_preagg_cd_read(index, record, part);
        } else if cd_map.is_null() {
            return 0;
        }
        let mut dirty = 0u32;
        let base_g = (*record).granule - record_slice_offset(&*record);
        for g in start..(start + ng) {
            let gm = if !cd_map.is_null() {
                sift_col_delta_gran_map(cd_map.cast(), g).cast()
            } else {
                ptr::null()
            };
            let cur = sift_preagg_cd_granule_digest(gm, att_bloom, inputs, store);
            let applied = if !sec.is_null() {
                sift_preagg_cd_slot(sec, g - base_g)
            } else {
                SiftPreaggCdDigestC::default()
            };
            if !cd_equal(cur, applied) {
                dirty += 1;
                if !dirty_bits.is_null() {
                    *dirty_bits.add((g / 64) as usize) |= 1u64 << (g % 64);
                }
                if stop_first {
                    break;
                }
            }
        }
        if !cx.is_null() {
            MemoryContextSwitchTo(old_cx);
            MemoryContextDelete(cx);
        }
        dirty
    }
}

/// Checks if a single derived record is current with `cd_map` (`sift_preagg_cd_record_current`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cd_record_current(
    index: *mut c_void,
    base: *const c_void,
    spec: *const c_void,
    record: *const SiftDerivedRecord,
    cd_map: *const c_void,
    start: u32,
    ng: u32,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_CD_RECORD_CURRENT,
    );
    // SAFETY: delegates to `cd_check_record_granules`.
    unsafe {
        cd_check_record_granules(
            index,
            base,
            spec,
            record,
            cd_map,
            start,
            ng,
            ptr::null_mut(),
            true,
        ) == 0
    }
}

unsafe fn cd_walk_source(
    index: *mut c_void,
    base: *const c_void,
    spec: *const c_void,
    plan: *const c_void,
    ledger: *const SiftDerivedLedger,
    source: *const SiftDerivedSourcePart,
    dirty_bits: *mut u64,
    stop_first: bool,
    ok_out: *mut bool,
) -> u32 {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let att_bloom = (*spec.cast::<super::super::abi::CPreaggIndexSpec>()).att_bloom;
        let base_rel = (*base.cast::<super::super::abi::CDerivedBase>()).rel;
        let pgen = (*source).part.part_gen;
        let by_granule = (*ledger).header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
        let cd_map = sift_preagg_cd_load_part(
            base_rel,
            plan,
            (*source).part_id,
            pgen,
            (*source).part.ngranules,
            att_bloom,
        );
        let mut pos = sift_derived_lower(ledger, pgen);
        let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
        let mut dirty = 0u32;
        if !ok_out.is_null() {
            *ok_out = true;
        }
        while sift_derived_next_record(ledger, pgen, &mut pos, &mut item) {
            let start = if by_granule { item.granule } else { 0 };
            let ng = if by_granule {
                record_granule_span(&item)
            } else {
                (*source).part.ngranules
            };
            if stop_first {
                if item.link.derived_gen == 0
                    || !sift_preagg_cd_record_current(index, base, spec, &item, cd_map, start, ng)
                {
                    if !ok_out.is_null() {
                        *ok_out = false;
                    }
                    break;
                }
            } else {
                dirty += cd_check_record_granules(
                    index, base, spec, &item, cd_map, start, ng, dirty_bits, false,
                );
            }
            if !by_granule {
                break;
            }
        }
        if !cd_map.is_null() {
            sift_col_delta_part_map_free(cd_map);
        }
        dirty
    }
}

/// Checks if a source part is current with respect to column deltas (`sift_preagg_cd_source_current`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cd_source_current(
    index: *mut c_void,
    base: *const c_void,
    spec: *const c_void,
    plan: *const c_void,
    ledger: *const SiftDerivedLedger,
    source: *const SiftDerivedSourcePart,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_CD_SOURCE_CURRENT,
    );
    if base.is_null() || spec.is_null() || plan.is_null() {
        return false;
    }
    let mut ok = false;
    // SAFETY: delegates to `cd_walk_source`.
    unsafe {
        let _ = cd_walk_source(
            index,
            base,
            spec,
            plan,
            ledger,
            source,
            ptr::null_mut(),
            true,
            &mut ok,
        );
    }
    ok
}

/// Marks granules dirty due to column deltas (`sift_preagg_cd_dirty_granules`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cd_dirty_granules(
    index: *mut c_void,
    base: *const c_void,
    spec: *const c_void,
    plan: *const c_void,
    ledger: *const SiftDerivedLedger,
    source: *const SiftDerivedSourcePart,
    dirty_bits: *mut u64,
) -> u32 {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_CD_DIRTY_GRANULES,
    );
    if base.is_null() || spec.is_null() || plan.is_null() {
        // SAFETY: `source` is valid.
        return unsafe { (*source).part.ngranules.max(1) };
    }
    // SAFETY: delegates to `cd_walk_source`.
    unsafe {
        cd_walk_source(
            index,
            base,
            spec,
            plan,
            ledger,
            source,
            dirty_bits,
            false,
            ptr::null_mut(),
        )
    }
}

/// Rolls up a granule-partials section into a part-level section (`sift_preagg_rollup_partials`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_rollup_partials(
    index: *mut c_void,
    spec: *const c_void,
    dicts: *const *const SiftDictEnc,
    ng: u32,
    rows: u64,
    granule_rows: u32,
    level: u8,
    partials: CSecInput,
    out_len: *mut u64,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        *out_len = 0;
        if partials.data.is_null() || partials.len == 0 {
            return ptr::null_mut();
        }
        let ncols = (*spec.cast::<super::super::abi::CPreaggIndexSpec>())
            .plan
            .ncols;
        let opener = CPreaggSectionOpener {
            index,
            ncols,
            level,
            _pad0: [0; 3],
            granule_rows,
            _pad1: 0,
        };
        let pp = sift_preagg_section_open(&opener, partials.data, partials.len, rows, ng);
        if pp.is_null() {
            return ptr::null_mut();
        }
        let mp = CPreaggMergePart {
            rel: index,
            part: pp,
            cube: 0,
            first_gran: 0,
            ngrans: 0,
            _pad0: 0,
            remap: None,
            remap_arg: ptr::null(),
        };
        let dictionaries = SiftPreaggMergeDictsC {
            base: dicts,
            derived: ptr::null(),
            ncols,
            nderived: 0,
        };
        sift_preagg_merge_parts(&mp, 1, SIFT_PREAGG_PART, &dictionaries, out_len)
    }
}

/// Loads part-level deletion vector stored on `old` (`sift_preagg_cd_part_dv`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cd_part_dv(
    index: *mut c_void,
    old: *const SiftDerivedRecord,
    dir: *const CSiftGranuleDesc,
    ng: u32,
) -> *const c_void {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_CD_PART_DV,
    );
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if old.is_null()
            || (*old).link.derived_gen == 0
            || (*old).link.src_dv_gen == 0
            || ((*old).link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0
        {
            return ptr::null();
        }
        let mut len = 0u64;
        let (_, hdr) = read_derived_part_section(
            index,
            old,
            sift_f2_wire::tags::SiftSectionTag::SecDelvec as u16,
            &mut len,
        );
        if hdr.is_null() {
            return ptr::null();
        }
        sift_host_preagg_cd_part_dv_deser(
            hdr,
            len,
            (*old).link.src_gen,
            (*old).link.src_dv_gen,
            dir,
            ng,
        )
    }
}

/// Checks if stored dictionaries in `part` match `dicts` (`sift_preagg_dicts_match`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_dicts_match(
    index: *mut c_void,
    old: *const SiftDerivedRecord,
    part: *const c_void,
    spec: *const c_void,
    local: *const c_void,
    dicts: *const *const SiftDictEnc,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_CD_DICTS_MATCH,
    );
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if !local.is_null() && ((*old).link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0 {
            return false;
        }
        if ((*old).link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0 {
            return true;
        }
        let dict_leaves = (*spec.cast::<super::super::abi::CPreaggIndexSpec>()).dict_leaves;
        let mut all_same = true;
        let mut leaf = -1;
        loop {
            leaf = bms_next_member(dict_leaves, leaf);
            if leaf < 0 {
                break;
            }
            if bms_is_member(leaf, local) {
                continue;
            }
            let stored = sift_part_dict_load(index, part, leaf, SIFT_DICT_KIND_STR);
            crate::f2c_preagg_derived_ffi::f2c_phase_visit(
                crate::f2c_preagg_derived_ffi::F2C_PV_CD_SAME_DICT,
            );
            let mut same = false;
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_preagg_same_dictionary(stored, *dicts.add(leaf as usize), &mut same, eb)
            });
            if !same {
                all_same = false;
                break;
            }
        }
        all_same
    }
}

/// Checks if prior image dictionaries remain valid after deletes/CDs (`sift_preagg_image_deletes_preserved`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_image_deletes_preserved(
    index: *mut c_void,
    old_rec: *const SiftDerivedRecord,
    part: *const c_void,
    old: *const c_void,
    base_g: u32,
    dv: *const c_void,
    base: *const c_void,
    spec: *const c_void,
    cd_map: *const c_void,
    local_dicts: *const c_void,
    pred_attrs: *const c_void,
    start: u32,
    stop: u32,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_CD_IMAGE_DELETES,
    );
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if !old.is_null() {
            let odv = old.cast::<super::super::abi::CDv>();
            let ndirty = (*odv).ndirty;
            for i in 0..ndirty {
                let dg = &*(*odv).gran.add(i as usize);
                let g = base_g + dg.granule_id;
                if g < start || g >= stop {
                    continue;
                }
                let bg = if !dv.is_null() {
                    sift_dv_granule(dv.cast(), g)
                } else {
                    ptr::null()
                };
                if bg.is_null() {
                    return false;
                }
                let mut sub_ok = false;
                pg_rs_call(ptr::null_mut(), |eb| {
                    sift_rs_preagg_sorted_u16_subset(
                        dg.rows,
                        dg.ndead,
                        (*bg).rows,
                        (*bg).ndead,
                        &mut sub_ok,
                        eb,
                    )
                });
                if !sub_ok {
                    return false;
                }
            }
        }
        if !cd_map.is_null() {
            let cbase = base.cast::<super::super::abi::CDerivedBase>();
            let store = (*cbase).store;
            let watch =
                super::super::exec_read::image_cd_watch_exec(store, local_dicts, pred_attrs, cbase);
            if watch != 0 {
                let cspec = spec.cast::<super::super::abi::CPreaggIndexSpec>();
                let att_bloom = (*cspec).att_bloom;
                let inputs = (*cspec).input_leaves as *const c_void;
                let old_cd = sift_preagg_cd_read(index, old_rec, part);
                let base_slot = (*old_rec).granule - record_slice_offset(&*old_rec);
                for g in start..stop {
                    let gm = sift_col_delta_gran_map(cd_map.cast(), g)
                        .cast::<super::super::abi::CColDeltaGranMap>();
                    if gm.is_null() || ((*gm).attnum_bloom & watch) == 0 {
                        continue;
                    }
                    let cur =
                        sift_preagg_cd_granule_digest(gm.cast(), att_bloom, inputs, store.cast());
                    let app = sift_preagg_cd_slot(old_cd, g - base_slot);
                    if !cd_equal(cur, app) {
                        return false;
                    }
                }
            }
        }
        true
    }
}
