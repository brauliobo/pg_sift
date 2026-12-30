use super::super::derived_ledger_api::{
    record_granule_span, record_is_slice, record_range_slice, sift_derived_append_carried,
    sift_derived_lower, sift_derived_next_record, sift_derived_record,
};
use super::super::merge::{
    SiftCompactLineageSrcC, SiftPlannedGranRunC, sift_rs_preagg_build_gran_runs,
};
use super::super::ops::{SiftCompactLineageGranC, sift_rs_preagg_validate_col_lineage_grans};
#[cfg(feature = "testing")]
use super::super::sift_preagg_refresh_stats;
use super::super::spec::sift_rs_preagg_build_concat_gmap;
use super::cd_stamp::{sift_preagg_cd_folded_matches, sift_preagg_dv_source_aligned};
use crate::c::sift_host_free;
use crate::f2::consts::SIFT_DERIVED_BATCH_DV;
use crate::f2::preagg::api::am::{sift_f2c_current_mem_ctx, sift_part_open_desc};
use crate::f2::preagg::api::delta_merge::sift_part_in_memory;
use crate::f2::preagg::api::merge_exec::sift_compact_lineage_dict_map;
use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::common::{
    SIFT_CLNG_GRAN_EXACT, SIFT_CLNG_GRANULE_CONCAT, SIFT_CLNG_GRANULE_MAP,
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_GRANULE_LINKS,
    SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_PART_ID, SIFT_DERIVED_PART_PARTIALS,
    SIFT_DERIVED_RETAINED, SIFT_DERIVED_SRC_PATCHED, SIFT_DERIVED_UNSETTLED_DV, SIFT_MLU_CLEAN,
    SIFT_MLU_DIRTY, SIFT_MLU_ROUTE_ONLY, SIFT_MLU_UNUSABLE,
};
use crate::f2::preagg::lookup::orch::{
    sift_derived_list_dirty_view, sift_derived_list_view_cache,
    sift_host_lookup_cache_reset_scratch,
};
use crate::f2::preagg::pdl::preagg::sift_host_preagg_repalloc;
use crate::host::{
    SiftLookupPlanCtxInitArgs, host_alloc_bytes, sift_derived_list_stamps_current,
    sift_lookup_plan_ctx_end, sift_lookup_plan_ctx_init,
};
use crate::preagg::derived::abi::{SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::derived::budget::sift_derived_progress_carried;
use crate::preagg::lookup::deps::SiftDerivedListPart;
use crate::preagg::lookup::rdep::sift_lookup_rdep_dirty_granules;
use crate::preagg::lookup::read_api::{
    sift_derived_list_close, sift_derived_list_granule_dependent, sift_derived_list_load_deps,
    sift_derived_list_matches_view, sift_derived_list_open_plan, sift_derived_list_refs_match,
};
use crate::preagg::lookup::route::SiftPlanBudget;
use crate::shared::{
    CDerivedListBuildView, CDerivedListHdr, CLookupPlanCtx, CPartIn, CSecInput,
    CSiftCompactLineageGran, CSiftCompactLineageView, SiftPartDesc,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_f2_derived::lookup::{MergeSlotAction, SIFT_LDEP_HDR_BYPASS_ONLY, decide_merge_slot_rdep};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::lookup::impact::sift_lookup_route_record_pruned;
/// C-ABI mirror of `SiftMergeLookupPlan` (`src/col/f2/preagg/merge_lookup.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMergeLookupPlan {
    pub index: *mut sift_abi::HostRel,
    pub spec: *const c_void,
    pub previous: *const SiftDerivedLedger,
    pub build: *mut SiftDerivedBuildPrefix,
    pub plan_cx: *mut sift_abi::HostMemCtx,
    pub cx: *mut sift_abi::HostMemCtx,
    pub lctx: CLookupPlanCtx,
    pub budget: SiftPlanBudget,
    pub rec: SiftDerivedRecord,
    pub sp: *mut sift_pg_col::host::types::CSiftPart,
    pub dlp: *mut SiftDerivedListPart,
    pub rdep_bm: *const u8,
    pub phys_ng: u32,
    pub rdep_nchanged: u32,
    pub valid: bool,
    pub view_ok: bool,
    pub stamps_current: bool,
    pub route_pruned: bool,
    pub rdep_ready: bool,
    pub rdep_ok: bool,
    pub bypass_only: bool,
    pub _pad0: u8,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMergeGranRun {
    pub rec: SiftDerivedRecord,
    pub out_rec: SiftDerivedRecord,
    pub src_gen: u64,
    pub src_idx: u32,
    pub src_gran: u32,
    pub out_gran: u32,
    pub slot_off: u32,
    pub span: u32,
    pub needs_rewrite: bool,
    pub needs_corr: bool,
    pub apply_dv: bool,
    pub apply_cd: bool,
    pub route_changed: bool,
    pub dirty: bool,
    pub _pad0: [u8; 2],
}
#[repr(C)]
pub(super) struct RunBuildCbCtx {
    pub index: *mut sift_abi::HostRel,
    pub spec: *const c_void,
    pub lin: *const CSiftCompactLineageView,
    pub folded_gs: *const c_void,
    pub relevant_fold: bool,
    pub previous: *const SiftDerivedLedger,
    pub lplan: *mut CMergeLookupPlan,
}
use crate::f2::preagg::api::build_cd::sift_part_granule_dir;
use crate::f2::preagg::common::{MemoryContextDelete, MemoryContextReset};
use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;
use sift_pg_base::pg::externs::sift_format_write_ceiling;
use sift_pg_core::sys::runtime::spool::sift_spool_read;
/* ---- 1. Merge runs replacing col/f2/preagg/merge_runs.c ---- */
pub unsafe fn sift_merge_gran_dv_clean(
    r: *const SiftDerivedRecord,
    gmap: *const CSiftCompactLineageGran,
    out_gran: u32,
    folded_gs: *const super::abi::CGranuleStateSec,
    src_gran_idx: u32,
) -> bool {
    unsafe {
        let r = &*r;
        let gs = folded_gs;
        let count = gs.as_ref().map_or(0, |gs| gs.count);
        let has_folded = !gs.is_null() && src_gran_idx < count;
        let folded_flags = if has_folded {
            let ents = gs.add(1).cast::<super::abi::CGranuleState>();
            (*ents.add(src_gran_idx as usize)).flags
        } else {
            0
        };
        sift_f2_preagg::merge_plan::is_gran_dv_clean(
            r.link.src_dv_gen,
            r.link.src_ndead,
            (*gmap.add(out_gran as usize)).flags,
            has_folded.then_some(folded_flags),
        )
    }
}
pub unsafe fn sift_merge_gran_clean(
    index: *mut sift_abi::HostRel,
    r: *const SiftDerivedRecord,
    src: *const SiftCompactLineageSrcC,
    gmap: *const CSiftCompactLineageGran,
    out_gran: u32,
    src_base: u32,
    src_gran: u32,
    folded_gs: *const c_void,
    att_bloom: u64,
    relevant_fold: bool,
    dv_miss: bool,
) -> bool {
    unsafe {
        (!dv_miss
            || sift_merge_gran_dv_clean(r, gmap, out_gran, folded_gs.cast(), src_base + src_gran))
            && sift_preagg_cd_folded_matches(
                index,
                r,
                src,
                src_base,
                src_gran,
                1,
                folded_gs,
                att_bloom,
                relevant_fold,
                true,
            )
    }
}
pub unsafe fn sift_merge_sources_sliced(
    lin: &CSiftCompactLineageView,
    previous: *const SiftDerivedLedger,
) -> bool {
    unsafe {
        let sources_s = sift_pg_base::guard::opt_slice(lin.sources, (lin.hdr.nsources) as usize);
        for i in 0..lin.hdr.nsources {
            let s = &sources_s[i as usize];
            let m = sift_derived_record(previous, s.src_gen);
            if m.is_null()
                || record_is_slice(&*m)
                || record_granule_span(&*m) != s.ngranules
                || (s.ngranules > 1 && ((*m).link.flags & SIFT_DERIVED_PART_PARTIALS) == 0)
            {
                return true;
            }
        }
        false
    }
}
unsafe fn sift_merge_build_gran_runs_inner(
    index: *mut sift_abi::HostRel,
    spec: *const super::abi::CPreaggIndexSpec,
    lin: *const CSiftCompactLineageView,
    gmap: *const CSiftCompactLineageGran,
    ng: u32,
    ns: u32,
    folded_gs: *const super::abi::CGranuleStateSec,
    relevant_fold: bool,
    corrs: *const super::abi::CTransformPreaggCorrs,
    previous: *const SiftDerivedLedger,
    lplan: &mut CMergeLookupPlan,
    runs: *mut CMergeGranRun,
    any_rewrite_out: &mut bool,
) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        let cspec = &*spec;
        let has_lookup = !cspec.lookup.decl.is_null();
        let att_bloom = cspec.att_bloom;
        let cb = RunBuildCbCtx {
            index,
            spec: spec.cast(),
            lin,
            folded_gs: folded_gs.cast(),
            relevant_fold,
            previous,
            lplan,
        };
        let gs = folded_gs;
        let nfolded = gs.as_ref().map_or(0, |gs| gs.count);
        let folded_flags = if nfolded > 0 {
            let arr = host_alloc_array::<u16>(nfolded as usize, false);
            let ents = gs.add(1).cast::<super::abi::CGranuleState>();
            let arr_s = sift_pg_base::guard::opt_slice_mut(arr, (nfolded) as usize);
            let ents_s = sift_pg_base::guard::opt_slice(ents, (nfolded) as usize);
            for i in 0..nfolded {
                arr_s[i as usize] = ents_s[i as usize].flags;
            }
            arr
        } else {
            ptr::null_mut()
        };
        let planned = host_alloc_bytes(
            (ng.max(1) as usize) * size_of::<SiftPlannedGranRunC>(),
            false,
        )
        .cast::<SiftPlannedGranRunC>();
        let mut nruns: c_int = -1;
        let mut any_rw = false;
        let corrs_complete = corrs.as_ref().is_some_and(|corrs| corrs.complete);
        let mut host = super::merge_relink::RunBuildHost {
            cb,
            recs: Vec::new(),
        };
        let lin = &*lin;
        sift_rs_preagg_build_gran_runs(
            opt_slice(lin.sources.cast(), ns as usize),
            opt_slice(gmap.cast(), ng as usize),
            ng,
            lin.gran_att_bloom,
            folded_flags,
            nfolded,
            has_lookup,
            corrs_complete,
            relevant_fold,
            att_bloom,
            sift_format_write_ceiling,
            &mut host,
            |h, idx| h.recs[idx],
            planned,
            ng,
            &mut nruns,
            &mut any_rw,
        )?;
        let planned_s = sift_pg_base::guard::opt_slice(planned, nruns.max(0) as usize);
        let runs_s = sift_pg_base::guard::opt_slice_mut(runs, nruns.max(0) as usize);
        for i in 0..(nruns.max(0) as usize) {
            let pl = &planned_s[i];
            let dst = &mut runs_s[i];
            *dst = sift_pg_base::zero::FromZeros::new_zeroed();
            dst.src_gen = pl.src_gen;
            dst.src_idx = pl.src_idx;
            dst.src_gran = pl.src_gran;
            dst.out_gran = pl.out_gran;
            dst.slot_off = pl.slot_off;
            dst.span = pl.span;
            dst.needs_rewrite = pl.needs_rewrite;
            dst.needs_corr = pl.needs_corr;
            dst.apply_dv = pl.apply_dv;
            dst.apply_cd = pl.apply_cd;
            dst.route_changed = pl.route_changed;
            dst.dirty = pl.dirty;
            if !pl.rec_ptr.is_null() {
                dst.rec = *pl.rec_ptr.cast::<SiftDerivedRecord>();
            }
        }
        sift_pg_base::guard::free_opt(folded_flags);
        sift_host_free(planned);
        if nruns >= 0 {
            *any_rewrite_out = any_rw;
        }
        let _ = sift_preagg_dv_source_aligned;
        Ok(nruns)
    }
}
pub unsafe fn sift_merge_build_gran_runs(
    index: *mut sift_abi::HostRel,
    spec: *const super::abi::CPreaggIndexSpec,
    lin: *const CSiftCompactLineageView,
    gmap: *const CSiftCompactLineageGran,
    ng: u32,
    ns: u32,
    folded_gs: *const super::abi::CGranuleStateSec,
    relevant_fold: bool,
    corrs: *const super::abi::CTransformPreaggCorrs,
    previous: *const SiftDerivedLedger,
    lplan: &mut CMergeLookupPlan,
    runs: *mut CMergeGranRun,
    any_rewrite_out: &mut bool,
) -> c_int {
    let mut nruns: c_int = -1;
    unsafe {
        crate::pg_result(index, || {
            nruns = sift_merge_build_gran_runs_inner(
                index,
                spec,
                lin,
                gmap,
                ng,
                ns,
                folded_gs,
                relevant_fold,
                corrs,
                previous,
                lplan,
                runs,
                any_rewrite_out,
            )?;
            Ok(())
        });
    }
    nruns
}
pub unsafe fn sift_merge_emit_carried_run(
    base_rel: *mut sift_abi::HostRel,
    base_part: *const sift_pg_col::host::types::CSiftPart,
    desc: *const SiftPartDesc,
    dir: &mut *const CSiftGranuleDesc,
    run: *const CMergeGranRun,
    build: *mut SiftDerivedBuildPrefix,
) {
    unsafe {
        let run = &*run;
        let mut r = run.rec;
        let rlen = record_granule_span(&r);
        if run.src_gran != r.granule || run.span != rlen {
            if (*dir).is_null() {
                *dir = sift_part_granule_dir(base_rel, base_part);
            }
            let mut rows = 0u64;
            for k in 0..run.span {
                rows += u64::from((*(*dir).add((run.out_gran + k) as usize)).nrows);
            }
            r.part.nrows = rows;
            let _ = record_range_slice(&mut r, run.src_gran, run.span, false);
            r.link.flags |= SIFT_DERIVED_BATCH_DV;
        }
        r.link.src_gen = (*desc).part_gen;
        r.link.src_dv_gen = 0;
        r.link.src_ndead = 0;
        r.link.flags &= !SIFT_DERIVED_RETAINED;
        r.granule = run.out_gran;
        if !(*build).lookup_view.is_null() {
            let lv = &*(*build).lookup_view.cast::<CDerivedListBuildView>();
            sift_pg_base::guard::copy_opt(
                lv.stamps_raw.as_ptr(),
                r.lookup_stamp.as_mut_ptr().cast::<u8>(),
                32,
            );
            r.link.flags |= 1u32 << 9; // SIFT_DERIVED_LOOKUP_STAMPS
        }
        sift_derived_append_carried(build.cast(), &r);
        sift_derived_progress_carried(build, r.part.nrows);
    }
}
pub unsafe fn sift_merge_try_col_lineage_carry(
    spec: *const super::abi::CPreaggIndexSpec,
    desc: *const SiftPartDesc,
    lin: &CSiftCompactLineageView,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    unsafe {
        let desc = &*desc;
        let cspec = &*spec;
        let has_lookup = !cspec.lookup.decl.is_null();
        let (att_bloom, dict_leaves) = (cspec.att_bloom, cspec.dict_leaves);
        let ng = desc.ngranules;
        if previous.is_null()
            || (*previous).n == 0
            || has_lookup
            || att_bloom == 0
            || (*lin).grans.is_null()
            || (*lin).gran_att_bloom.is_null()
            || ng == 0
            || (*lin).hdr.ngranules != ng
            || (*lin).hdr.out_nrows != desc.nrows
        {
            return false;
        }
        let (mut col_lin_ok, mut si) = (false, 0u32);
        pg_global::result(|| {
            let lin_ref = &*lin;
            sift_rs_preagg_validate_col_lineage_grans(
                opt_slice(lin_ref.grans.cast(), ng as usize),
                opt_slice(lin_ref.gran_att_bloom, ng as usize),
                ng,
                lin_ref.hdr.nsources,
                att_bloom,
                &mut col_lin_ok,
                &mut si,
            )
        });
        if !col_lin_ok {
            return false;
        }
        let src_gen = (*(*lin).sources.add(si as usize)).src_gen;
        let bad_flags = SIFT_DERIVED_SRC_PATCHED
            | SIFT_DERIVED_UNSETTLED_DV
            | SIFT_DERIVED_HAS_WHERE_EXC
            | SIFT_DERIVED_BATCH_CD;
        let mut pos = sift_derived_lower(previous, src_gen);
        let mut r = SiftDerivedRecord::default();
        let mut carried: *mut SiftDerivedRecord = ptr::null_mut();
        let mut ncarried: c_int = 0;
        let mut cap: c_int = 0;
        let (mut covered, mut total_rows) = (0u32, 0u64);
        let max_cap = (PG_MAX_ALLOC_SIZE / size_of::<SiftDerivedRecord>()) as c_int;
        while sift_derived_next_record(previous, src_gen, &mut pos, &mut r) {
            if r.link.derived_gen == 0
                || (r.link.flags & bad_flags) != 0
                || r.link.src_dv_gen != 0
                || r.link.src_ndead != 0
            {
                sift_pg_base::guard::free_opt(carried);
                return false;
            }
            if (r.link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0 {
                for leaf in sift_pg_base::pg::ast::bms_iter(dict_leaves.cast()) {
                    let (mut unmapped, mut ncodes) = (false, 0u32);
                    let cm = sift_compact_lineage_dict_map(
                        lin,
                        si,
                        leaf as u16,
                        &mut unmapped,
                        &mut ncodes,
                    );
                    if unmapped || !cm.is_null() {
                        sift_pg_base::guard::free_opt(carried);
                        return false;
                    }
                }
            }
            if ncarried == cap {
                let ncap = if cap > 0 { (cap * 2).min(max_cap) } else { 8 };
                carried = sift_host_preagg_repalloc(
                    carried.cast(),
                    (ncap as usize) * size_of::<SiftDerivedRecord>(),
                )
                .cast();
                cap = ncap;
            }
            r.link.src_gen = desc.part_gen;
            r.link.src_dv_gen = 0;
            r.link.src_ndead = 0;
            r.link.flags &= !SIFT_DERIVED_RETAINED;
            carried.add(ncarried as usize).write(r);
            ncarried += 1;
            covered += if (*previous).header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
                record_granule_span(&r)
            } else {
                ng
            };
            total_rows += r.part.nrows;
        }
        if ncarried == 0 || covered != ng || total_rows != desc.nrows {
            sift_pg_base::guard::free_opt(carried);
            return false;
        }
        for i in 0..(ncarried as usize) {
            sift_derived_append_carried(build.cast(), carried.add(i));
        }
        sift_host_free(carried);
        sift_derived_progress_carried(build, desc.nrows);
        true
    }
}
/* ---- 2. Merge lookup helpers replacing col/f2/preagg/merge_lookup.c ---- */
pub unsafe fn sift_merge_lookup_plan_begin(
    p: &mut CMergeLookupPlan,
    index: *mut sift_abi::HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
) {
    unsafe {
        *p = sift_pg_base::zero::FromZeros::new_zeroed();
        let p = &mut *p;
        p.index = index;
        p.spec = spec.cast();
        p.previous = previous;
        p.build = build;
        let outer = sift_f2c_current_mem_ctx();
        p.plan_cx = sift_mem_allocset_create(outer, c"sift merge lookup ctx".as_ptr()).cast();
        p.cx = sift_mem_allocset_create(outer, c"sift merge lookup plan".as_ptr()).cast();
        if !previous.is_null() && !build.is_null() {
            let view = (*build).lookup_view.cast::<CDerivedListBuildView>();
            if !view.is_null() && !(*view).snapshot.is_null() {
                sift_lookup_plan_ctx_init(SiftLookupPlanCtxInitArgs {
                    lctx: &mut p.lctx,
                    index,
                    spec,
                    ledger: previous,
                    view,
                    verdict: (*previous).verdict,
                    cx: p.plan_cx,
                    budget: &mut p.budget,
                });
            }
        }
    }
}
pub unsafe fn sift_merge_lookup_plan_end(p: *mut CMergeLookupPlan) {
    if p.is_null() {
        return;
    }
    unsafe {
        let p = &mut *p;
        if !p.dlp.is_null() {
            sift_derived_list_close(p.dlp);
        }
        sift_lookup_plan_ctx_end(&raw mut p.lctx);
        if !p.cx.is_null() {
            MemoryContextDelete(p.cx);
        }
        if !p.plan_cx.is_null() {
            MemoryContextDelete(p.plan_cx);
        }
        *p = sift_pg_base::zero::FromZeros::new_zeroed();
    }
}
pub unsafe fn sift_merge_lookup_check_slot(
    p: *mut CMergeLookupPlan,
    r: *const SiftDerivedRecord,
    pslot: u32,
) -> c_int {
    unsafe {
        let p = &mut *p;
        let view = (*p.build).lookup_view.cast::<CDerivedListBuildView>();
        let Some(r) = r.as_ref() else {
            return SIFT_MLU_UNUSABLE;
        };
        let Some(view_ref) = view.as_ref() else {
            return SIFT_MLU_UNUSABLE;
        };
        if view_ref.snapshot.is_null() || r.link.derived_gen == 0 {
            return SIFT_MLU_UNUSABLE;
        }
        if p.lctx.cert_all_clean && r.part.ngranules > 0 {
            return if pslot >= r.part.ngranules {
                SIFT_MLU_UNUSABLE
            } else {
                SIFT_MLU_CLEAN
            };
        }
        let same_payload = p.valid
            && p.rec.link.derived_gen == r.link.derived_gen
            && p.rec.part.header_blk == r.part.header_blk;
        if !same_payload {
            if !p.dlp.is_null() {
                sift_derived_list_close(p.dlp);
                p.dlp = ptr::null_mut();
            }
            MemoryContextReset(p.cx);
            p.sp = ptr::null_mut();
            p.rdep_bm = ptr::null();
            p.phys_ng = 0;
            p.rdep_nchanged = 0;
            p.view_ok = false;
            p.stamps_current = false;
            p.route_pruned = false;
            p.rdep_ready = false;
            p.rdep_ok = false;
            p.bypass_only = false;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(p.cx);
            let prev = &*p.previous;
            let mut stamps_matched = false;
            if r.part.ngranules > 0
                && sift_lookup_route_record_pruned(
                    p.index,
                    &raw mut p.lctx,
                    p.previous,
                    r,
                    p.spec.cast(),
                    view,
                    &mut stamps_matched,
                )
            {
                p.route_pruned = true;
                p.view_ok = true;
                p.stamps_current = stamps_matched;
                p.phys_ng = r.part.ngranules;
            } else {
                p.sp = sift_part_open_desc(p.index, &r.part, SIFT_DERIVED_PART_ID);
                p.dlp = sift_derived_list_open_plan(p.index, p.sp);
                if !p.dlp.is_null() && !p.sp.is_null() {
                    p.phys_ng = (*p.sp).hdr.ngranules;
                    let stamps = if prev.lookup_certified {
                        Some(&prev.certified_lookup)
                    } else if (r.link.flags & ((1u32 << 4) | (1u32 << 9))) != 0 {
                        Some(&r.lookup_stamp)
                    } else {
                        None
                    };
                    if let Some(stamps) = stamps {
                        let dh = &mut *(&raw mut (*p.dlp).hdr).cast::<CDerivedListHdr>();
                        dh.entity_stamp_lineage = stamps[0].lineage;
                        dh.entity_stamp_xmin = stamps[0].xmin;
                        dh.lookup_stamp_lineage = stamps[1].lineage;
                        dh.lookup_stamp_xmin = stamps[1].xmin;
                    }
                    p.view_ok = sift_derived_list_matches_view(p.dlp, view);
                    if p.view_ok {
                        p.stamps_current = sift_derived_list_stamps_current(
                            prev.verdict,
                            p.dlp,
                            view_ref.snapshot,
                        );
                    }
                }
            }
            drop(_mcxt);
            p.rec = *r;
            p.valid = true;
        }
        if !p.view_ok || pslot >= p.phys_ng {
            return SIFT_MLU_UNUSABLE;
        }
        if p.route_pruned {
            #[cfg(feature = "testing")]
            if !p.stamps_current {
                sift_preagg_refresh_stats.lookup_exact_matches += 1;
            }
            return SIFT_MLU_CLEAN;
        }
        if p.dlp.is_null() {
            return SIFT_MLU_UNUSABLE;
        }
        if p.stamps_current {
            return SIFT_MLU_CLEAN;
        }
        let cspec = &*p.spec.cast::<super::abi::CPreaggIndexSpec>();
        let cache = sift_derived_list_view_cache(
            (&cspec.lookup as *const super::abi::CListLookupSource).cast(),
            cspec.plan.ncols,
            view,
        );
        if cache.is_null() {
            return SIFT_MLU_UNUSABLE;
        }
        if !p.rdep_ready {
            sift_derived_list_load_deps(p.dlp);
            if !(*p.dlp).deps_v2_hdr.is_null()
                && ((*(*p.dlp).deps_v2_hdr).flags & SIFT_LDEP_HDR_BYPASS_ONLY) != 0
            {
                p.bypass_only = true;
            } else {
                let dh = (&raw const (*p.dlp).hdr).cast::<CDerivedListHdr>();
                let dirty = sift_derived_list_dirty_view(cache, dh);
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(p.cx);
                let (mut rdep_bm, mut nchanged) = (ptr::null_mut(), 0u32);
                let ok = sift_lookup_rdep_dirty_granules(
                    p.dlp,
                    p.phys_ng,
                    dirty,
                    &mut rdep_bm,
                    &mut nchanged,
                );
                drop(_mcxt);
                p.rdep_ok = ok;
                p.rdep_nchanged = nchanged;
                p.rdep_bm = rdep_bm;
            }
            p.rdep_ready = true;
        }
        let bm_slice = if !p.rdep_bm.is_null() && p.phys_ng > 0 {
            opt_slice(p.rdep_bm, (p.phys_ng as usize).div_ceil(8))
        } else {
            &[]
        };
        if let MergeSlotAction::Clean { exact_match } =
            decide_merge_slot_rdep(p.bypass_only, p.rdep_ok, p.rdep_nchanged, bm_slice, pslot)
        {
            #[cfg(feature = "testing")]
            if exact_match {
                sift_preagg_refresh_stats.lookup_exact_matches += 1;
            }
            let _ = exact_match;
            return SIFT_MLU_CLEAN;
        }
        if !sift_derived_list_granule_dependent(p.dlp, pslot) {
            return SIFT_MLU_CLEAN;
        }
        let mut route_changed = false;
        let unchanged = sift_derived_list_refs_match(p.dlp, pslot, cache, &mut route_changed);
        sift_host_lookup_cache_reset_scratch(cache);
        if unchanged && !route_changed {
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.lookup_exact_matches += 1;
            }
            return SIFT_MLU_CLEAN;
        }
        if unchanged {
            SIFT_MLU_ROUTE_ONLY
        } else {
            SIFT_MLU_DIRTY
        }
    }
}
pub unsafe fn sift_merge_lineage_gmap(
    lin: *const CSiftCompactLineageView,
    previous: *const SiftDerivedLedger,
    ng: u32,
) -> *mut CSiftCompactLineageGran {
    unsafe {
        let lin = &*lin;
        let ns = lin.hdr.nsources;
        if ng == 0 {
            return ptr::null_mut();
        }
        if (lin.hdr.flags & SIFT_CLNG_GRANULE_MAP) != 0 {
            if lin.hdr.ngranules != ng || lin.grans.is_null() {
                return ptr::null_mut();
            }
            let grans_s = sift_pg_base::guard::opt_slice(lin.grans, (ng) as usize);
            for g in 0..ng {
                let gr = &grans_s[g as usize];
                if (gr.flags & SIFT_CLNG_GRAN_EXACT) != 0 && gr.src_idx >= ns {
                    return ptr::null_mut();
                }
            }
            return lin.grans.cast_mut();
        }
        if (lin.hdr.flags & SIFT_CLNG_GRANULE_CONCAT as u32) == 0 {
            return ptr::null_mut();
        }
        let sng = host_alloc_bytes((ns.max(1) as usize) * size_of::<u32>(), false).cast::<u32>();
        let sources_s = sift_pg_base::guard::opt_slice(lin.sources, (ns) as usize);
        let sng_s = sift_pg_base::guard::opt_slice_mut(sng, (ns) as usize);
        for i in 0..ns {
            let src = &sources_s[i as usize];
            let mut sg = src.ngranules;
            if sg == 0 {
                let mut pos = sift_derived_lower(previous, src.src_gen);
                let mut tmp = SiftDerivedRecord::default();
                while sift_derived_next_record(previous, src.src_gen, &mut pos, &mut tmp) {
                    sg += record_granule_span(&tmp);
                }
            }
            sng_s[i as usize] = sg;
        }
        let gmap = host_alloc_array::<CSiftCompactLineageGran>(ng as usize, false);
        let mut ok = false;
        pg_global::result(|| {
            sift_rs_preagg_build_concat_gmap(
                opt_slice(sng, ns as usize),
                ng,
                gmap.cast::<SiftCompactLineageGranC>(),
                &mut ok,
            )
        });
        sift_host_free(sng);
        if ok { gmap } else { ptr::null_mut() }
    }
}
pub(crate) unsafe fn sift_preagg_read_run(
    index: *mut sift_abi::HostRel,
    runs: *mut c_void,
    ncols: c_int,
    rows: &mut u64,
) -> *const sift_pg_col::host::types::CSiftPart {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_STREAM_READ_RUN);
    unsafe {
        let mut header = [0u64; 3];
        sift_spool_read(
            runs.cast(),
            header.as_mut_ptr().cast(),
            size_of::<[u64; 3]>(),
        );
        *rows = header[0];
        let mut sec = [CSecInput::default(); 2];
        sec[0].tag = sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16;
        sec[1].tag = sift_f2_wire::tags::SiftSectionTag::SecDicts as u16;
        let nsec = if header[2] != 0 { 2usize } else { 1usize };
        for i in 0..nsec {
            let slen = header[i + 1];
            let data = host_alloc_bytes(slen as usize, false);
            sec[i].len = slen;
            sift_spool_read(runs.cast(), data.cast(), slen as usize);
            sec[i].data = data.cast();
        }
        let mut pin = CPartIn::default();
        pin.part_id = SIFT_DERIVED_PART_ID;
        pin.level = 1;
        pin.ncols = ncols as u16;
        pin.nrows = header[0];
        pin.ngranules = 1;
        pin.sections = sec.as_ptr();
        pin.nsections = nsec as c_int;
        pin.inline_extent_cap = -1;
        let mut desc = <SiftPartDesc as sift_pg_base::zero::FromZeros>::new_zeroed();
        sift_part_in_memory(index, &pin, &mut desc)
    }
}
pub unsafe fn sift_merge_lookup_headers_match(
    a: *const SiftDerivedListPart,
    b: *const SiftDerivedListPart,
) -> bool {
    unsafe {
        let a = &*a;
        let b = &*b;
        let ha: &CDerivedListHdr = &*(&raw const a.hdr).cast::<CDerivedListHdr>();
        let hb: &CDerivedListHdr = &*(&raw const b.hdr).cast::<CDerivedListHdr>();
        if ha.entity_relid != hb.entity_relid
            || ha.lookup_relid != hb.lookup_relid
            || ha.fk_leaf != hb.fk_leaf
            || ha.list_group1 != hb.list_group1
            || ha.bypass_leaf != hb.bypass_leaf
            || ha.n_out != hb.n_out
            || ha.n_out > 2
        {
            return false;
        }
        let (aw, bw) = (a.where_str, b.where_str);
        if aw.is_null() != bw.is_null() {
            return false;
        }
        if !aw.is_null() {
            let sa = core::ffi::CStr::from_ptr(aw).to_bytes();
            let sb = sift_pg_base::cstr::cstr_bytes(bw);
            if sa != sb {
                return false;
            }
        }
        true
    }
}

sift_pg_base::from_zeros!(CMergeLookupPlan);

sift_pg_base::from_zeros!(CMergeGranRun);
