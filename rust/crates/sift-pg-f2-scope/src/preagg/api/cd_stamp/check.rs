use super::*;
use crate::preagg::api::abi::{CDerivedBase, CPreaggIndexSpec};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
struct CdCheckRecordGranulesArgs {
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    record: *const SiftDerivedRecord,
    cd_map: *const c_void,
    start: u32,
    ng: u32,
    dirty_bits: *mut u64,
    stop_first: bool,
}
unsafe fn cd_check_record_granules(
    CdCheckRecordGranulesArgs {
        index,
        base,
        spec,
        record,
        cd_map,
        start,
        ng,
        dirty_bits,
        stop_first,
    }: CdCheckRecordGranulesArgs,
) -> u32 {
    unsafe {
        let cspec = spec;
        let att_bloom = (*cspec).att_bloom;
        let inputs = (*cspec).input_leaves as *const sift_abi::PgBitmapset;
        let store: *mut u8 = (*base.cast::<super::super::abi::CDerivedBase>())
            .store
            .cast();
        let old_cx = sift_f2c_current_mem_ctx().cast::<u8>();
        let mut cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
        let mut sec: *mut c_void = ptr::null_mut();
        if (*record).link.derived_gen != 0 && ((*record).link.flags & SIFT_DERIVED_BATCH_CD) != 0 {
            cx = sift_mem_allocset_create(old_cx.cast(), c"sift preagg cd check".as_ptr()).cast();
            MemoryContextSwitchTo(cx);
            let part = sift_part_open_desc(index, &(*record).part, SIFT_DERIVED_PART_ID);
            sec = sift_preagg_cd_read(index, record, part).cast();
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
            let cur = sift_preagg_cd_granule_digest(gm, att_bloom, inputs, store.cast());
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
            MemoryContextSwitchTo(old_cx.cast());
            MemoryContextDelete(cx);
        }
        dirty
    }
}
pub(crate) unsafe fn sift_preagg_cd_record_current(
    index: *mut sift_abi::HostRel,
    base: *const u8,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    record: &SiftDerivedRecord,
    cd_map: *const c_void,
    start: u32,
    ng: u32,
) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CD_RECORD_CURRENT);
    unsafe {
        cd_check_record_granules(CdCheckRecordGranulesArgs {
            index,
            base: base.cast(),
            spec,
            record,
            cd_map,
            start,
            ng,
            dirty_bits: ptr::null_mut(),
            stop_first: true,
        }) == 0
    }
}
struct CdWalkSourceArgs<'a0> {
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    plan: *const sift_abi::handles::Plan,
    ledger: *const SiftDerivedLedger,
    source: &'a0 SiftDerivedSourcePart,
    dirty_bits: *mut u64,
    stop_first: bool,
    ok_out: *mut bool,
}
unsafe fn cd_walk_source(
    CdWalkSourceArgs {
        index,
        base,
        spec,
        plan,
        ledger,
        source,
        dirty_bits,
        stop_first,
        ok_out,
    }: CdWalkSourceArgs<'_>,
) -> u32 {
    unsafe {
        let att_bloom = (*spec).att_bloom;
        let base_rel = (*base.cast::<super::super::abi::CDerivedBase>()).rel;
        let pgen = source.part.part_gen;
        let by_granule = (*ledger).header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
        let cd_map = sift_preagg_cd_load_part(
            base_rel.cast(),
            plan,
            source.part_id,
            pgen,
            source.part.ngranules,
            att_bloom,
        );
        let mut pos = sift_derived_lower(ledger, pgen);
        let mut item = SiftDerivedRecord::default();
        let mut dirty = 0u32;
        sift_pg_base::guard::write_opt(ok_out, true);
        while sift_derived_next_record(ledger, pgen, &mut pos, &mut item) {
            let start = if by_granule { item.granule } else { 0 };
            let ng = if by_granule {
                record_granule_span(&item)
            } else {
                source.part.ngranules
            };
            if stop_first {
                if item.link.derived_gen == 0
                    || !sift_preagg_cd_record_current(
                        index,
                        base.cast(),
                        spec,
                        &item,
                        cd_map,
                        start,
                        ng,
                    )
                {
                    sift_pg_base::guard::write_opt(ok_out, false);
                    break;
                }
            } else {
                dirty += cd_check_record_granules(CdCheckRecordGranulesArgs {
                    index,
                    base,
                    spec,
                    record: &item,
                    cd_map,
                    start,
                    ng,
                    dirty_bits,
                    stop_first: false,
                });
            }
            if !by_granule {
                break;
            }
        }
        if !cd_map.is_null() {
            sift_col_delta_part_map_free(cd_map.cast());
        }
        dirty
    }
}
pub(crate) unsafe fn sift_preagg_cd_source_current(
    index: *mut sift_abi::HostRel,
    base: *const u8,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    plan: *const sift_abi::handles::Plan,
    ledger: *const SiftDerivedLedger,
    source: *const SiftDerivedSourcePart,
) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CD_SOURCE_CURRENT);
    if base.is_null() || spec.is_null() || plan.is_null() {
        return false;
    }
    let mut ok = false;
    unsafe {
        let _ = cd_walk_source(CdWalkSourceArgs {
            index,
            base: base.cast(),
            spec,
            plan,
            ledger,
            source: &*(source),
            dirty_bits: ptr::null_mut(),
            stop_first: true,
            ok_out: &mut ok,
        });
    }
    ok
}
pub(crate) unsafe fn sift_preagg_cd_dirty_granules(
    index: *mut sift_abi::HostRel,
    base: *const u8,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    plan: *const sift_abi::handles::Plan,
    ledger: *const SiftDerivedLedger,
    source: *const SiftDerivedSourcePart,
    dirty_bits: *mut u64,
) -> u32 {
    unsafe {
        crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CD_DIRTY_GRANULES);
        if base.is_null() || spec.is_null() || plan.is_null() {
            return (*source).part.ngranules.max(1);
        }
        cd_walk_source(CdWalkSourceArgs {
            index,
            base: base.cast(),
            spec,
            plan,
            ledger,
            source: &*(source),
            dirty_bits,
            stop_first: false,
            ok_out: ptr::null_mut(),
        })
    }
}
pub(crate) struct SiftPreaggRollupPartialsArgs<'a0> {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) spec: *const CPreaggIndexSpec,
    pub(crate) dicts: *const *const SiftDictEnc,
    pub(crate) ng: u32,
    pub(crate) rows: u64,
    pub(crate) granule_rows: u32,
    pub(crate) level: u8,
    pub(crate) partials: CSecInput,
    pub(crate) out_len: &'a0 mut u64,
}
pub(crate) unsafe fn sift_preagg_rollup_partials(
    SiftPreaggRollupPartialsArgs {
        index,
        spec,
        dicts,
        ng,
        rows,
        granule_rows,
        level,
        partials,
        out_len,
    }: SiftPreaggRollupPartialsArgs<'_>,
) -> *mut c_void {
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
        sift_preagg_merge_parts(&mp, 1, SIFT_PREAGG_PART as i32, &dictionaries, out_len)
    }
}
pub(crate) unsafe fn sift_preagg_cd_part_dv(
    index: *mut sift_abi::HostRel,
    old: *const SiftDerivedRecord,
    dir: *const CSiftGranuleDesc,
    ng: u32,
) -> *const c_void {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CD_PART_DV);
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
pub(crate) unsafe fn sift_preagg_dicts_match(
    index: *mut sift_abi::HostRel,
    old: *const SiftDerivedRecord,
    part: *const sift_pg_col::host::types::CSiftPart,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    local: *const sift_abi::PgBitmapset,
    dicts: *const *const SiftDictEnc,
) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CD_DICTS_MATCH);
    unsafe {
        if !local.is_null() && ((*old).link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0 {
            return false;
        }
        if ((*old).link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0 {
            return true;
        }
        let dict_leaves = (*spec).dict_leaves;
        let (mut all_same, mut leaf) = (true, -1);
        loop {
            leaf = bms_next_member(dict_leaves.cast(), leaf);
            if leaf < 0 {
                break;
            }
            if bms_is_member(leaf, local.cast()) {
                continue;
            }
            let stored = sift_part_dict_load(index, part, leaf, SIFT_DICT_KIND_STR as i32);
            crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CD_SAME_DICT);
            let mut same = false;
            pg_global::result(|| {
                sift_rs_preagg_same_dictionary(stored, *dicts.add(leaf as usize), &mut same)
            });
            if !same {
                all_same = false;
                break;
            }
        }
        all_same
    }
}
pub(crate) struct SiftPreaggImageDeletesPreservedArgs {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) old_rec: *const SiftDerivedRecord,
    pub(crate) part: *const sift_pg_col::host::types::CSiftPart,
    pub(crate) old: *const super::super::abi::CDv,
    pub(crate) base_g: u32,
    pub(crate) dv: *const c_void,
    pub(crate) base: *const super::super::abi::CDerivedBase,
    pub(crate) spec: *const sift_abi::handles::SiftAggSpec,
    pub(crate) cd_map: *const c_void,
    pub(crate) local_dicts: *const sift_abi::PgBitmapset,
    pub(crate) pred_attrs: *const sift_abi::PgBitmapset,
    pub(crate) start: u32,
    pub(crate) stop: u32,
}
pub(crate) unsafe fn sift_preagg_image_deletes_preserved(
    SiftPreaggImageDeletesPreservedArgs {
        index,
        old_rec,
        part,
        old,
        base_g,
        dv,
        base,
        spec,
        cd_map,
        local_dicts,
        pred_attrs,
        start,
        stop,
    }: SiftPreaggImageDeletesPreservedArgs,
) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CD_IMAGE_DELETES);
    unsafe {
        if !old.is_null() {
            let odv = old;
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
                pg_global::result(|| {
                    sift_rs_preagg_sorted_u16_subset(
                        opt_slice(dg.rows, dg.ndead.max(0) as usize),
                        opt_slice((*bg).rows, (*bg).ndead.max(0) as usize),
                        &mut sub_ok,
                    )
                });
                if !sub_ok {
                    return false;
                }
            }
        }
        if !cd_map.is_null() {
            let cbase = base;
            let store = (*cbase).store;
            let watch = super::super::exec_read::image_cd_watch_exec(
                store,
                local_dicts.cast(),
                pred_attrs.cast(),
                cbase,
            );
            if watch != 0 {
                let cspec = spec.cast::<super::super::abi::CPreaggIndexSpec>();
                let att_bloom = (*cspec).att_bloom;
                let inputs = (*cspec).input_leaves as *const sift_abi::PgBitmapset;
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
                    let app = sift_preagg_cd_slot(old_cd.cast(), g - base_slot);
                    if !cd_equal(cur, app) {
                        return false;
                    }
                }
            }
        }
        true
    }
}
