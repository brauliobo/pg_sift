//! Direct Rust orchestration replacing `src/col/f2/preagg/{merge_runs.c, merge_lookup.c}`.

use crate::f2::preagg::pdl_pg::preagg_core::sift_host_preagg_repalloc;

use crate::f2::preagg::api::am_bridge::sift_f2c_current_mem_ctx;
use crate::f2::preagg::api::merge_exec::sift_compact_lineage_dict_map;
use crate::f2::storage::lookup::impact::sift_derived_list_stamps_current;

use crate::f2::preagg::api::am_bridge::sift_part_open_desc;
use crate::f2::preagg::api::delta_merge::sift_part_in_memory;
use crate::f2::preagg::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2::preagg::lookup_host_rs::sift_derived_list_view_cache;
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use crate::f2::preagg::common::{
    SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_PART_PARTIALS,
};
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;

use crate::c_host::sift_host_free;
use crate::f2::storage::abi::SiftPartDesc;
use crate::f2::storage::common::{host_alloc_bytes, pg_rs_call};
use crate::f2::storage::compact::lineage::{CSiftCompactLineageGran, CSiftCompactLineageView};
use crate::f2::storage::granule::part::write_abi::{CPartIn, CSecInput};
use crate::f2::storage::lookup::route::CDerivedListBuildView;

use super::super::derived_abi::{SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord};
use super::super::derived_budget::sift_derived_progress_carried;
use super::super::derived_ledger_api::{
    record_granule_span, record_is_slice, record_range_slice, sift_derived_append_carried,
    sift_derived_lower, sift_derived_next_record, sift_derived_record,
};
use super::super::lookup_deps::SiftDerivedListPart;
use super::super::lookup_read_api::{
    sift_derived_list_close, sift_derived_list_granule_dependent, sift_derived_list_matches_view,
    sift_derived_list_open, sift_derived_list_refs_match,
};
use super::super::merge::{
    SiftCompactLineageSrcC, SiftPlannedGranRunC, sift_rs_preagg_build_gran_runs,
};
use super::super::ops::{
    SiftCompactLineageGranC, sift_rs_preagg_merge_gran_dv_clean,
    sift_rs_preagg_validate_col_lineage_grans,
};
#[cfg(feature = "testing")]
use super::super::sift_preagg_refresh_stats;
use super::super::spec::sift_rs_preagg_build_concat_gmap;
use super::cd_stamp::{sift_preagg_cd_folded_matches, sift_preagg_dv_source_aligned};
use crate::f2::storage::lookup::raw_map::CDerivedListHdr;

use crate::f2::consts::SIFT_DERIVED_BATCH_DV;
use crate::f2::preagg::common::{
    SIFT_CLNG_GRAN_EXACT, SIFT_CLNG_GRANULE_CONCAT, SIFT_CLNG_GRANULE_MAP,
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_PART_ID,
    SIFT_DERIVED_RETAINED, SIFT_DERIVED_SRC_PATCHED, SIFT_DERIVED_UNSETTLED_DV, SIFT_MLU_CLEAN,
    SIFT_MLU_DIRTY, SIFT_MLU_ROUTE_ONLY, SIFT_MLU_UNUSABLE,
};

/// C-ABI mirror of `SiftMergeLookupPlan` (`src/col/f2/preagg/merge_lookup.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMergeLookupPlan {
    pub index: *mut c_void,
    pub spec: *const c_void,
    pub previous: *const SiftDerivedLedger,
    pub build: *mut SiftDerivedBuildPrefix,
    pub cx: *mut c_void,
    pub rec: SiftDerivedRecord,
    pub sp: *mut c_void,
    pub dlp: *mut SiftDerivedListPart,
    pub valid: bool,
    pub view_ok: bool,
    pub stamps_current: bool,
    pub _pad0: [u8; 5],
}

