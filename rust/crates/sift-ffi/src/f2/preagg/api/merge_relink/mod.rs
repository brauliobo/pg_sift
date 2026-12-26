//! Direct Rust orchestration replacing `relink_granules`, `rewrite_granule_run`,
//! `fallback_corr_run`, `merge_lookup_parts`, and `sift_host_preagg_run_*_try`
//! from `src/host_pg/f2_preagg_pg_merge.c`.

use crate::f2::preagg::pdl_pg::preagg_core::sift_host_with_stage_guard;

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe { (crate::f2::preagg::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast() }
}
use crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section;
#[inline]
unsafe fn sift_compact_lineage_dict_map(
    lin: *const CSiftCompactLineageView,
    src_idx: u32,
    leaf: u16,
    unmapped: *mut bool,
    ncodes: *mut u32,
) -> *const u32 {
    unsafe {
        crate::f2d_storage_ffi::compact_core_ffi::xform_lineage_api::sift_compact_lineage_dict_map(
            lin.cast(),
            src_idx,
            leaf,
            unmapped,
            ncodes,
        )
    }
}

#[inline]
unsafe fn sift_part_open_desc(
    rel: *mut c_void,
    desc: *const SiftPartDesc,
    part_id: u32,
) -> *mut c_void {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(rel, desc.cast(), part_id) }
}
#[inline]
unsafe fn sift_part_write(rel: *mut c_void, part_in: *const CPartIn) -> SiftPartDesc {
    unsafe {
        crate::f2::preagg::pod_cast(crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_write(
            rel,
            part_in.cast(),
        ))
    }
}
use crate::f2::preagg::lookup_deps::sift_lookup_spec_sig;
use crate::f2::preagg::lookup_host_rs::{
    sift_derived_list_view_cache, sift_lookup_deps_note_written,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2_derived_compact_ffi::{SiftPartDesc, host_alloc_bytes};
use crate::f2_part_l0_ffi::rdep::{sift_rdep_builder_free, sift_rdep_builder_init};
use crate::f2d_storage_ffi::hybrid_splice_ffi::sift_derived_list_assemble;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{CPartIn, CSecInput};
use crate::r3_f2_pc_ffi::compact_lineage::{CSiftCompactLineageGran, CSiftCompactLineageView};
use crate::r3_f2_pc_ffi::lookup_deps_writer_ffi::{
    sift_deps_writer_begin, sift_deps_writer_close, sift_deps_writer_copy_slot,
    sift_deps_writer_finish, sift_deps_writer_has_rdep,
};
use crate::r3_f2_pc_ffi::lookup_raw_map::CDerivedListHdr;
use crate::r3_f2_pc_ffi::lookup_route_ffi::CDerivedListBuildView;
use crate::r3_f2_pc_ffi::preagg_v2_wire::CPreaggPart;

use super::super::corr::{SiftPreaggCorrFilterC, sift_preagg_apply_corrections};
use super::super::derived_abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart,
};
use super::super::derived_budget::sift_derived_progress_copied;
use super::super::derived_ledger_api::{
    record_is_slice, sift_derived_append, sift_derived_granule_record,
};
use super::super::distinct::SiftDictEnc;
use super::super::lookup_deps::SiftDerivedListPart;
use super::super::lookup_read_api::{
    sift_derived_list_close, sift_derived_list_matches_view, sift_derived_list_open,
};
use super::super::merge::{SiftDerivedRecMetaC, SiftPreaggMergeDictsC};
use super::CPreaggMergePart;
use super::abi::{
    CDerivedBase, CMergeLookupSources, CPart, CPreaggIndexSpec, CTransformPreaggCorrs,
    apply_lookup_cert, derived_build_guard_ptr, record_payload_range, record_payload_slot,
    record_range_contains,
};
use super::build_idx::sift_preagg_build_range;
use super::build_read::sift_preagg_index_dictionary;
use super::cd_stamp::{sift_preagg_cd_folded_matches, sift_preagg_dv_source_aligned};
use super::engine_v2::sift_preagg_part_open_section;
use super::merge_exec::{PreaggMergeInput, merge_lookup_part_build_exec, merge_remap_code};
use super::merge_parts::sift_preagg_merge_parts;
use super::merge_runs::{
    CMergeGranRun, CMergeLookupPlan, RunBuildCbCtx, sift_merge_build_gran_runs,
    sift_merge_emit_carried_run, sift_merge_gran_clean, sift_merge_lineage_gmap,
    sift_merge_lookup_check_slot, sift_merge_lookup_headers_match, sift_merge_lookup_plan_begin,
    sift_merge_lookup_plan_end,
};

