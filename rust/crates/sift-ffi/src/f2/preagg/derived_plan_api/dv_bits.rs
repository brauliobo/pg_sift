//! Compact-lineage checking and preagg DV/col-delta dirty-bit diffing (`dirty_plan.c`).

#[inline]
unsafe fn sift_compact_lineage_read_desc(
    rel: *mut c_void,
    desc: *const crate::f2_derived_compact_ffi::SiftPartDesc,
    part_id: u32,
    previous: *const SiftDerivedLedger,
    out: *mut CSiftCompactLineageView,
) -> bool {
    unsafe {
        crate::f2d_storage_ffi::compact_core_ffi::xform_lineage_api::sift_compact_lineage_read_desc(
            rel,
            desc.cast(),
            part_id,
            previous.cast(),
            out.cast(),
        )
    }
}
#[inline]
unsafe fn sift_part_open_desc(
    rel: *mut c_void,
    desc: *const crate::f2_derived_compact_ffi::SiftPartDesc,
    part_id: u32,
) -> *mut c_void {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(rel, desc.cast(), part_id) }
}
#[inline]
unsafe fn sift_dv_read(
    rel: *mut c_void,
    desc: *const crate::f2_derived_compact_ffi::SiftPartDesc,
    part_id: u32,
    grows: *const u16,
) -> *const c_void {
    unsafe {
        (crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_read(rel, desc.cast(), part_id, grows))
            .cast()
    }
}
use crate::f2::preagg::derived_host_ops::{
    sift_host_derived_dv_dicts_match, sift_host_derived_dv_dicts_need_dpart,
    sift_host_derived_dv_diff_prep, sift_host_derived_dv_gran_ndead,
    sift_host_derived_dv_open_cd_part, sift_host_derived_dv_open_packed,
    sift_host_derived_dv_pred_end, sift_host_derived_dv_pred_excluded,
};
use core::ffi::c_void;
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_granule_equal;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};

use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::r3_f2_pc_ffi::compact_lineage::CSiftCompactLineageView;

use super::super::api::cd_stamp::sift_preagg_cd_dirty_granules;
use super::super::derived_abi::{SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart};
use super::super::derived_ledger_api::{
    record_granule_span, record_slice_offset, sift_derived_get, sift_derived_lower,
    sift_derived_next_record, sift_derived_record,
};
use super::super::lookup_route::{SiftPlanBudget, sift_plan_budget_charge};
use super::{
    MemoryContextDelete, MemoryContextSwitchTo, sift_f2c_current_mem_ctx,
    sift_host_derived_base_rel, sift_mem_allocset_create,
};

#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_BATCH_DV;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_GRANULE_PAYLOAD;
use crate::f2::preagg::common::SIFT_CLNG_GRAN_EXACT;
use crate::f2::preagg::common::SIFT_CLNG_GRANULE_CONCAT;
use crate::f2::preagg::common::SIFT_CLNG_GRANULE_MAP;
use crate::f2::preagg::common::SIFT_DERIVED_BASE_DICT_REF;
use crate::f2::preagg::common::SIFT_DERIVED_UNSETTLED_DV;
use crate::f2::preagg::common::SIFT_DREBUILD_COL_DELTA;
use crate::f2::preagg::common::SIFT_DREBUILD_DICT_OR_META;
use crate::f2::preagg::common::SIFT_DREBUILD_DV;
use crate::f2::preagg::common::SIFT_DREBUILD_UNSETTLED_DV;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CDvCacheEntry {
    derived_gen: u64,
    dpart: *mut c_void,
    dicts_checked: bool,
    dicts_ok: bool,
    dv_loaded: bool,
    _pad: [u8; 5],
    dv: *const c_void,
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_part_granule_dir(rel: *mut c_void, part: *mut c_void) -> *const CSiftGranuleDesc {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_part_granule_dir(rel, part) }.cast()
}