/// Rust-local merge granule run state (matches `merge_runs.rs` run-planner output).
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
    pub index: *mut c_void,
    pub spec: *const c_void,
    pub lin: *const CSiftCompactLineageView,
    pub folded_gs: *const c_void,
    pub relevant_fold: bool,
    pub previous: *const SiftDerivedLedger,
    pub lplan: *mut CMergeLookupPlan,
}

unsafe extern "C" {
    static sift_format_write_ceiling: c_int;

}

use crate::f2::preagg::api::build_cd::sift_part_granule_dir;
use crate::f2::preagg::common::{MemoryContextDelete, MemoryContextReset, bms_next_member};

use crate::f2::storage::compact::exec_core::pg_leaves::sift_mem_allocset_create;

use crate::sys::runtime::spool::sift_spool_read;

/* ---- 1. Merge runs replacing col/f2/preagg/merge_runs.c ---- */

/// Checks if a granule's DV state is clean across compaction (`sift_merge_gran_dv_clean`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_merge_gran_dv_clean(
    r: *const SiftDerivedRecord,
    gmap: *const CSiftCompactLineageGran,
    out_gran: u32,
    folded_gs: *const c_void,
    src_gran_idx: u32,
) -> bool {
    // SAFETY: `r` and `gmap` are valid.
    unsafe {
        let gs = folded_gs.cast::<super::abi::CGranuleStateSec>();
        let count = if !gs.is_null() { (*gs).count } else { 0 };
        let has_folded = !gs.is_null() && src_gran_idx < count;
        let folded_flags = if has_folded {
            let ents = gs.cast::<u8>().add(16).cast::<super::abi::CGranuleState>();
            (*ents.add(src_gran_idx as usize)).flags
        } else {
            0
        };
        let mut clean = false;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_merge_gran_dv_clean(
                (*r).link.src_dv_gen,
                (*r).link.src_ndead,
                (*gmap.add(out_gran as usize)).flags,
                has_folded,
                folded_flags,
                &mut clean,
                eb,
            )
        });
        clean
    }
}