#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_BATCH_DV;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_GRANULE_PAYLOAD;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_LOOKUP_STAMPS;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_PAYLOAD_SLICE;
use crate::f2::preagg::common::SIFT_CLNG_GRAN_EXACT;
use crate::f2::preagg::common::SIFT_DERIVED_BASE_DICT_REF;
use crate::f2::preagg::common::SIFT_DERIVED_BATCH_CD;
use crate::f2::preagg::common::SIFT_DERIVED_GRANULE_LINKS;
use crate::f2::preagg::common::SIFT_DERIVED_HAS_WHERE_EXC;
use crate::f2::preagg::common::SIFT_DERIVED_LOOKUP_REFS;
use crate::f2::preagg::common::SIFT_DERIVED_PART_ID;
use crate::f2::preagg::common::SIFT_DERIVED_PART_PARTIALS;
use crate::f2::preagg::common::SIFT_DERIVED_RETAINED;
use crate::f2::preagg::common::SIFT_MLU_CLEAN;
use crate::f2::preagg::common::SIFT_MLU_DIRTY;
use crate::f2::preagg::common::SIFT_MLU_UNUSABLE;
use crate::f2::preagg::common::SIFT_PREAGG_GRANULE;

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static sift_test_fail_relink_rewrite: c_int;

}
#[allow(unused_imports)]
use crate::pg::externs::sift_host_try_thunk;

use crate::f2::preagg::common::MemoryContextReset;
use crate::f2::preagg::common::bms_is_member;
use crate::f2::preagg::common::bms_next_member;
use crate::f2::preagg::common::sift_f2c_phase_visit;
#[allow(dead_code)]
#[inline]
unsafe fn sift_part_granule_dir(rel: *mut c_void, part: *const c_void) -> *const CSiftGranuleDesc {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_part_granule_dir(rel, part.cast_mut().cast()) }.cast()
}
use crate::f2::preagg::common::sift_manifest_new_gen;
#[allow(dead_code)]
#[inline]
unsafe fn sift_uncommitted_guard_track_part(
    guard: *mut c_void,
    part: *const SiftPartDesc,
    pid: u32,
) {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_uncommitted_guard_track_part(guard, part.cast(), pid) }
}

/* ---- 1. Thin `SIFT_HOST_TRY` thunks for `sift_rs_preagg_build_gran_runs` ---- */

struct FindRecCall {
    c: *const RunBuildCbCtx,
    src_gen: u64,
    sg: u32,
    out: *mut SiftDerivedRecMetaC,
    found: bool,
}