#[inline]
unsafe fn mark_bit(bits: *mut u64, g: u32) {
    // SAFETY: caller ensures `g` is within allocated `bits`.
    unsafe { *bits.add((g / 64) as usize) |= 1u64 << (g % 64) };
}

#[inline]
unsafe fn test_bit(bits: *const u64, g: u32) -> bool {
    // SAFETY: caller ensures `g` is within allocated `bits`.
    unsafe { (*bits.add((g / 64) as usize) & (1u64 << (g % 64))) != 0 }
}

#[inline]
unsafe fn mark_range_bits(bits: *mut u64, start: u32, count: u32) {
    for g in start..(start + count) {
        // SAFETY: `bits` covers `start + count` bits.
        unsafe { mark_bit(bits, g) };
    }
}

/// Checks whether a newly compacted part can reuse prior derived records via compact lineage.
///
/// # Safety
/// All pointers must be valid.
pub(super) unsafe fn check_part_lineage(
    base: *const c_void,
    s: *const SiftDerivedSourcePart,
    previous: *const SiftDerivedLedger,
    by_granule: bool,
    att_bloom: u64,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG allocations / I/O.
    unsafe {
        if previous.is_null()
            || (*previous).n == 0
            || (*s).patched
            || (*s).part.dv_blk != INVALID_BLOCK_NUMBER
            || (*s).part.ndead != 0
            || (*s).part.col_delta_nblocks != 0
        {
            return false;
        }
        let base_rel = sift_host_derived_base_rel(base);
        let old = sift_f2c_current_mem_ctx().cast::<c_void>();
        let tmp = sift_mem_allocset_create(old, c"sift derived plan lineage".as_ptr());
        MemoryContextSwitchTo(tmp);
        let mut lin = MaybeUninit::<CSiftCompactLineageView>::zeroed();
        let mut has = sift_compact_lineage_read_desc(
            base_rel,
            &(*s).part,
            (*s).part_id,
            previous,
            lin.as_mut_ptr(),
        );
        if has {
            let lv = lin.assume_init_ref();
            if lv.hdr.out_nrows != (*s).part.nrows {
                has = false;
            } else if by_granule
                && (lv.hdr.flags & (SIFT_CLNG_GRANULE_MAP | SIFT_CLNG_GRANULE_CONCAT)) != 0
            {
                let mut any_present = false;
                for k in 0..lv.hdr.nsources {
                    if !has {
                        break;
                    }
                    let src_gen = (*lv.sources.add(k as usize)).src_gen;
                    let sr = sift_derived_record(previous, src_gen);
                    if sr.is_null() {
                        continue;
                    }
                    if ((*sr).link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0 {
                        has = false;
                    } else {
                        any_present = true;
                    }
                }
                has = has && any_present;
            } else if !lv.grans.is_null()
                && !lv.gran_att_bloom.is_null()
                && att_bloom != 0
                && lv.hdr.ngranules == (*s).part.ngranules
                && (*s).part.ngranules > 0
            {
                let si = (*lv.grans).src_idx;
                let sr = if si < lv.hdr.nsources {
                    sift_derived_record(previous, (*lv.sources.add(si as usize)).src_gen)
                } else {
                    ptr::null()
                };
                has = !sr.is_null() && ((*sr).link.flags & SIFT_DERIVED_UNSETTLED_DV) == 0;
                for g in 0..(*s).part.ngranules {
                    if !has {
                        break;
                    }
                    let gr = &*lv.grans.add(g as usize);
                    if (gr.flags & SIFT_CLNG_GRAN_EXACT) == 0
                        || gr.src_idx != si
                        || gr.src_granule != g
                        || (*lv.gran_att_bloom.add(g as usize) & att_bloom) != 0
                    {
                        has = false;
                    }
                }
            } else {
                for k in 0..lv.hdr.nsources {
                    if !has {
                        break;
                    }
                    let sr = sift_derived_record(previous, (*lv.sources.add(k as usize)).src_gen);
                    if sr.is_null() || ((*sr).link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0 {
                        has = false;
                    }
                }
            }
        }
        MemoryContextSwitchTo(old);
        MemoryContextDelete(tmp);
        has
    }
}

unsafe fn dv_cache_get(
    cache: *mut *mut CDvCacheEntry,
    len: *mut usize,
    cap: *mut usize,
    index: *mut c_void,
    r: *const SiftDerivedRecord,
) -> *mut CDvCacheEntry {
    // SAFETY: PG-allocated growable array in temp memory context; zero Rust `Drop`.
    unsafe {
        let dgen = (*r).link.derived_gen;
        let cur_len = *len;
        for i in 0..cur_len {
            let e = (*cache).add(i);
            if (*e).derived_gen == dgen {
                return e;
            }
        }
        if cur_len == *cap {
            let ncap = (*cap * 2).max(16);
            let nbuf =
                host_alloc_bytes(ncap * size_of::<CDvCacheEntry>(), false).cast::<CDvCacheEntry>();
            if cur_len > 0 {
                ptr::copy_nonoverlapping(*cache, nbuf, cur_len);
            }
            *cache = nbuf;
            *cap = ncap;
        }
        let e = (*cache).add(cur_len);
        *e = CDvCacheEntry {
            derived_gen: dgen,
            dpart: sift_part_open_desc(index, &(*r).part, 0),
            dicts_checked: false,
            dicts_ok: false,
            dv_loaded: false,
            _pad: [0; 5],
            dv: ptr::null(),
        };
        *len = cur_len + 1;
        e
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn diff_dv_inner(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    spec: *const c_void,
    source: *const SiftDerivedSourcePart,
    previous: *const SiftDerivedLedger,
    bpart: *mut c_void,
    dir: *const CSiftGranuleDesc,
    ng: u32,
    by_granule: bool,
    dirty_bits: *mut u64,
    reasons: *mut u16,
) {
    // SAFETY: runs inside temp PG MemoryContext; zero live `Drop` locals.
    unsafe {
        let desc = &(*source).part;
        let has_dv = desc.dv_blk != INVALID_BLOCK_NUMBER;
        let unsettled = has_dv && (desc.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) == 0;
        let mut remap: *const c_void = ptr::null();
        let mut dicts: *const c_void = ptr::null();
        let mut local: *const c_void = ptr::null();
        let mut has_pred = false;
        let mut bpart_ng = 0u32;
        let mut bpart_nrows = 0u64;
        sift_host_derived_dv_diff_prep(
            base,
            bpart,
            spec,
            &mut remap,
            &mut dicts,
            &mut local,
            &mut has_pred,
            &mut bpart_ng,
            &mut bpart_nrows,
        );
        let cur_dv = if has_dv && !unsettled {
            let grows =
                host_alloc_bytes((ng.max(1) as usize) * size_of::<u16>(), false).cast::<u16>();
            for g in 0..ng {
                *grows.add(g as usize) = (*dir.add(g as usize)).nrows;
            }
            sift_dv_read(
                sift_host_derived_base_rel(base),
                desc,
                (*source).part_id,
                grows,
            )
        } else {
            ptr::null()
        };
        let mut cache: *mut CDvCacheEntry = ptr::null_mut();
        let mut cache_len = 0usize;
        let mut cache_cap = 0usize;
        let mut pos = sift_derived_lower(previous, desc.part_gen);
        let mut r = MaybeUninit::<SiftDerivedRecord>::zeroed().assume_init();
        let mut prior_dv: *const c_void = ptr::null();
        if pos < (*previous).n {
            let first = sift_derived_get(previous, pos, &mut r);
            if (*first).link.src_gen == desc.part_gen
                && (*first).link.derived_gen != 0
                && ((*first).link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_BATCH_DV))
                    == 0
                && (*first).link.src_ndead > 0
                && ((*first).link.flags & SIFT_DERIVED_UNSETTLED_DV) == 0
            {
                if by_granule {
                    let ce = dv_cache_get(&mut cache, &mut cache_len, &mut cache_cap, index, first);
                    prior_dv = sift_host_derived_dv_open_packed(
                        index,
                        first,
                        (*ce).dpart,
                        false,
                        bpart_ng,
                        bpart_nrows,
                        dir,
                        0,
                    );
                } else {
                    prior_dv = sift_host_derived_dv_open_cd_part(index, first, dir, ng);
                }
            }
        }
        let mut pred_state: *mut c_void = ptr::null_mut();
        let mut covered = 0u32;
        while sift_derived_next_record(previous, desc.part_gen, &mut pos, &mut r) {
            let start = if by_granule { r.granule } else { 0 };
            let span = if by_granule {
                record_granule_span(&r)
            } else {
                ng
            };
            let stop = (start + span).min(ng);
            let batch_dv = (r.link.flags & SIFT_DERIVED_BATCH_DV) != 0;
            let mut ce: *mut CDvCacheEntry = ptr::null_mut();
            if start > covered {
                mark_range_bits(dirty_bits, covered, start - covered);
                *reasons |= SIFT_DREBUILD_DICT_OR_META;
            }
            if r.link.derived_gen == 0 || (r.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0 {
                mark_range_bits(dirty_bits, start, stop - start);
                *reasons |= SIFT_DREBUILD_DICT_OR_META;
                covered = stop;
                if !by_granule {
                    break;
                }
                continue;
            }
            let dicts_ok = if (r.link.flags & SIFT_DERIVED_BASE_DICT_REF) != 0 {
                local.is_null()
            } else if !sift_host_derived_dv_dicts_need_dpart(&r, spec, local) {
                true
            } else {
                ce = dv_cache_get(&mut cache, &mut cache_len, &mut cache_cap, index, &r);
                if !(*ce).dicts_checked {
                    (*ce).dicts_ok = sift_host_derived_dv_dicts_match(
                        index,
                        &r,
                        (*ce).dpart,
                        spec,
                        local,
                        dicts,
                    );
                    (*ce).dicts_checked = true;
                }
                (*ce).dicts_ok
            };
            if !dicts_ok {
                mark_range_bits(dirty_bits, start, stop - start);
                *reasons |= SIFT_DREBUILD_DICT_OR_META;
                covered = stop;
                if !by_granule {
                    break;
                }
                continue;
            }
            let desc_dv_gen = if has_dv { desc.dv_gen } else { 0 };
            if batch_dv
                && !unsettled
                && (r.link.flags & SIFT_DERIVED_UNSETTLED_DV) == 0
                && r.link.src_dv_gen == desc_dv_gen
                && u64::from(r.link.src_ndead) == desc.ndead
            {
                covered = stop;
                if !by_granule {
                    break;
                }
                continue;
            }
            if batch_dv
                && !unsettled
                && (r.link.flags & SIFT_DERIVED_UNSETTLED_DV) == 0
                && r.link.src_dv_gen <= desc_dv_gen
                && r.part.ndead > 0
            {
                let mut cur_slice_ndead = 0u64;
                for g in start..stop {
                    if !cur_dv.is_null() {
                        cur_slice_ndead += u64::from(sift_host_derived_dv_gran_ndead(cur_dv, g));
                    }
                }
                if cur_slice_ndead == r.part.ndead {
                    covered = stop;
                    if !by_granule {
                        break;
                    }
                    continue;
                }
                if stop - start == 1 && !has_pred {
                    mark_bit(dirty_bits, start);
                    *reasons |= SIFT_DREBUILD_DV;
                    covered = stop;
                    if !by_granule {
                        break;
                    }
                    continue;
                }
            }
            let reuse_dv = if !batch_dv {
                prior_dv
            } else if r.link.src_ndead == 0 || (r.link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0 {
                ptr::null()
            } else {
                if ce.is_null() {
                    ce = dv_cache_get(&mut cache, &mut cache_len, &mut cache_cap, index, &r);
                }
                if !(*ce).dv_loaded {
                    let base_gran = r.granule - record_slice_offset(&r);
                    (*ce).dv = sift_host_derived_dv_open_packed(
                        index,
                        &r,
                        (*ce).dpart,
                        true,
                        0,
                        0,
                        dir,
                        base_gran,
                    );
                    (*ce).dv_loaded = true;
                }
                (*ce).dv
            };
            let base_gran = r.granule - record_slice_offset(&r);
            for g in start..stop {
                let pslot = g - base_gran;
                let mut dv_clean = true;
                if !batch_dv
                    && !reuse_dv.is_null()
                    && sift_host_derived_dv_gran_ndead(reuse_dv, g) > 0
                {
                    dv_clean = false;
                } else if !sift_dv_granule_equal(
                    reuse_dv.cast(),
                    if batch_dv { pslot } else { g },
                    cur_dv.cast(),
                    g,
                ) {
                    dv_clean = false;
                    if !unsettled && has_pred && !cur_dv.is_null() && !heap.is_null() {
                        dv_clean = sift_host_derived_dv_pred_excluded(
                            heap,
                            base,
                            bpart,
                            remap,
                            spec,
                            &mut pred_state,
                            dir.add(g as usize),
                            g,
                            reuse_dv,
                            if batch_dv { pslot } else { g },
                            cur_dv,
                        );
                    }
                }
                if !dv_clean {
                    mark_bit(dirty_bits, g);
                    *reasons |= if unsettled {
                        SIFT_DREBUILD_UNSETTLED_DV
                    } else {
                        SIFT_DREBUILD_DV
                    };
                }
            }
            covered = stop;
            if !by_granule {
                break;
            }
        }
        if !pred_state.is_null() {
            sift_host_derived_dv_pred_end(pred_state);
        }
        if covered < ng {
            mark_range_bits(dirty_bits, covered, ng - covered);
            *reasons |= SIFT_DREBUILD_DICT_OR_META;
        }
    }
}

/// Evaluates DV and col-delta dirty bits and tallies dirty granules/rows/bytes (`dirty_plan.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn diff_preagg_dv_bits(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    preagg: *const c_void,
    source: *const SiftDerivedSourcePart,
    previous: *const SiftDerivedLedger,
    plan: *const c_void,
    ng: u32,
    g_start: u32,
    by_granule: bool,
    base_current: bool,
    has_batch_cd: bool,
    dirty_bits: *mut u64,
    reasons: *mut u16,
    dg_out: *mut u32,
    cand_rows_out: *mut u64,
    cand_bytes_out: *mut u64,
    budget: *mut SiftPlanBudget,
) {
    // SAFETY: runs inside caller's temporary PG memory context; zero live `Drop` locals.
    unsafe {
        let base_rel = sift_host_derived_base_rel(base);
        let bpart = sift_part_open_desc(base_rel, &(*source).part, (*source).part_id);
        let dir = sift_part_granule_dir(base_rel, bpart);
        let _ = sift_plan_budget_charge(
            budget,
            u64::from(ng) * (size_of::<CSiftGranuleDesc>() as u64) + (BLCKSZ as u64),
        );
        if !base_current {
            diff_dv_inner(
                heap, index, base, preagg, source, previous, bpart, dir, ng, by_granule,
                dirty_bits, reasons,
            );
            if (*source).patched || has_batch_cd {
                if sift_preagg_cd_dirty_granules(
                    index, base, preagg, plan, previous, source, dirty_bits,
                ) > 0
                {
                    *reasons |= SIFT_DREBUILD_COL_DELTA;
                }
            }
        }
        let mut dg = 0u32;
        let mut cand_rows = 0u64;
        let mut cand_bytes = 0u64;
        for g in g_start..ng {
            if test_bit(dirty_bits, g) {
                dg += 1;
                let gd = &*dir.add(g as usize);
                cand_rows += u64::from(gd.nrows);
                cand_bytes += u64::from(gd.data_len);
            }
        }
        *dg_out = dg;
        *cand_rows_out = cand_rows;
        *cand_bytes_out = cand_bytes;
    }
}
