use super::super::corr::{
    SiftPreaggApplyCorrectionsArgs, SiftPreaggCorrFilterC, sift_preagg_apply_corrections,
};
use super::super::derived_ledger_api::{
    record_is_slice, sift_derived_append, sift_derived_granule_record,
};
use super::super::distinct::SiftDictEnc;
use super::super::merge::{SiftDerivedRecMetaC, SiftPreaggMergeDictsC};
use super::CPreaggMergePart;
use super::abi::{
    CDerivedBase, CMergeLookupSources, CPart, CPreaggIndexSpec, CTransformPreaggCorrs,
    apply_lookup_cert, derived_build_guard_ptr, preagg_batch_target, record_payload_range,
    record_payload_slot, record_range_contains,
};
use super::build_idx::{SiftPreaggBuildRangeArgs, sift_dicts_section, sift_preagg_build_range};
use super::build_read::sift_preagg_index_dictionary;
use super::cd_stamp::{
    SiftPreaggCdFoldedMatchesArgs, sift_preagg_cd_folded_matches, sift_preagg_dv_source_aligned,
};
use super::engine_v2::sift_preagg_part_open_section;
use super::merge_exec::{
    MergeLookupPartBuildExecArgs, PreaggMergeInput, merge_lookup_part_build_exec, merge_remap_code,
};
use super::merge_parts::{sift_preagg_merge_parts, sift_preagg_union_part_dicts};
use super::merge_runs::{
    CMergeGranRun, CMergeLookupPlan, RunBuildCbCtx, SiftMergeBuildGranRunsArgs,
    SiftMergeGranCleanArgs, sift_merge_build_gran_runs, sift_merge_emit_carried_run,
    sift_merge_gran_clean, sift_merge_lineage_gmap, sift_merge_lookup_check_slot,
    sift_merge_lookup_headers_match, sift_merge_lookup_plan_begin, sift_merge_lookup_plan_end,
};
use crate::f2::consts::{
    SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_LOOKUP_STAMPS,
    SIFT_DERIVED_PAYLOAD_SLICE,
};
use crate::f2::preagg::api::am::{sift_f2c_current_mem_ctx, sift_part_open_desc};
use crate::f2::preagg::api::build_idx::sift_part_write;
use crate::f2::preagg::api::merge_exec::sift_compact_lineage_dict_map;
use crate::f2::preagg::common::{
    SIFT_CLNG_GRAN_EXACT, SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD,
    SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_LOOKUP_REFS,
    SIFT_DERIVED_PART_ID, SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_RETAINED, SIFT_MLU_CLEAN,
    SIFT_MLU_DIRTY, SIFT_MLU_UNUSABLE, SIFT_PREAGG_GRANULE,
};
use crate::f2::preagg::lookup::deps::sift_lookup_spec_sig;
use crate::f2::preagg::lookup::orch::{
    sift_derived_list_view_cache, sift_lookup_deps_note_written,
};
use crate::f2::preagg::pdl::preagg::sift_host_with_stage_guard;
use crate::host::sift_part_read_section;
use crate::host::{
    SiftDepsWriterCopySlotArgs, host_alloc_bytes, sift_deps_writer_begin, sift_deps_writer_close,
    sift_deps_writer_copy_slot, sift_deps_writer_finish, sift_deps_writer_has_rdep,
    sift_derived_list_assemble, sift_part_section, sift_rdep_builder_free, sift_rdep_builder_init,
};
use crate::preagg::derived::abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart,
};
use crate::preagg::derived::budget::sift_derived_progress_copied;
use crate::preagg::lookup::deps::SiftDerivedListPart;
use crate::preagg::lookup::read_api::{
    sift_derived_list_close, sift_derived_list_matches_view, sift_derived_list_open,
};
use crate::shared::{
    CDerivedListBuildView, CDerivedListHdr, CPartIn, CPreaggPart, CSecInput,
    CSiftCompactLineageGran, CSiftCompactLineageView, SiftPartDesc,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
unsafe extern "C" {
    #[cfg(feature = "testing")]
    static sift_test_fail_relink_rewrite: c_int;
}
use crate::f2::preagg::api::build_cd::sift_part_granule_dir;
use crate::f2::preagg::api::build_idx::sift_uncommitted_guard_track_part;
use crate::f2::preagg::common::{
    MemoryContextReset, bms_is_member, bms_next_member, sift_f2c_phase_visit, sift_manifest_new_gen,
};
use crate::pg::externs::sift_host_try_thunk;
/* ---- 1. Thin `SIFT_HOST_TRY` thunks for `sift_rs_preagg_build_gran_runs` ---- */
struct FindRecCall {
    c: *const RunBuildCbCtx,
    src_gen: u64,
    sg: u32,
    out: *mut SiftDerivedRecMetaC,
    found: bool,
}
unsafe extern "C" fn find_rec_thunk(raw: *mut c_void) {
    unsafe {
        let call = &mut *raw.cast::<FindRecCall>();
        let r = sift_derived_granule_record((*call.c).previous, call.src_gen, call.sg);
        if !r.is_null() {
            let range = record_payload_range(&*r);
            *call.out = SiftDerivedRecMetaC {
                rec_ptr: r.cast(),
                payload_id: range.payload_id,
                src_dv_gen: (*r).link.src_dv_gen,
                flags: (*r).link.flags,
                src_ndead: (*r).link.src_ndead,
                part_ngranules: (*r).part.ngranules,
                logical_start: range.logical_start,
                physical_start: range.physical_start,
                range_len: range.len,
                is_slice: record_is_slice(&*r),
                _pad: [0; 7],
            };
            call.found = true;
        }
    }
}
pub(super) unsafe fn run_find_rec_try(
    arg: *mut c_void,
    src_gen: u64,
    sg: u32,
    out: *mut SiftDerivedRecMetaC,
    found: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *found = false;
        let mut call = FindRecCall {
            c: arg.cast(),
            src_gen,
            sg,
            out,
            found: false,
        };
        let st = sift_host_try_thunk(find_rec_thunk, (&raw mut call).cast(), err);
        *found = call.found;
        st
    }
}
struct DvAlignCall {
    c: *const RunBuildCbCtx,
    si: u32,
    ok: bool,
}
unsafe extern "C" fn dv_align_thunk(raw: *mut c_void) {
    unsafe {
        let call = &mut *raw.cast::<DvAlignCall>();
        let c = &*call.c;
        call.ok = sift_preagg_dv_source_aligned(
            c.index,
            c.previous,
            (*c.lin).sources.add(call.si as usize).cast(),
        );
    }
}
pub(super) unsafe fn run_dv_align_try(
    arg: *mut c_void,
    si: u32,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok = false;
        let mut call = DvAlignCall {
            c: arg.cast(),
            si,
            ok: false,
        };
        let st = sift_host_try_thunk(dv_align_thunk, (&raw mut call).cast(), err);
        *ok = call.ok;
        st
    }
}
struct LookupSlotCall {
    c: *const RunBuildCbCtx,
    rec: *const c_void,
    phys_off: u32,
    st_out: c_int,
}
unsafe extern "C" fn lookup_slot_thunk(raw: *mut c_void) {
    unsafe {
        let call = &mut *raw.cast::<LookupSlotCall>();
        call.st_out = sift_merge_lookup_check_slot((*call.c).lplan, call.rec.cast(), call.phys_off);
    }
}
pub(super) unsafe fn run_lookup_slot_try(
    arg: *mut c_void,
    rec: *const c_void,
    phys_off: u32,
    st_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *st_out = SIFT_MLU_UNUSABLE;
        let mut call = LookupSlotCall {
            c: arg.cast(),
            rec,
            phys_off,
            st_out: SIFT_MLU_UNUSABLE,
        };
        let st = sift_host_try_thunk(lookup_slot_thunk, (&raw mut call).cast(), err);
        *st_out = call.st_out;
        st
    }
}
struct CdFoldedCall {
    c: *const RunBuildCbCtx,
    rec: *const c_void,
    si: u32,
    src_base: u32,
    sg: u32,
    span: u32,
    dv_aligned: bool,
    ok: bool,
}
unsafe extern "C" fn cd_folded_thunk(raw: *mut c_void) {
    unsafe {
        let call = &mut *raw.cast::<CdFoldedCall>();
        let c = &*call.c;
        let spec = c.spec.cast::<CPreaggIndexSpec>();
        call.ok = sift_preagg_cd_folded_matches(SiftPreaggCdFoldedMatchesArgs {
            index: c.index,
            r: call.rec.cast(),
            s: (*c.lin).sources.add(call.si as usize).cast(),
            src_gran_base: call.src_base,
            start_g: call.sg,
            span: call.span,
            folded_gs: c.folded_gs,
            att_bloom: (*spec).att_bloom,
            relevant_fold: c.relevant_fold,
            dv_aligned: call.dv_aligned,
        });
    }
}
#[derive(Debug)]
pub struct RunCdFoldedTryArgs {
    pub arg: *mut c_void,
    pub rec: *const c_void,
    pub si: u32,
    pub src_base: u32,
    pub sg: u32,
    pub span: u32,
    pub dv_aligned: bool,
    pub ok: *mut bool,
    pub err: *mut SiftErrBuf,
}
pub(super) unsafe fn run_cd_folded_try(
    RunCdFoldedTryArgs {
        arg,
        rec,
        si,
        src_base,
        sg,
        span,
        dv_aligned,
        ok,
        err,
    }: RunCdFoldedTryArgs,
) -> SiftStatus {
    unsafe {
        *ok = false;
        let mut call = CdFoldedCall {
            c: arg.cast(),
            rec,
            si,
            src_base,
            sg,
            span,
            dv_aligned,
            ok: false,
        };
        let st = sift_host_try_thunk(cd_folded_thunk, (&raw mut call).cast(), err);
        *ok = call.ok;
        st
    }
}
struct DictRemapCall {
    c: *const RunBuildCbCtx,
    si: u32,
    ok: bool,
    needs_remap: bool,
}
unsafe extern "C" fn dict_remap_thunk(raw: *mut c_void) {
    unsafe {
        let call = &mut *raw.cast::<DictRemapCall>();
        let c = &*call.c;
        let spec = c.spec.cast::<CPreaggIndexSpec>();
        let mut leaf = -1;
        loop {
            leaf = bms_next_member((*spec).dict_leaves.cast(), leaf);
            if leaf < 0 {
                break;
            }
            let (mut unmapped, mut ncodes) = (false, 0u32);
            let cm = sift_compact_lineage_dict_map(
                c.lin,
                call.si,
                leaf as u16,
                &mut unmapped,
                &mut ncodes,
            );
            if unmapped {
                call.ok = false;
                break;
            }
            if !cm.is_null() {
                call.needs_remap = true;
            }
        }
    }
}
pub(super) unsafe fn run_dict_remap_try(
    arg: *mut c_void,
    si: u32,
    ok: *mut bool,
    needs_remap: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok = true;
        *needs_remap = false;
        let mut call = DictRemapCall {
            c: arg.cast(),
            si,
            ok: true,
            needs_remap: false,
        };
        let st = sift_host_try_thunk(dict_remap_thunk, (&raw mut call).cast(), err);
        *ok = call.ok;
        *needs_remap = call.needs_remap;
        st
    }
}
/* ---- 2. Lookup merge & granule relink/rewrite orchestration ---- */
unsafe fn open_list_merge_payload(
    index: *mut HostRel,
    si: u32,
    r: *const SiftDerivedRecord,
    build: *mut SiftDerivedBuildPrefix,
    srcs: *mut CMergeLookupSources,
    all_base_ref: &mut bool,
    any_base_ref: &mut bool,
) -> bool {
    unsafe {
        let range = record_payload_range(&*r);
        let p = (*srcs).n as usize;
        if ((*r).link.flags & (SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_GRANULE_PAYLOAD)) != 0 {
            return false;
        }
        *all_base_ref &= ((*r).link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0;
        *any_base_ref |= ((*r).link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0;
        *(*srcs).recs.add(p) = r;
        *(*srcs).lineage.add(p) = si;
        let sp = sift_part_open_desc(index, &(*r).part, SIFT_DERIVED_PART_ID).cast::<CPart>();
        *(*srcs).parts.add(p) = sp;
        let dlp = sift_derived_list_open(index, sp.cast());
        *(*srcs).dlps.add(p) = dlp;
        (*srcs).n += 1;
        if dlp.is_null() || (*dlp).preagg.is_null() {
            return false;
        }
        let pa = (*dlp).preagg.cast::<CPreaggPart>();
        range.physical_start + range.len <= (*pa).hdr.ngranules
            && sift_derived_list_matches_view(dlp, (*build).lookup_view.cast())
            && (p == 0 || sift_merge_lookup_headers_match(*(*srcs).dlps, dlp))
    }
}
struct OpenListMergeSourcesArgs<'a0, 'a1, 'a2> {
    index: *mut HostRel,
    lin: *const CSiftCompactLineageView,
    lgmap: *const CSiftCompactLineageGran,
    ng: u32,
    folded_gs: *const c_void,
    att_bloom: u64,
    relevant_fold: bool,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
    srcs: &'a0 mut CMergeLookupSources,
    gstate: *mut c_int,
    all_base_ref: &'a1 mut bool,
    any_base_ref: &'a2 mut bool,
}
unsafe fn open_list_merge_sources(
    OpenListMergeSourcesArgs {
        index,
        lin,
        lgmap,
        ng,
        folded_gs,
        att_bloom,
        relevant_fold,
        previous,
        build,
        srcs,
        gstate,
        all_base_ref,
        any_base_ref,
    }: OpenListMergeSourcesArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        let ns = (*lin).hdr.nsources as usize;
        let src_gran_base = host_alloc_bytes(ns.max(1) * size_of::<u32>(), false).cast::<u32>();
        let mut any_clean = false;
        sift_f2c_phase_visit(62);
        let lv = (*build).lookup_view.cast::<CDerivedListBuildView>();
        if lv.is_null() || (*lv).snapshot.is_null() {
            return false;
        }
        let mut at = 0u32;
        for i in 0..ns {
            *src_gran_base.add(i) = at;
            at += (*(*lin).sources.add(i)).ngranules;
        }
        let ngu = ng as usize;
        (*srcs).recs = host_alloc_bytes(ngu * size_of::<*const SiftDerivedRecord>(), false)
            .cast::<*const SiftDerivedRecord>();
        (*srcs).lineage = host_alloc_bytes(ngu * size_of::<u32>(), false).cast::<u32>();
        (*srcs).parts = host_alloc_bytes(ngu * size_of::<*mut CPart>(), false).cast::<*mut CPart>();
        (*srcs).dlps = host_alloc_bytes(ngu * size_of::<*mut SiftDerivedListPart>(), true)
            .cast::<*mut SiftDerivedListPart>();
        (*srcs).gmap = host_alloc_bytes(ngu * size_of::<CSiftCompactLineageGran>(), false)
            .cast::<CSiftCompactLineageGran>();
        for g in 0..ng {
            let gm = &*lgmap.add(g as usize);
            let (si, sg) = (gm.src_idx, gm.src_granule);
            let src = &*(*lin).sources.add(si as usize);
            let last = (*srcs).n - 1;
            if (gm.flags & SIFT_CLNG_GRAN_EXACT) == 0 {
                *gstate.add(g as usize) = SIFT_MLU_DIRTY;
                continue;
            }
            if last < 0
                || *(*srcs).lineage.add(last as usize) != si
                || !record_range_contains(
                    record_payload_range(&**(*srcs).recs.add(last as usize)),
                    sg,
                )
            {
                let r = sift_derived_granule_record(previous, src.src_gen, sg);
                if r.is_null()
                    || !record_range_contains(record_payload_range(&*r), sg)
                    || !open_list_merge_payload(
                        index,
                        si,
                        r,
                        build,
                        srcs,
                        all_base_ref,
                        any_base_ref,
                    )
                {
                    return false;
                }
            }
            let cur_p = ((*srcs).n - 1) as usize;
            let r = *(*srcs).recs.add(cur_p);
            let dv_miss = (*r).link.src_dv_gen != src.dv_gen || (*r).link.src_ndead != src.ndead;
            if !sift_merge_gran_clean(SiftMergeGranCleanArgs {
                index,
                r,
                src: core::ptr::from_ref(src).cast(),
                gmap: lgmap,
                out_gran: g,
                src_base: *src_gran_base.add(si as usize),
                src_gran: sg,
                folded_gs,
                att_bloom,
                relevant_fold,
                dv_miss,
            }) {
                *gstate.add(g as usize) = SIFT_MLU_DIRTY;
                continue;
            }
            *(*srcs).gmap.add(g as usize) = CSiftCompactLineageGran {
                src_idx: cur_p as u32,
                src_granule: sg,
                flags: gm.flags,
                reserved: 0,
            };
            *gstate.add(g as usize) = SIFT_MLU_CLEAN;
            any_clean = true;
        }
        any_clean
    }
}
pub(crate) struct MergeLookupPartsArgs {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) base: *const CDerivedBase,
    pub(crate) spec: *const CPreaggIndexSpec,
    pub(crate) src: *const SiftDerivedSourcePart,
    pub(crate) base_part: *const CPart,
    pub(crate) lin: *const CSiftCompactLineageView,
    pub(crate) folded_gs: *const c_void,
    pub(crate) relevant_fold: bool,
    pub(crate) previous: *const SiftDerivedLedger,
    pub(crate) build: *mut SiftDerivedBuildPrefix,
}
unsafe fn merge_lookup_parts(
    MergeLookupPartsArgs {
        heap,
        index,
        base,
        spec,
        src,
        base_part,
        lin,
        folded_gs,
        relevant_fold,
        previous,
        build,
    }: MergeLookupPartsArgs,
) -> bool {
    unsafe {
        sift_f2c_phase_visit(63);
        let ng = (*src).part.ngranules;
        let gmap = sift_merge_lineage_gmap(lin, previous, ng);
        if gmap.is_null() {
            return false;
        }
        let mut srcs = CMergeLookupSources::default();
        let gstate = host_alloc_bytes((ng as usize) * size_of::<c_int>(), false).cast::<c_int>();
        let mut lplan = <CMergeLookupPlan as FromZeros>::new_zeroed();
        let (mut all_base_ref, mut any_base_ref, mut ok) = (true, false, false);
        sift_merge_lookup_plan_begin(&mut lplan, index, spec.cast(), previous, build);
        if open_list_merge_sources(OpenListMergeSourcesArgs {
            index,
            lin,
            lgmap: gmap,
            ng,
            folded_gs,
            att_bloom: (*spec).att_bloom,
            relevant_fold,
            previous,
            build,
            srcs: &mut srcs,
            gstate,
            all_base_ref: &mut all_base_ref,
            any_base_ref: &mut any_base_ref,
        }) && !(any_base_ref && !all_base_ref)
        {
            let mut usable = true;
            for g in 0..(ng as usize) {
                if *gstate.add(g) == SIFT_MLU_DIRTY {
                    continue;
                }
                let gm = &*srcs.gmap.add(g);
                let r = *srcs.recs.add(gm.src_idx as usize);
                let st = sift_merge_lookup_check_slot(
                    &mut lplan,
                    r,
                    record_payload_slot(&*r, gm.src_granule),
                );
                *gstate.add(g) = st;
                if st == SIFT_MLU_UNUSABLE {
                    usable = false;
                    break;
                }
            }
            if usable {
                ok = merge_lookup_part_build_exec(MergeLookupPartBuildExecArgs {
                    heap,
                    index,
                    base,
                    spec,
                    src,
                    base_part,
                    lin,
                    srcs: &srcs,
                    gstate,
                    all_base_ref,
                    build,
                });
            }
        }
        sift_merge_lookup_plan_end(&mut lplan);
        for &dlp in sift_pg_base::guard::opt_slice(srcs.dlps, srcs.n as usize) {
            if !dlp.is_null() {
                sift_derived_list_close(dlp);
            }
        }
        ok
    }
}
mod coalesce;
mod run;
pub(super) use run::*;
