use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::common::{sift_dv_read, sift_part_granule_dir, sift_part_open_desc};
#[inline]
unsafe fn sift_compact_lineage_read_desc(
    rel: *mut sift_abi::HostRel,
    desc: *const crate::shared::SiftPartDesc,
    part_id: u32,
    previous: *const SiftDerivedLedger,
    out: *mut CSiftCompactLineageView,
) -> bool {
    unsafe {
        crate::host::sift_compact_lineage_read_desc(rel, desc.cast(), part_id, previous.cast(), out)
    }
}
use super::super::api::cd_stamp::sift_preagg_cd_dirty_granules;
use super::super::derived_ledger_api::{
    record_granule_span, record_slice_offset, sift_derived_get, sift_derived_lower,
    sift_derived_next_record, sift_derived_record,
};
use super::{
    MemoryContextDelete, sift_f2c_current_mem_ctx, sift_host_derived_base_rel,
    sift_mem_allocset_create,
};
use crate::f2::consts::{SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_PAYLOAD};
use crate::f2::preagg::common::{
    SIFT_CLNG_GRAN_EXACT, SIFT_CLNG_GRANULE_CONCAT, SIFT_CLNG_GRANULE_MAP,
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_UNSETTLED_DV, SIFT_DREBUILD_COL_DELTA,
    SIFT_DREBUILD_DICT_OR_META, SIFT_DREBUILD_DV, SIFT_DREBUILD_UNSETTLED_DV,
};
use crate::f2::preagg::derived_run::{
    sift_host_derived_dv_dicts_match, sift_host_derived_dv_dicts_need_dpart,
    sift_host_derived_dv_diff_prep, sift_host_derived_dv_gran_ndead,
    sift_host_derived_dv_open_cd_part, sift_host_derived_dv_open_packed,
    sift_host_derived_dv_pred_end, sift_host_derived_dv_pred_excluded,
};
use crate::host::{host_alloc_bytes, sift_dv_granule_equal};
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart};
use crate::preagg::lookup::route::{SiftPlanBudget, sift_plan_budget_charge};
use crate::shared::CSiftCompactLineageView;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CDvCacheEntry {
    derived_gen: u64,
    dpart: *mut sift_pg_col::host::types::CSiftPart,
    dicts_checked: bool,
    dicts_ok: bool,
    dv_loaded: bool,
    _pad: [u8; 5],
    dv: *const c_void,
}
#[inline]
unsafe fn mark_bit(bits: *mut u64, g: u32) {
    unsafe { *bits.add((g / 64) as usize) |= 1u64 << (g % 64) };
}
#[inline]
unsafe fn test_bit(bits: *const u64, g: u32) -> bool {
    unsafe { (*bits.add((g / 64) as usize) & (1u64 << (g % 64))) != 0 }
}
#[inline]
unsafe fn mark_range_bits(bits: *mut u64, start: u32, count: u32) {
    for g in start..(start + count) {
        unsafe { mark_bit(bits, g) };
    }
}
pub(super) unsafe fn check_part_lineage(
    base: *const u8,
    s: *const SiftDerivedSourcePart,
    previous: *const SiftDerivedLedger,
    by_granule: bool,
    att_bloom: u64,
) -> Option<u64> {
    unsafe {
        let s = &*s;
        if previous.is_null()
            || (*previous).n == 0
            || s.patched
            || s.part.dv_blk != INVALID_BLOCK_NUMBER
            || s.part.ndead != 0
            || s.part.col_delta_nblocks != 0
        {
            return None;
        }
        let base_rel = sift_host_derived_base_rel(base.cast());
        let old = sift_f2c_current_mem_ctx().cast::<u8>();
        let tmp = sift_mem_allocset_create(old.cast(), c"sift derived plan lineage".as_ptr());
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(tmp.cast());
        let mut lin = CSiftCompactLineageView::default();
        let mut has = sift_compact_lineage_read_desc(
            base_rel.cast(),
            &s.part,
            s.part_id,
            previous,
            &raw mut lin,
        );
        if has {
            let lv = &lin;
            if lv.hdr.out_nrows != s.part.nrows {
                has = false;
            } else if by_granule
                && (lv.hdr.flags & (SIFT_CLNG_GRANULE_MAP | SIFT_CLNG_GRANULE_CONCAT as u32)) != 0
            {
                let mut any_present = false;
                let sources_s =
                    sift_pg_base::guard::opt_slice(lv.sources, (lv.hdr.nsources) as usize);
                for k in 0..lv.hdr.nsources {
                    if !has {
                        break;
                    }
                    let src_gen = sources_s[k as usize].src_gen;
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
                && lv.hdr.ngranules == s.part.ngranules
                && s.part.ngranules > 0
            {
                let si = (*lv.grans).src_idx;
                let sr = if si < lv.hdr.nsources {
                    sift_derived_record(previous, (*lv.sources.add(si as usize)).src_gen)
                } else {
                    ptr::null()
                };
                has = !sr.is_null() && ((*sr).link.flags & SIFT_DERIVED_UNSETTLED_DV) == 0;
                let grans_s = sift_pg_base::guard::opt_slice(lv.grans, (s.part.ngranules) as usize);
                let gran_att_bloom_s =
                    sift_pg_base::guard::opt_slice(lv.gran_att_bloom, (s.part.ngranules) as usize);
                for g in 0..s.part.ngranules {
                    if !has {
                        break;
                    }
                    let gr = &grans_s[g as usize];
                    if (gr.flags & SIFT_CLNG_GRAN_EXACT) == 0
                        || gr.src_idx != si
                        || gr.src_granule != g
                        || (gran_att_bloom_s[g as usize] & att_bloom) != 0
                    {
                        has = false;
                    }
                }
            } else {
                let sources_s =
                    sift_pg_base::guard::opt_slice(lv.sources, (lv.hdr.nsources) as usize);
                for k in 0..lv.hdr.nsources {
                    if !has {
                        break;
                    }
                    let sr = sift_derived_record(previous, sources_s[k as usize].src_gen);
                    if sr.is_null() || ((*sr).link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0 {
                        has = false;
                    }
                }
            }
        }
        let payload_bytes = if has {
            let lv = &lin;
            let mut bytes = 0u64;
            let sources_s = sift_pg_base::guard::opt_slice(lv.sources, (lv.hdr.nsources) as usize);
            for k in 0..lv.hdr.nsources {
                let src_gen = sources_s[k as usize].src_gen;
                bytes = bytes.saturating_add(super::dv_diff::ledger_part_bytes(previous, src_gen));
            }
            Some(bytes)
        } else {
            None
        };
        drop(_mcxt);
        MemoryContextDelete(tmp.cast());
        payload_bytes
    }
}
unsafe fn dv_cache_get(
    cache: &mut *mut CDvCacheEntry,
    len: &mut usize,
    cap: &mut usize,
    index: *mut sift_abi::HostRel,
    r: *const SiftDerivedRecord,
) -> *mut CDvCacheEntry {
    unsafe {
        let r = &*r;
        let (dgen, cur_len) = (r.link.derived_gen, *len);
        for i in 0..cur_len {
            let e = (*cache).add(i);
            if (*e).derived_gen == dgen {
                return e;
            }
        }
        if cur_len == *cap {
            let ncap = (*cap * 2).max(16);
            let nbuf = host_alloc_array::<CDvCacheEntry>(ncap, false);
            if cur_len > 0 {
                sift_pg_base::guard::copy_opt(*cache, nbuf, cur_len);
            }
            *cache = nbuf;
            *cap = ncap;
        }
        let e = (*cache).add(cur_len);
        *e = CDvCacheEntry {
            derived_gen: dgen,
            dpart: sift_part_open_desc(index, &r.part, 0),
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
unsafe fn diff_dv_inner(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const u8,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    source: *const SiftDerivedSourcePart,
    previous: *const SiftDerivedLedger,
    bpart: *mut sift_pg_col::host::types::CSiftPart,
    dir: *const CSiftGranuleDesc,
    ng: u32,
    by_granule: bool,
    dirty_bits: *mut u64,
    reasons: &mut u16,
) {
    unsafe {
        let source = &*source;
        let desc = &source.part;
        let has_dv = desc.dv_blk != INVALID_BLOCK_NUMBER;
        let unsettled = has_dv && (desc.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) == 0;
        let (mut remap, mut dicts, mut local, mut has_pred) =
            (ptr::null(), ptr::null(), ptr::null(), false);
        let (mut bpart_ng, mut bpart_nrows) = (0u32, 0u64);
        sift_host_derived_dv_diff_prep(
            base.cast(),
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
            let grows_s = sift_pg_base::guard::opt_slice_mut(grows, (ng) as usize);
            let dir_s = sift_pg_base::guard::opt_slice(dir, (ng) as usize);
            for g in 0..ng {
                grows_s[g as usize] = dir_s[g as usize].nrows;
            }
            sift_dv_read(
                sift_host_derived_base_rel(base.cast()).cast(),
                desc,
                source.part_id,
                grows,
            )
        } else {
            ptr::null()
        };
        let (mut cache, mut cache_len, mut cache_cap) = (ptr::null_mut(), 0usize, 0usize);
        let mut pos = sift_derived_lower(previous, desc.part_gen);
        let mut r = SiftDerivedRecord::default();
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
        let mut pred_state = core::ptr::null_mut();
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
                        cur_slice_ndead +=
                            u64::from(sift_host_derived_dv_gran_ndead(cur_dv.cast(), g));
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
                let (pslot, mut dv_clean) = (g - base_gran, true);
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
                            cur_dv.cast(),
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
            sift_host_derived_dv_pred_end(pred_state.cast());
        }
        if covered < ng {
            mark_range_bits(dirty_bits, covered, ng - covered);
            *reasons |= SIFT_DREBUILD_DICT_OR_META;
        }
    }
}
pub(super) unsafe fn diff_preagg_dv_bits(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const u8,
    preagg: *const crate::preagg::api::abi::CPreaggIndexSpec,
    source: *const SiftDerivedSourcePart,
    previous: *const SiftDerivedLedger,
    plan: *const sift_abi::handles::Plan,
    ng: u32,
    g_start: u32,
    by_granule: bool,
    base_current: bool,
    has_batch_cd: bool,
    dirty_bits: *mut u64,
    reasons: *mut u16,
    dg_out: &mut u32,
    cand_rows_out: &mut u64,
    cand_bytes_out: &mut u64,
    budget: &mut SiftPlanBudget,
) {
    unsafe {
        let source_ref = &*source;
        let base_rel = sift_host_derived_base_rel(base.cast());
        let bpart = sift_part_open_desc(base_rel.cast(), &source_ref.part, source_ref.part_id);
        let dir = sift_part_granule_dir(base_rel.cast(), bpart);
        let _ = sift_plan_budget_charge(
            budget,
            u64::from(ng) * (size_of::<CSiftGranuleDesc>() as u64) + (BLCKSZ as u64),
        );
        if !base_current {
            diff_dv_inner(
                heap,
                index,
                base,
                preagg,
                source,
                previous,
                bpart,
                dir,
                ng,
                by_granule,
                dirty_bits,
                &mut *(reasons),
            );
            if source_ref.patched || has_batch_cd {
                if sift_preagg_cd_dirty_granules(
                    index, base, preagg, plan, previous, source, dirty_bits,
                ) > 0
                {
                    *reasons |= SIFT_DREBUILD_COL_DELTA;
                }
            }
        }
        let (mut dg, mut cand_rows, mut cand_bytes) = (0u32, 0u64, 0u64);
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