unsafe extern "C" fn find_rec_thunk(raw: *mut c_void) {
    // SAFETY: zero live `Drop` locals; runs inside `SIFT_HOST_TRY`.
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

pub(super) unsafe extern "C" fn run_find_rec_try(
    arg: *mut c_void,
    src_gen: u64,
    sg: u32,
    out: *mut SiftDerivedRecMetaC,
    found: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates through `sift_host_try_thunk`.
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
    // SAFETY: zero live `Drop` locals; runs inside `SIFT_HOST_TRY`.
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

pub(super) unsafe extern "C" fn run_dv_align_try(
    arg: *mut c_void,
    si: u32,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates through `sift_host_try_thunk`.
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
    // SAFETY: zero live `Drop` locals; runs inside `SIFT_HOST_TRY`.
    unsafe {
        let call = &mut *raw.cast::<LookupSlotCall>();
        call.st_out = sift_merge_lookup_check_slot((*call.c).lplan, call.rec.cast(), call.phys_off);
    }
}

pub(super) unsafe extern "C" fn run_lookup_slot_try(
    arg: *mut c_void,
    rec: *const c_void,
    phys_off: u32,
    st_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates through `sift_host_try_thunk`.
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
    // SAFETY: zero live `Drop` locals; runs inside `SIFT_HOST_TRY`.
    unsafe {
        let call = &mut *raw.cast::<CdFoldedCall>();
        let c = &*call.c;
        let spec = c.spec.cast::<CPreaggIndexSpec>();
        call.ok = sift_preagg_cd_folded_matches(
            c.index,
            call.rec.cast(),
            (*c.lin).sources.add(call.si as usize).cast(),
            call.src_base,
            call.sg,
            call.span,
            c.folded_gs,
            (*spec).att_bloom,
            c.relevant_fold,
            call.dv_aligned,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "C" fn run_cd_folded_try(
    arg: *mut c_void,
    rec: *const c_void,
    si: u32,
    src_base: u32,
    sg: u32,
    span: u32,
    dv_aligned: bool,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates through `sift_host_try_thunk`.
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
    // SAFETY: zero live `Drop` locals; runs inside `SIFT_HOST_TRY`.
    unsafe {
        let call = &mut *raw.cast::<DictRemapCall>();
        let c = &*call.c;
        let spec = c.spec.cast::<CPreaggIndexSpec>();
        let mut leaf = -1;
        loop {
            leaf = bms_next_member((*spec).dict_leaves, leaf);
            if leaf < 0 {
                break;
            }
            let mut unmapped = false;
            let mut ncodes = 0u32;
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

pub(super) unsafe extern "C" fn run_dict_remap_try(
    arg: *mut c_void,
    si: u32,
    ok: *mut bool,
    needs_remap: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates through `sift_host_try_thunk`.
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

#[allow(clippy::too_many_arguments)]
unsafe fn open_list_merge_payload(
    index: *mut c_void,
    si: u32,
    r: *const SiftDerivedRecord,
    build: *mut SiftDerivedBuildPrefix,
    srcs: *mut CMergeLookupSources,
    all_base_ref: &mut bool,
    any_base_ref: &mut bool,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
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

#[allow(clippy::too_many_arguments)]
unsafe fn open_list_merge_sources(
    index: *mut c_void,
    lin: *const CSiftCompactLineageView,
    lgmap: *const CSiftCompactLineageGran,
    ng: u32,
    folded_gs: *const c_void,
    att_bloom: u64,
    relevant_fold: bool,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
    srcs: *mut CMergeLookupSources,
    gstate: *mut c_int,
    all_base_ref: &mut bool,
    any_base_ref: &mut bool,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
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
            let si = gm.src_idx;
            let sg = gm.src_granule;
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
            if !sift_merge_gran_clean(
                index,
                r,
                (src as *const crate::r3_f2_pc_ffi::compact_lineage::CSiftCompactLineageSrc).cast(),
                lgmap,
                g,
                *src_gran_base.add(si as usize),
                sg,
                folded_gs,
                att_bloom,
                relevant_fold,
                dv_miss,
            ) {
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

#[allow(clippy::too_many_arguments)]
unsafe fn merge_lookup_parts(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const CDerivedBase,
    spec: *const CPreaggIndexSpec,
    src: *const SiftDerivedSourcePart,
    base_part: *const CPart,
    lin: *const CSiftCompactLineageView,
    folded_gs: *const c_void,
    relevant_fold: bool,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        sift_f2c_phase_visit(63);
        let ng = (*src).part.ngranules;
        let gmap = sift_merge_lineage_gmap(lin, previous, ng);
        if gmap.is_null() {
            return false;
        }
        let mut srcs = MaybeUninit::<CMergeLookupSources>::zeroed().assume_init();
        let gstate = host_alloc_bytes((ng as usize) * size_of::<c_int>(), false).cast::<c_int>();
        let mut lplan = MaybeUninit::<CMergeLookupPlan>::zeroed().assume_init();
        let mut all_base_ref = true;
        let mut any_base_ref = false;
        let mut ok = false;
        sift_merge_lookup_plan_begin(&mut lplan, index, spec.cast(), previous, build);
        if open_list_merge_sources(
            index,
            lin,
            gmap,
            ng,
            folded_gs,
            (*spec).att_bloom,
            relevant_fold,
            previous,
            build,
            &mut srcs,
            gstate,
            &mut all_base_ref,
            &mut any_base_ref,
        ) && !(any_base_ref && !all_base_ref)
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
                ok = merge_lookup_part_build_exec(
                    heap,
                    index,
                    base,
                    spec,
                    src,
                    base_part,
                    lin,
                    &srcs,
                    gstate,
                    all_base_ref,
                    build,
                );
            }
        }
        sift_merge_lookup_plan_end(&mut lplan);
        for p in 0..(srcs.n as usize) {
            let dlp = *srcs.dlps.add(p);
            if !dlp.is_null() {
                sift_derived_list_close(dlp);
            }
        }
        ok
    }
}

mod run;
pub(super) use run::*;
