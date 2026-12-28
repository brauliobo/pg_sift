use super::super::derived_ledger_api::{
    record_granule_span, record_is_slice, record_range_slice, sift_derived_append_carried,
    sift_derived_lower, sift_derived_next_record, sift_derived_record,
};
use super::super::merge::{
    SiftCompactLineageSrcC, SiftPlannedGranRunC, SiftRsPreaggBuildGranRunsArgs,
    sift_rs_preagg_build_gran_runs,
};
use super::super::ops::{SiftCompactLineageGranC, sift_rs_preagg_validate_col_lineage_grans};
#[cfg(feature = "testing")]
use super::super::sift_preagg_refresh_stats;
use super::super::spec::sift_rs_preagg_build_concat_gmap;
use super::cd_stamp::{
    SiftPreaggCdFoldedMatchesArgs, sift_preagg_cd_folded_matches, sift_preagg_dv_source_aligned,
};
use crate::c::sift_host_free;
use crate::f2::consts::SIFT_DERIVED_BATCH_DV;
use crate::f2::preagg::api::am::{sift_f2c_current_mem_ctx, sift_part_open_desc};
use crate::f2::preagg::api::delta_merge::sift_part_in_memory;
use crate::f2::preagg::api::merge_exec::sift_compact_lineage_dict_map;
use crate::f2::preagg::common::{
    SIFT_CLNG_GRAN_EXACT, SIFT_CLNG_GRANULE_CONCAT, SIFT_CLNG_GRANULE_MAP,
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_PART_ID,
    SIFT_DERIVED_RETAINED, SIFT_DERIVED_SRC_PATCHED, SIFT_DERIVED_UNSETTLED_DV, SIFT_MLU_CLEAN,
    SIFT_MLU_DIRTY, SIFT_MLU_ROUTE_ONLY, SIFT_MLU_UNUSABLE,
};
use crate::f2::preagg::common::{
    SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_PART_PARTIALS,
};
use crate::f2::preagg::lookup::orch::sift_derived_list_view_cache;
use crate::f2::preagg::part::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2::preagg::pdl::preagg::sift_host_preagg_repalloc;
use crate::host::host_alloc_bytes;
use crate::host::sift_derived_list_stamps_current;
use crate::preagg::derived::abi::{SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::derived::budget::sift_derived_progress_carried;
use crate::preagg::lookup::deps::SiftDerivedListPart;
use crate::preagg::lookup::read_api::{
    sift_derived_list_close, sift_derived_list_granule_dependent, sift_derived_list_matches_view,
    sift_derived_list_open, sift_derived_list_refs_match,
};
use crate::shared::CDerivedListHdr;
use crate::shared::{
    CDerivedListBuildView, CPartIn, CSecInput, CSiftCompactLineageGran, CSiftCompactLineageView,
    SiftPartDesc,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
/// C-ABI mirror of `SiftMergeLookupPlan` (`src/col/f2/preagg/merge_lookup.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMergeLookupPlan {
    pub index: *mut sift_abi::HostRel,
    pub spec: *const c_void,
    pub previous: *const SiftDerivedLedger,
    pub build: *mut SiftDerivedBuildPrefix,
    pub cx: *mut sift_abi::HostMemCtx,
    pub rec: SiftDerivedRecord,
    pub sp: *mut sift_pg_col::host::types::CSiftPart,
    pub dlp: *mut SiftDerivedListPart,
    pub valid: bool,
    pub view_ok: bool,
    pub stamps_current: bool,
    pub _pad0: [u8; 5],
}
sift_pg_base::from_zeros!(CMergeLookupPlan);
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
use crate::f2::preagg::common::{MemoryContextDelete, MemoryContextReset, bms_next_member};
use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;
use sift_pg_base::pg::externs::sift_format_write_ceiling;
use sift_pg_core::sys::runtime::spool::sift_spool_read;
/* ---- 1. Merge runs replacing col/f2/preagg/merge_runs.c ---- */
pub unsafe fn sift_merge_gran_dv_clean(
    r: *const SiftDerivedRecord,
    gmap: *const CSiftCompactLineageGran,
    out_gran: u32,
    folded_gs: *const c_void,
    src_gran_idx: u32,
) -> bool {
    unsafe {
        let gs = folded_gs.cast::<super::abi::CGranuleStateSec>();
        let count = if !gs.is_null() { (*gs).count } else { 0 };
        let has_folded = !gs.is_null() && src_gran_idx < count;
        let folded_flags = if has_folded {
            let ents = gs.byte_add(16).cast::<super::abi::CGranuleState>();
            (*ents.add(src_gran_idx as usize)).flags
        } else {
            0
        };
        sift_f2_preagg::merge_plan::is_gran_dv_clean(
            (*r).link.src_dv_gen,
            (*r).link.src_ndead,
            (*gmap.add(out_gran as usize)).flags,
            has_folded.then_some(folded_flags),
        )
    }
}
#[derive(Debug)]
pub struct SiftMergeGranCleanArgs {
    pub index: *mut sift_abi::HostRel,
    pub r: *const SiftDerivedRecord,
    pub src: *const SiftCompactLineageSrcC,
    pub gmap: *const CSiftCompactLineageGran,
    pub out_gran: u32,
    pub src_base: u32,
    pub src_gran: u32,
    pub folded_gs: *const c_void,
    pub att_bloom: u64,
    pub relevant_fold: bool,
    pub dv_miss: bool,
}
pub unsafe fn sift_merge_gran_clean(
    SiftMergeGranCleanArgs {
        index,
        r,
        src,
        gmap,
        out_gran,
        src_base,
        src_gran,
        folded_gs,
        att_bloom,
        relevant_fold,
        dv_miss,
    }: SiftMergeGranCleanArgs,
) -> bool {
    unsafe {
        (!dv_miss || sift_merge_gran_dv_clean(r, gmap, out_gran, folded_gs, src_base + src_gran))
            && sift_preagg_cd_folded_matches(SiftPreaggCdFoldedMatchesArgs {
                index,
                r,
                s: src,
                src_gran_base: src_base,
                start_g: src_gran,
                span: 1,
                folded_gs,
                att_bloom,
                relevant_fold,
                dv_aligned: true,
            })
    }
}
pub unsafe fn sift_merge_sources_sliced(
    lin: &CSiftCompactLineageView,
    previous: *const SiftDerivedLedger,
) -> bool {
    unsafe {
        for i in 0..lin.hdr.nsources {
            let s = &*lin.sources.add(i as usize);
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
#[derive(Debug)]
pub struct SiftMergeBuildGranRunsArgs<'a0, 'a1> {
    pub index: *mut sift_abi::HostRel,
    pub spec: *const c_void,
    pub lin: *const CSiftCompactLineageView,
    pub gmap: *const CSiftCompactLineageGran,
    pub ng: u32,
    pub ns: u32,
    pub folded_gs: *const c_void,
    pub relevant_fold: bool,
    pub corrs: *const c_void,
    pub previous: *const SiftDerivedLedger,
    pub lplan: &'a0 mut CMergeLookupPlan,
    pub runs: *mut CMergeGranRun,
    pub any_rewrite_out: &'a1 mut bool,
}
pub unsafe fn sift_merge_build_gran_runs(
    SiftMergeBuildGranRunsArgs {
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
    }: SiftMergeBuildGranRunsArgs<'_, '_>,
) -> c_int {
    unsafe {
        let cspec = spec.cast::<super::abi::CPreaggIndexSpec>();
        let has_lookup = !(*cspec).lookup.decl.is_null();
        let att_bloom = (*cspec).att_bloom;
        let mut cb = RunBuildCbCtx {
            index,
            spec,
            lin,
            folded_gs,
            relevant_fold,
            previous,
            lplan,
        };
        let gs = folded_gs.cast::<super::abi::CGranuleStateSec>();
        let nfolded = if !gs.is_null() { (*gs).count } else { 0 };
        let folded_flags = if nfolded > 0 {
            let arr = host_alloc_bytes((nfolded as usize) * size_of::<u16>(), false).cast::<u16>();
            let ents = gs.byte_add(16).cast::<super::abi::CGranuleState>();
            for i in 0..nfolded {
                *arr.add(i as usize) = (*ents.add(i as usize)).flags;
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
        let corrs_complete =
            !corrs.is_null() && (*corrs.cast::<super::abi::CTransformPreaggCorrs>()).complete;
        crate::pg_result(index, || {
            sift_rs_preagg_build_gran_runs(SiftRsPreaggBuildGranRunsArgs {
                sources: opt_slice((*lin).sources.cast(), ns as usize),
                gmap: opt_slice(gmap.cast(), ng as usize),
                ng,
                gran_att_bloom: (*lin).gran_att_bloom,
                folded_flags,
                nfolded,
                has_lookup,
                has_corrs_complete: corrs_complete,
                relevant_fold,
                spec_att_bloom: att_bloom,
                write_ceiling: sift_format_write_ceiling,
                find_rec: super::merge_relink::run_find_rec_try,
                dv_align: super::merge_relink::run_dv_align_try,
                lookup_slot: super::merge_relink::run_lookup_slot_try,
                cd_folded: super::merge_relink::run_cd_folded_try,
                dict_remap: super::merge_relink::run_dict_remap_try,
                cb_ctx: (&raw mut cb).cast(),
                runs_out: planned,
                runs_cap: ng,
                nruns_out: &mut nruns,
                any_rewrite_out: &mut any_rw,
            })
        });
        for i in 0..(nruns.max(0) as usize) {
            let pl = &*planned.add(i);
            let dst = &mut *runs.add(i);
            ptr::write_bytes(dst, 0, 1);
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
        nruns
    }
}
pub unsafe fn sift_merge_emit_carried_run(
    base_rel: *mut c_void,
    base_part: *const sift_pg_col::host::types::CSiftPart,
    desc: *const SiftPartDesc,
    dir: &mut *const CSiftGranuleDesc,
    run: *const CMergeGranRun,
    build: *mut SiftDerivedBuildPrefix,
) {
    unsafe {
        let mut r = (*run).rec;
        let rlen = record_granule_span(&r);
        if (*run).src_gran != r.granule || (*run).span != rlen {
            if (*dir).is_null() {
                *dir = sift_part_granule_dir(base_rel.cast(), base_part);
            }
            let mut rows = 0u64;
            for k in 0..(*run).span {
                rows += u64::from((*(*dir).add(((*run).out_gran + k) as usize)).nrows);
            }
            r.part.nrows = rows;
            let _ = record_range_slice(&mut r, (*run).src_gran, (*run).span, false);
            r.link.flags |= SIFT_DERIVED_BATCH_DV;
        }
        r.link.src_gen = (*desc).part_gen;
        r.link.src_dv_gen = 0;
        r.link.src_ndead = 0;
        r.link.flags &= !SIFT_DERIVED_RETAINED;
        r.granule = (*run).out_gran;
        if !(*build).lookup_view.is_null() {
            let lv = &*(*build).lookup_view.cast::<CDerivedListBuildView>();
            ptr::copy_nonoverlapping(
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
    spec: *const c_void,
    desc: *const SiftPartDesc,
    lin: &CSiftCompactLineageView,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    unsafe {
        let cspec = spec.cast::<super::abi::CPreaggIndexSpec>();
        let has_lookup = !(*cspec).lookup.decl.is_null();
        let (att_bloom, dict_leaves) = ((*cspec).att_bloom, (*cspec).dict_leaves);
        let ng = (*desc).ngranules;
        if previous.is_null()
            || (*previous).n == 0
            || has_lookup
            || att_bloom == 0
            || (*lin).grans.is_null()
            || (*lin).gran_att_bloom.is_null()
            || ng == 0
            || (*lin).hdr.ngranules != ng
            || (*lin).hdr.out_nrows != (*desc).nrows
        {
            return false;
        }
        let (mut col_lin_ok, mut si) = (false, 0u32);
        pg_global::result(|| {
            sift_rs_preagg_validate_col_lineage_grans(
                opt_slice((*lin).grans.cast(), ng as usize),
                opt_slice((*lin).gran_att_bloom, ng as usize),
                ng,
                (*lin).hdr.nsources,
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
        let max_cap = (PG_MAX_ALLOC_SIZE / size_of::<SiftDerivedRecord>()) as i32;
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
                let mut leaf = -1;
                loop {
                    leaf = bms_next_member(dict_leaves.cast(), leaf);
                    if leaf < 0 {
                        break;
                    }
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
            r.link.src_gen = (*desc).part_gen;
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
        if ncarried == 0 || covered != ng || total_rows != (*desc).nrows {
            sift_pg_base::guard::free_opt(carried);
            return false;
        }
        for i in 0..(ncarried as usize) {
            sift_derived_append_carried(build.cast(), carried.add(i));
        }
        sift_host_free(carried);
        sift_derived_progress_carried(build, (*desc).nrows);
        true
    }
}
/* ---- 2. Merge lookup helpers replacing col/f2/preagg/merge_lookup.c ---- */
pub unsafe fn sift_merge_lookup_plan_begin(
    p: &mut CMergeLookupPlan,
    index: *mut sift_abi::HostRel,
    spec: *const c_void,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
) {
    unsafe {
        ptr::write_bytes(p, 0, 1);
        (*p).index = index;
        (*p).spec = spec;
        (*p).previous = previous;
        (*p).build = build;
        (*p).cx = sift_mem_allocset_create(
            sift_f2c_current_mem_ctx(),
            c"sift merge lookup plan".as_ptr(),
        )
        .cast();
    }
}
pub unsafe fn sift_merge_lookup_plan_end(p: *mut CMergeLookupPlan) {
    if p.is_null() {
        return;
    }
    unsafe {
        if !(*p).dlp.is_null() {
            sift_derived_list_close((*p).dlp);
        }
        if !(*p).cx.is_null() {
            MemoryContextDelete((*p).cx);
        }
        ptr::write_bytes(p, 0, 1);
    }
}
pub unsafe fn sift_merge_lookup_check_slot(
    p: *mut CMergeLookupPlan,
    r: *const SiftDerivedRecord,
    pslot: u32,
) -> c_int {
    unsafe {
        let view = (*(*p).build).lookup_view.cast::<CDerivedListBuildView>();
        if view.is_null() || (*view).snapshot.is_null() || r.is_null() || (*r).link.derived_gen == 0
        {
            return SIFT_MLU_UNUSABLE;
        }
        let same_payload = (*p).valid
            && (*p).rec.link.derived_gen == (*r).link.derived_gen
            && (*p).rec.part.header_blk == (*r).part.header_blk;
        if !same_payload {
            if !(*p).dlp.is_null() {
                sift_derived_list_close((*p).dlp);
                (*p).dlp = ptr::null_mut();
            }
            MemoryContextReset((*p).cx);
            let old = MemoryContextSwitchTo((*p).cx);
            (*p).sp = sift_part_open_desc((*p).index, &(*r).part, SIFT_DERIVED_PART_ID);
            (*p).dlp = sift_derived_list_open((*p).index, (*p).sp);
            (*p).view_ok = false;
            (*p).stamps_current = false;
            if !(*p).dlp.is_null() && !(*(*p).dlp).preagg.is_null() {
                let prev = &*(*p).previous;
                if prev.lookup_certified {
                    (*(&raw mut (*(*p).dlp).hdr).cast::<CDerivedListHdr>()).entity_stamp_lineage =
                        prev.certified_lookup[0].lineage;
                    (*(&raw mut (*(*p).dlp).hdr).cast::<CDerivedListHdr>()).entity_stamp_xmin =
                        prev.certified_lookup[0].xmin;
                    (*(&raw mut (*(*p).dlp).hdr).cast::<CDerivedListHdr>()).lookup_stamp_lineage =
                        prev.certified_lookup[1].lineage;
                    (*(&raw mut (*(*p).dlp).hdr).cast::<CDerivedListHdr>()).lookup_stamp_xmin =
                        prev.certified_lookup[1].xmin;
                } else if ((*r).link.flags & ((1u32 << 4) | (1u32 << 9))) != 0 {
                    (*(&raw mut (*(*p).dlp).hdr).cast::<CDerivedListHdr>()).entity_stamp_lineage =
                        (*r).lookup_stamp[0].lineage;
                    (*(&raw mut (*(*p).dlp).hdr).cast::<CDerivedListHdr>()).entity_stamp_xmin =
                        (*r).lookup_stamp[0].xmin;
                    (*(&raw mut (*(*p).dlp).hdr).cast::<CDerivedListHdr>()).lookup_stamp_lineage =
                        (*r).lookup_stamp[1].lineage;
                    (*(&raw mut (*(*p).dlp).hdr).cast::<CDerivedListHdr>()).lookup_stamp_xmin =
                        (*r).lookup_stamp[1].xmin;
                }
                (*p).view_ok = sift_derived_list_matches_view((*p).dlp, view);
                if (*p).view_ok {
                    (*p).stamps_current =
                        sift_derived_list_stamps_current(prev.verdict, (*p).dlp, (*view).snapshot);
                }
            }
            MemoryContextSwitchTo(old);
            (*p).rec = *r;
            (*p).valid = true;
        }
        if !(*p).view_ok
            || (*p).dlp.is_null()
            || (*(*p).dlp).preagg.is_null()
            || pslot
                >= (*(*(*p).dlp).preagg.cast::<crate::shared::CPreaggPart>())
                    .hdr
                    .ngranules
        {
            return SIFT_MLU_UNUSABLE;
        }
        if (*p).stamps_current || !sift_derived_list_granule_dependent((*p).dlp, pslot) {
            return SIFT_MLU_CLEAN;
        }
        let cspec = (*p).spec.cast::<super::abi::CPreaggIndexSpec>();
        let cache = sift_derived_list_view_cache(
            (&(*cspec).lookup as *const super::abi::CListLookupSource).cast(),
            (*cspec).plan.ncols,
            view,
        );
        if cache.is_null() {
            return SIFT_MLU_UNUSABLE;
        }
        let mut route_changed = false;
        let unchanged = sift_derived_list_refs_match((*p).dlp, pslot, cache, &mut route_changed);
        let scratch = *cache.byte_add(72).cast::<*mut c_void>();
        MemoryContextReset(scratch.cast());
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
        let ns = (*lin).hdr.nsources;
        if ng == 0 {
            return ptr::null_mut();
        }
        if ((*lin).hdr.flags & SIFT_CLNG_GRANULE_MAP) != 0 {
            if (*lin).hdr.ngranules != ng || (*lin).grans.is_null() {
                return ptr::null_mut();
            }
            for g in 0..ng {
                let gr = &*(*lin).grans.add(g as usize);
                if (gr.flags & SIFT_CLNG_GRAN_EXACT) != 0 && gr.src_idx >= ns {
                    return ptr::null_mut();
                }
            }
            return (*lin).grans.cast_mut();
        }
        if ((*lin).hdr.flags & SIFT_CLNG_GRANULE_CONCAT as u32) == 0 {
            return ptr::null_mut();
        }
        let sng = host_alloc_bytes((ns.max(1) as usize) * size_of::<u32>(), false).cast::<u32>();
        for i in 0..ns {
            let src = &*(*lin).sources.add(i as usize);
            let mut sg = src.ngranules;
            if sg == 0 {
                let mut pos = sift_derived_lower(previous, src.src_gen);
                let mut tmp = SiftDerivedRecord::default();
                while sift_derived_next_record(previous, src.src_gen, &mut pos, &mut tmp) {
                    sg += record_granule_span(&tmp);
                }
            }
            *sng.add(i as usize) = sg;
        }
        let gmap = host_alloc_bytes((ng as usize) * size_of::<CSiftCompactLineageGran>(), false)
            .cast::<CSiftCompactLineageGran>();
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
        sift_spool_read(runs, header.as_mut_ptr().cast(), size_of::<[u64; 3]>());
        *rows = header[0];
        let mut sec = [CSecInput::default(); 2];
        sec[0].tag = sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16;
        sec[1].tag = sift_f2_wire::tags::SiftSectionTag::SecDicts as u16;
        let nsec = if header[2] != 0 { 2usize } else { 1usize };
        for i in 0..nsec {
            let slen = header[i + 1];
            let data = host_alloc_bytes(slen as usize, false);
            sec[i].len = slen;
            sift_spool_read(runs, data.cast(), slen as usize);
            sec[i].data = data.cast();
        }
        let mut pin = CPartIn::default();
        pin.part_id = SIFT_DERIVED_PART_ID;
        pin.level = 1;
        pin.ncols = ncols as u16;
        pin.nrows = header[0];
        pin.ngranules = 1;
        pin.sections = sec.as_ptr();
        pin.nsections = nsec as i32;
        pin.inline_extent_cap = -1;
        let mut desc = <SiftPartDesc as FromZeros>::new_zeroed();
        sift_part_in_memory(index, &pin, &mut desc)
    }
}
pub unsafe fn sift_merge_lookup_headers_match(
    a: *const SiftDerivedListPart,
    b: *const SiftDerivedListPart,
) -> bool {
    unsafe {
        let ha: &CDerivedListHdr = &*(&raw const (*a).hdr).cast::<CDerivedListHdr>();
        let hb: &CDerivedListHdr = &*(&raw const (*b).hdr).cast::<CDerivedListHdr>();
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
        let (aw, bw) = ((*a).where_str, (*b).where_str);
        if aw.is_null() != bw.is_null() {
            return false;
        }
        if !aw.is_null() {
            let sa = core::ffi::CStr::from_ptr(aw).to_bytes();
            let sb = core::ffi::CStr::from_ptr(bw).to_bytes();
            if sa != sb {
                return false;
            }
        }
        true
    }
}