/// Checks both DV and CD cleanliness for one granule (`sift_merge_gran_clean`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_merge_gran_clean(
    index: *mut c_void,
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
    // SAFETY: delegates to `sift_merge_gran_dv_clean` and `sift_preagg_cd_folded_matches`.
    unsafe {
        (!dv_miss || sift_merge_gran_dv_clean(r, gmap, out_gran, folded_gs, src_base + src_gran))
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

/// Checks if any compaction lineage source is sliced in `previous` (`sift_merge_sources_sliced`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_merge_sources_sliced(
    lin: *const CSiftCompactLineageView,
    previous: *const SiftDerivedLedger,
) -> bool {
    // SAFETY: `lin` and `previous` are valid.
    unsafe {
        for i in 0..(*lin).hdr.nsources {
            let s = &*(*lin).sources.add(i as usize);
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

/// Plans contiguous relink/rewrite granule runs (`sift_merge_build_gran_runs`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_merge_build_gran_runs(
    index: *mut c_void,
    spec: *const c_void,
    lin: *const CSiftCompactLineageView,
    gmap: *const CSiftCompactLineageGran,
    ng: u32,
    ns: u32,
    folded_gs: *const c_void,
    relevant_fold: bool,
    corrs: *const c_void,
    previous: *const SiftDerivedLedger,
    lplan: *mut CMergeLookupPlan,
    runs: *mut CMergeGranRun,
    any_rewrite_out: *mut bool,
) -> c_int {
    // SAFETY: zero live `Drop` locals across PG calls.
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
            let ents = gs.cast::<u8>().add(16).cast::<super::abi::CGranuleState>();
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
        pg_rs_call(index, |eb| {
            sift_rs_preagg_build_gran_runs(
                (*lin).sources.cast(),
                ns,
                gmap.cast(),
                ng,
                (*lin).gran_att_bloom,
                folded_flags,
                nfolded,
                has_lookup,
                corrs_complete,
                relevant_fold,
                att_bloom,
                sift_format_write_ceiling,
                super::merge_relink::run_find_rec_try,
                super::merge_relink::run_dv_align_try,
                super::merge_relink::run_lookup_slot_try,
                super::merge_relink::run_cd_folded_try,
                super::merge_relink::run_dict_remap_try,
                (&raw mut cb).cast(),
                planned,
                ng,
                &mut nruns,
                &mut any_rw,
                eb,
            )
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
        if !folded_flags.is_null() {
            sift_host_free(folded_flags.cast());
        }
        sift_host_free(planned.cast());
        if nruns >= 0 {
            *any_rewrite_out = any_rw;
        }
        let _ = sift_preagg_dv_source_aligned;
        nruns
    }
}

/// Emits a carried relinked granule run (`sift_merge_emit_carried_run`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_merge_emit_carried_run(
    base_rel: *mut c_void,
    base_part: *const c_void,
    desc: *const SiftPartDesc,
    dir: *mut *const CSiftGranuleDesc,
    run: *const CMergeGranRun,
    build: *mut SiftDerivedBuildPrefix,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let mut r = (*run).rec;
        let rlen = record_granule_span(&r);
        if (*run).src_gran != r.granule || (*run).span != rlen {
            if (*dir).is_null() {
                *dir = sift_part_granule_dir(base_rel, base_part);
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

/// Attempts fast-path column-lineage carry when compaction touched only unindexed columns (`sift_merge_try_col_lineage_carry`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_merge_try_col_lineage_carry(
    spec: *const c_void,
    desc: *const SiftPartDesc,
    lin: *const CSiftCompactLineageView,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let cspec = spec.cast::<super::abi::CPreaggIndexSpec>();
        let has_lookup = !(*cspec).lookup.decl.is_null();
        let att_bloom = (*cspec).att_bloom;
        let dict_leaves = (*cspec).dict_leaves;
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
        let mut col_lin_ok = false;
        let mut si = 0u32;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_validate_col_lineage_grans(
                (*lin).grans.cast(),
                (*lin).gran_att_bloom,
                ng,
                (*lin).hdr.nsources,
                att_bloom,
                &mut col_lin_ok,
                &mut si,
                eb,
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
        let mut r = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
        let mut carried: *mut SiftDerivedRecord = ptr::null_mut();
        let mut ncarried: c_int = 0;
        let mut cap: c_int = 0;
        let mut covered = 0u32;
        let mut total_rows = 0u64;
        let max_cap = (PG_MAX_ALLOC_SIZE / size_of::<SiftDerivedRecord>()) as c_int;

        while sift_derived_next_record(previous, src_gen, &mut pos, &mut r) {
            if r.link.derived_gen == 0
                || (r.link.flags & bad_flags) != 0
                || r.link.src_dv_gen != 0
                || r.link.src_ndead != 0
            {
                if !carried.is_null() {
                    sift_host_free(carried.cast());
                }
                return false;
            }
            if (r.link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0 {
                let mut leaf = -1;
                loop {
                    leaf = bms_next_member(dict_leaves, leaf);
                    if leaf < 0 {
                        break;
                    }
                    let mut unmapped = false;
                    let mut ncodes = 0u32;
                    let cm = sift_compact_lineage_dict_map(
                        lin,
                        si,
                        leaf as u16,
                        &mut unmapped,
                        &mut ncodes,
                    );
                    if unmapped || !cm.is_null() {
                        if !carried.is_null() {
                            sift_host_free(carried.cast());
                        }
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
            if !carried.is_null() {
                sift_host_free(carried.cast());
            }
            return false;
        }
        for i in 0..(ncarried as usize) {
            sift_derived_append_carried(build.cast(), carried.add(i));
        }
        sift_host_free(carried.cast());
        sift_derived_progress_carried(build, (*desc).nrows);
        true
    }
}

/* ---- 2. Merge lookup helpers replacing col/f2/preagg/merge_lookup.c ---- */

/// Initializes `SiftMergeLookupPlan` (`sift_merge_lookup_plan_begin`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_merge_lookup_plan_begin(
    p: *mut CMergeLookupPlan,
    index: *mut c_void,
    spec: *const c_void,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        ptr::write_bytes(p, 0, 1);
        (*p).index = index;
        (*p).spec = spec;
        (*p).previous = previous;
        (*p).build = build;
        (*p).cx = sift_mem_allocset_create(
            sift_f2c_current_mem_ctx().cast(),
            c"sift merge lookup plan".as_ptr(),
        );
    }
}

/// Releases `SiftMergeLookupPlan` (`sift_merge_lookup_plan_end`).
///
/// # Safety
/// `p` may be null.
pub unsafe extern "C" fn sift_merge_lookup_plan_end(p: *mut CMergeLookupPlan) {
    if p.is_null() {
        return;
    }
    // SAFETY: `p` is non-null.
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

/// Checks lookup freshness for one physical slot (`sift_merge_lookup_check_slot`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_merge_lookup_check_slot(
    p: *mut CMergeLookupPlan,
    r: *const SiftDerivedRecord,
    pslot: u32,
) -> c_int {
    // SAFETY: zero live `Drop` locals across PG calls.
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
            (*p).dlp = sift_derived_list_open((*p).index, (*p).sp.cast());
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
                >= (*(*(*p).dlp)
                    .preagg
                    .cast::<crate::f2::storage::preagg::v2_wire::CPreaggPart>())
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
        let scratch = *cache.cast::<u8>().add(72).cast::<*mut c_void>();
        MemoryContextReset(scratch);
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

/// Builds or returns the granule lineage map for compaction (`sift_merge_lineage_gmap`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_merge_lineage_gmap(
    lin: *const CSiftCompactLineageView,
    previous: *const SiftDerivedLedger,
    ng: u32,
) -> *mut CSiftCompactLineageGran {
    // SAFETY: zero live `Drop` locals across PG calls.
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
                let mut tmp = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
                while sift_derived_next_record(previous, src.src_gen, &mut pos, &mut tmp) {
                    sg += record_granule_span(&tmp);
                }
            }
            *sng.add(i as usize) = sg;
        }
        let gmap = host_alloc_bytes((ng as usize) * size_of::<CSiftCompactLineageGran>(), false)
            .cast::<CSiftCompactLineageGran>();
        let mut ok = false;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_build_concat_gmap(
                sng,
                ns,
                ng,
                gmap.cast::<SiftCompactLineageGranC>(),
                &mut ok,
                eb,
            )
        });
        sift_host_free(sng.cast());
        if ok { gmap } else { ptr::null_mut() }
    }
}

/// Reads a spooled global-merge intermediate run into memory (`sift_preagg_read_run`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_preagg_read_run(
    index: *mut c_void,
    runs: *mut c_void,
    ncols: c_int,
    rows: *mut u64,
) -> *const c_void {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_STREAM_READ_RUN);
    // SAFETY: zero live `Drop` locals across PG calls.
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
        let mut pin = MaybeUninit::<CPartIn>::zeroed().assume_init();
        pin.part_id = SIFT_DERIVED_PART_ID;
        pin.level = 1;
        pin.ncols = ncols as u16;
        pin.nrows = header[0];
        pin.ngranules = 1;
        pin.sections = sec.as_ptr();
        pin.nsections = nsec as c_int;
        pin.inline_extent_cap = -1;
        let mut desc = MaybeUninit::<SiftPartDesc>::zeroed().assume_init();
        sift_part_in_memory(index, &pin, &mut desc)
    }
}

/// Checks if two derived-list part headers are structurally compatible (`sift_merge_lookup_headers_match`).
///
/// # Safety
/// `a` and `b` must be valid.
pub unsafe extern "C" fn sift_merge_lookup_headers_match(
    a: *const SiftDerivedListPart,
    b: *const SiftDerivedListPart,
) -> bool {
    // SAFETY: `a` and `b` are valid.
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
        let aw = (*a).where_str;
        let bw = (*b).where_str;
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
