//! Pure-Rust MVCC-safe cross-query mini-delta caches (L0 slab, dirty-part DV,
//! and rebuilt live-cube cache) (replaces 100% of `src/col/f2/scope/over_delta.c`).

#![allow(unused_imports)]
#![allow(private_interfaces)]

use super::super::pg_host::{sift_pg_over_dv_meta_excludes, sift_pg_w4_xs_fallback};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use std::collections::HashSet;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_alloc;
use crate::f2_storage::cube::SiftMeasMaskC;
use crate::f2a_cube_ffi::abi::{SiftScopeCubeAccC, SiftScopeNeedMaskC, SiftScopeReadMaskC};
use crate::f2a_cube_ffi::mask::sift_rmask_want_span;
use crate::f2d_storage_ffi::abi_structs::{CSiftPartTailView, CSiftPartitionEntry};
use crate::flip7_core_root::cache_slot::{SiftCachePin, sift_pin_cache_unpin};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::INVALID_BLOCK_NUMBER;
use super::super::cfg_structs::{CRowBuf, CScopeCfgFull, base_measures_of, sift_pg_store_is_table};
use super::super::delta_api::{
    sift_f2s_decode_dv_granules, sift_f2s_dv_entry_rows, sift_f2s_sink_add, sift_f2s_slot_dirty,
};
use super::super::dims_decode_rt::{sift_f2s_dim_slab, sift_f2s_dims_slab_exact};
use super::super::ent_rt::{sift_f2s_owns, sift_f2s_owns_any};
use super::super::hot_cache_ffi::{CSiftDvDeltaKey, CSiftLiveCubeKey, CSiftSlabCacheKey};
use super::super::hot_cache_mvcc::{sift_scope_dv_delta_get, sift_scope_slab_cache_get};
use super::super::list_decode_rt::sift_f2s_lists_slab_exact;
use super::super::map_rows_ffi::{sift_f2s_maps_slab_complete, sift_f2s_maps_slab_exact};
use super::super::mem_replace::sift_f2s_mem_transient;
use super::super::over_core::{CSiftMeasMask, span_has};
use super::super::over_exec_ffi::{
    DvSigStampFfi, sift_rs_f2b_cached_slab_count, sift_rs_f2b_live_dv_sig,
    sift_rs_f2b_slab_meas_null, sift_rs_f2b_slab_path_exact,
};
use super::super::over_rowset_ffi::{
    sift_rs_f2b_dv_entry_alloc, sift_rs_f2b_match_slab_tids, sift_rs_f2b_rowset_append_cached_slab,
    sift_rs_f2b_rowset_copy_cached_part, sift_rs_f2b_rowset_to_cache_entry,
    sift_rs_f2b_slab_entry_alloc, sift_rs_f2b_slab_entry_free,
};
use super::super::over_rt::{sift_f2s_added_slab_rows, sift_f2s_rowset_new};
use super::super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_invariant_fail, sift_pg_mcxt_create,
    sift_pg_mcxt_switch,
};
use super::super::query_rt::{sift_pg_vis_part_inserts_settled, sift_pg_vis_snap_xmin};
use super::super::scope_caches::CSiftScopeSpan;
use super::super::scope_cfg_api::sift_f2s_predicate_slab;
use super::super::scope_cow_api::{
    sift_scope_dv_delta_put, sift_scope_live_cube_get, sift_scope_live_cube_put,
    sift_scope_slab_cache_put,
};
use super::super::scope_ops_api::{sift_f2s_mem_hold, sift_f2s_mem_release, sift_f2s_mem_slab};
use super::super::scope_structs::{
    CScopeDv, CScopeDvDeltaEntry, CScopeParts, CScopeSlabCacheEntry, CScopeSlot,
};
use super::super::slot_meta_rt::{sift_f2s_granule_gone, sift_f2s_slot_dv};
use super::super::store_structs::sift_pg_rel_locator_copy;
use super::super::w5a_structs::{
    CCachedSlabRef, CChainStamp, CScopeAdded, CScopeRowSetFull, CScopeSlotFull,
    OFF_PARTS_LIST_MEAS, OFF_PARTS_LIVE_ALL_SETTLED, OFF_PARTS_LIVE_DV_SIG,
    OFF_PARTS_LIVE_SETTLED_AFTER, OFF_PARTS_LIVE_SIG_READY, OFF_PARTS_NEED_COMPLETE_MAPS,
    OFF_PARTS_XC, parts_field, scale_time_i64, sift_pg_w5a_dv_stamp, sift_pg_w5a_f2_rel_hash,
    sift_pg_w5a_href_rows, sift_pg_w5a_in_xact_xid, sift_pg_w5a_l0_slab_read,
    sift_pg_w5a_l0_slab_stamp, sift_pg_w5a_part_set_read_page, sift_pg_w5a_pdel_idx_has,
    sift_pg_w5a_pend_del_stamp, sift_pg_w5a_read_mask, sift_pg_w5a_rowbuf_copy_cells,
    sift_pg_w5a_rowbuf_free, sift_pg_w5a_rowbuf_new, sift_pg_w5a_rowbuf_reparent,
    sift_pg_w5a_snap_is_mvcc, sift_pg_w5a_vis_inserted_cached, sift_pg_w5a_xs_bypass,
    slot_part_open,
};

#[allow(unused_imports)]
use super::*;

/// Replaces `sift_f2s_cached_slab_cells` (`src/col/f2/scope/over_delta.c`).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_cached_slab_cells(
    p_ptr: *mut CScopeParts,
    sref_ptr: *const CCachedSlabRef,
    order: *const *const CScopeAdded,
    count: i32,
    base: *const CScopeAdded,
    leaves: *const i32,
    nleaves: i32,
    cells: *mut u8,
    out: *mut c_void,
) {
    let p = unsafe { &*p_ptr };
    let a = unsafe { &*p.added.cast::<CScopeRowSetFull>() };
    let sref = unsafe { &*sref_ptr };
    let mut rb: *mut CRowBuf = ptr::null_mut();
    unsafe {
        pg_rs_call(p.rel, |eb| {
            sift_pg_w5a_rowbuf_new(p.store.cast(), &mut rb, eb)
        })
    };
    let cnt = count.max(0) as usize;
    let cell_stride = (nleaves as usize) * 32;
    if sref.is_href {
        let want_tids: Vec<u64> = (0..cnt)
            .map(|q| unsafe { *a.tid.add((*(*order.add(q))).row as usize) })
            .collect();
        let mut at_arr = vec![0u32; cnt.max(1)];
        let mut missing_tid = 0u64;
        unsafe {
            pg_rs_call(p.rel, |eb| {
                let rs =
                    sift_pg_w5a_href_rows(p.rel, p.snap, want_tids.as_ptr(), cnt as u32, rb, eb);
                if rs != SiftStatus::Ok {
                    return rs;
                }
                let rb_tid = *rb.cast::<u8>().add(24).cast::<*const u64>();
                if !sift_rs_f2b_match_slab_tids(
                    want_tids.as_ptr(),
                    cnt as u32,
                    rb_tid,
                    (*rb).n as u32,
                    at_arr.as_mut_ptr(),
                    &mut missing_tid,
                ) {
                    return sift_pg_invariant_fail(
                        c"scope cached slab: winning Top-K row tid not found in heap".as_ptr(),
                        eb,
                    );
                }
                for q in 0..cnt {
                    let off = (*order.add(q)).offset_from(base) as usize;
                    let rs = sift_pg_w5a_rowbuf_copy_cells(
                        rb,
                        at_arr[q] as i32,
                        leaves,
                        nleaves,
                        cells.add(off * cell_stride).cast(),
                        out,
                        eb,
                    );
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                }
                SiftStatus::Ok
            });
        }
    } else {
        let mut href = false;
        unsafe {
            pg_rs_call(p.rel, |eb| {
                let rs = sift_pg_w5a_l0_slab_read(
                    p.rel,
                    sref.part_id,
                    sref.slab_blk,
                    rb,
                    p.store.cast(),
                    p.snap,
                    &mut href,
                    eb,
                );
                if rs != SiftStatus::Ok {
                    return rs;
                }
                for q in 0..cnt {
                    let raw_r = *a.row.add((*(*order.add(q))).row as usize);
                    if raw_r >= (*rb).n as u32 {
                        return sift_pg_invariant_fail(
                            c"scope cached slab: row out of range".as_ptr(),
                            eb,
                        );
                    }
                    let off = (*order.add(q)).offset_from(base) as usize;
                    let rs = sift_pg_w5a_rowbuf_copy_cells(
                        rb,
                        raw_r as i32,
                        leaves,
                        nleaves,
                        cells.add(off * cell_stride).cast(),
                        out,
                        eb,
                    );
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                }
                SiftStatus::Ok
            });
        }
    }
    unsafe { sift_pg_w5a_rowbuf_free(rb) };
}

pub(super) unsafe fn fold_dv_entry(
    p_ptr: *mut CScopeParts,
    e_ptr: *const CScopeDvDeltaEntry,
    scope_key: i64,
    span: CSiftScopeSpan,
    k: *mut c_void,
) {
    let p = unsafe { &*p_ptr };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let e = unsafe { &*e_ptr };
    let mut rows = unsafe { sift_f2s_dv_entry_rows(e_ptr.cast()) };
    let comb = CSiftMeasMask {
        w: p.need.meas_mask.w,
    }
    .or(CSiftMeasMask {
        w: p.need.map_mask.w,
    });
    rows.dset_filter_meas_p1 = if sc.shape.ndsets >= 2
        && sc.dset_filter_meas >= 0
        && comb.test(sc.dset_filter_meas as u32)
    {
        (sc.dset_filter_meas + 1) as u8
    } else {
        0
    };
    for i in 0..e.nrows as usize {
        if !unsafe { sift_f2s_owns(p_ptr, *e.member.add(i), scope_key) } {
            continue;
        }
        let t = if !e.time.is_null() {
            unsafe { *e.time.add(i) }
        } else {
            0
        };
        if !span.all
            && (e.time.is_null() || !span_has(&span, t, unsafe { *e.time_null.add(i) } != 0))
        {
            continue;
        }
        unsafe { sift_f2s_sink_add(k.cast(), (&raw const rows).cast(), i as u32, t) };
    }
}

/// Replaces `sift_f2s_dv_delta_sink` (`src/col/f2/scope/over_delta.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dv_delta_sink(
    p_ptr: *mut CScopeParts,
    scope_key: i64,
    span: CSiftScopeSpan,
    k: *mut c_void,
) -> bool {
    let p = unsafe { &*p_ptr };
    if p.need_summary_excl || !unsafe { sift_f2s_snap_cacheable(p_ptr) } {
        return false;
    }
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let snap_xmin = unsafe { sift_pg_vis_snap_xmin(p.snap) };
    let mut mask: SiftScopeReadMaskC = unsafe { core::mem::zeroed() };
    if !p.meta.is_null() {
        unsafe {
            pg_rs_call(p.rel, |eb| {
                sift_pg_w5a_read_mask(
                    p_ptr, p.meta, &scope_key, 1, p.changed, p.nchanged, &span, &mut mask, eb,
                )
            });
        }
    }
    let free_mask = |m: &SiftScopeReadMaskC| {
        if !m.want.is_null() {
            unsafe { crate::c_host::sift_host_free(m.want.cast()) };
        }
    };
    for i in 0..p.n.max(0) as usize {
        let s_ptr = unsafe { p.s.add(i) };
        let s = unsafe { &*s_ptr.cast::<CScopeSlotFull>() };
        if s.part_gen == 0
            || !unsafe { sift_rmask_want_span(&mask, s.base, s.ng) }
            || !unsafe { sift_f2s_slot_dirty(p_ptr.cast(), s_ptr.cast()) }
        {
            continue;
        }
        if s.unseen || s.d.dv_blk == INVALID_BLOCK_NUMBER {
            unsafe {
                sift_pg_w5a_xs_bypass(if s.unseen {
                    c"unsettled_xid".as_ptr()
                } else {
                    c"no_dv".as_ptr()
                })
            };
            free_mask(&mask);
            return false;
        }
    }
    let nbase = unsafe { base_measures_of(sc) }.max(0) as u32;
    let base_mask = if nbase >= 128 {
        CSiftMeasMask {
            w: [u64::MAX, u64::MAX],
        }
    } else if nbase >= 64 {
        CSiftMeasMask {
            w: [u64::MAX, (1u64 << (nbase - 64)) - 1],
        }
    } else {
        CSiftMeasMask {
            w: [(1u64 << nbase) - 1, 0],
        }
    };
    let plain_mask = CSiftMeasMask {
        w: [
            base_mask.w[0] & !sc.path_meas.w[0],
            base_mask.w[1] & !sc.path_meas.w[1],
        ],
    };
    let all_dims = if sc.shape.ndims >= 32 {
        u32::MAX
    } else {
        (1u32 << sc.shape.ndims) - 1
    };
    let decode_need = SiftScopeNeedMaskC {
        meas_mask: SiftMeasMaskC {
            w: plain_mask
                .or(CSiftMeasMask {
                    w: p.need.meas_mask.w,
                })
                .w,
        },
        dim_mask: all_dims | p.need.dim_mask,
        map_mask: p.need.map_mask,
        distinct: true,
        ..unsafe { core::mem::zeroed() }
    };
    let excl_key = if p.meta_excl_covered { p.excl_leaf } else { -1 };
    let mut loc = CRelFileLocator::default();
    unsafe { sift_pg_rel_locator_copy(p.rel, &mut loc) };
    let relhash = unsafe { sift_pg_w5a_f2_rel_hash(p.rel) };
    let mut seen_gens = HashSet::new();
    for i in 0..p.n.max(0) as usize {
        let s_ptr = unsafe { p.s.add(i) };
        let s = unsafe { &*s_ptr.cast::<CScopeSlotFull>() };
        let mut meta_excl = false;
        unsafe {
            pg_rs_call(p.rel, |eb| {
                sift_pg_over_dv_meta_excludes(p_ptr.cast(), s_ptr.cast(), &span, &mut meta_excl, eb)
            })
        };
        if s.part_gen == 0
            || !unsafe { sift_rmask_want_span(&mask, s.base, s.ng) }
            || !unsafe { sift_f2s_slot_dirty(p_ptr.cast(), s_ptr.cast()) }
            || !seen_gens.insert(s.part_gen)
            || meta_excl
        {
            continue;
        }
        let st = unsafe { slot_dv_stamp(p_ptr, s_ptr) };
        let key = CSiftDvDeltaKey {
            locator: loc,
            summary: sc.summary,
            relhash,
            has_relhash: true,
            pad0: [0; 3],
            part_gen: s.part_gen,
            dv_gen: s.d.dv_gen,
            dv_lsn: st.lsn,
            dv_count: st.count,
            dv_pages: st.pages,
            ord: sc.ord,
            meta_gen: p.pair_gen,
            excl_key,
            pad1: 0,
            need: unsafe { *(&raw const decode_need).cast() },
        };
        let (mut pin, mut exact) = (ptr::null_mut::<SiftCachePin>(), false);
        let cached =
            unsafe { sift_scope_dv_delta_get(&key, p.snap, snap_xmin, &mut pin, &mut exact) };
        if !cached.is_null() && exact {
            unsafe {
                fold_dv_entry(p_ptr, cached.cast(), scope_key, span, k);
                sift_pin_cache_unpin(pin);
            }
            continue;
        }
        let ins_ok =
            unsafe { sift_pg_vis_part_inserts_settled((&raw const s.d).cast(), snap_xmin) };
        let dv_ok = snap_xmin != 0 && (st.max_xid == 0 || st.max_xid < snap_xmin);
        let settled = ins_ok && dv_ok;
        let settled_after = if settled {
            max_fxid(s.d.max_xid, st.max_xid)
        } else {
            0
        };
        let mut cx: *mut c_void = ptr::null_mut();
        unsafe {
            let parent = sift_host_current_mcxt();
            pg_rs_call(p.rel, |eb| {
                sift_pg_mcxt_create(
                    parent.cast(),
                    c"sift scope DV rows".as_ptr(),
                    false,
                    &mut cx,
                    eb,
                )
            });
        }
        let old_cx = unsafe { sift_pg_mcxt_switch(cx) };
        let mut built: CScopeDvDeltaEntry = unsafe { core::mem::zeroed() };
        built.nmeas = sc.shape.nmeas;
        built.ndims = sc.shape.ndims;
        built.has_time = sc.time_leaf >= 0;
        let _ = unsafe { sift_f2s_slot_dv(p_ptr, s_ptr, 0) };
        let dv = unsafe { &*(*s_ptr.cast::<CScopeSlotFull>()).dv };
        let mut total = 0u32;
        let mut built_ok = true;
        for d in 0..dv.ndirty.max(0) as usize {
            let mut rows_p: *const u16 = ptr::null();
            total += unsafe {
                sift_f2s_granule_gone(p_ptr, s_ptr, (*dv.gran.add(d)).granule_id, &mut rows_p)
            };
            if total > SIFT_DV_PART_CACHE_MAX_ROWS {
                built_ok = false;
                break;
            }
        }
        if built_ok && total > 0 {
            let retain_sel = settled && st.pages != 0;
            unsafe {
                pg_rs_call(p.rel, |eb| {
                    sift_rs_f2b_dv_entry_alloc(
                        (&raw mut built).cast(),
                        total,
                        retain_sel,
                        decode_need,
                        eb,
                    )
                });
                let part = slot_part_open(p_ptr, s_ptr);
                let (mut saved_rp, mut saved_mask) = (ptr::null_mut::<c_void>(), 0u8);
                pg_rs_call(p.rel, |eb| {
                    sift_pg_w5a_part_set_read_page(part, true, &mut saved_rp, &mut saved_mask, eb)
                });
                sift_f2s_decode_dv_granules(
                    p_ptr.cast(),
                    s_ptr.cast(),
                    (dv as *const CScopeDv).cast(),
                    *(&raw const decode_need).cast(),
                    cached.cast(),
                    total,
                    (&raw mut built).cast(),
                );
                pg_rs_call(p.rel, |eb| {
                    sift_pg_w5a_part_set_read_page(part, false, &mut saved_rp, &mut saved_mask, eb)
                });
            }
        }
        let _ = unsafe { sift_pg_mcxt_switch(old_cx) };
        if !cached.is_null() {
            unsafe { sift_pin_cache_unpin(pin) };
        }
        if !built_ok {
            let mut eb = SiftErrBuf::zeroed();
            let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast(), &mut eb) };
            free_mask(&mask);
            return false;
        }
        if st.pages == 0 || st.pages == unsafe { (*s_ptr.cast::<CScopeSlotFull>()).dv_stream_len } {
            unsafe {
                sift_scope_dv_delta_put(
                    &key,
                    p.snap,
                    settled,
                    settled_after,
                    (&raw const built).cast(),
                )
            };
        }
        unsafe {
            fold_dv_entry(p_ptr, &built, scope_key, span, k);
            let mut eb = SiftErrBuf::zeroed();
            let _ = sift_host_pg_mcxt_delete(cx.cast(), &mut eb);
        }
    }
    free_mask(&mask);
    true
}

pub(super) unsafe fn ensure_live_sig(p_ptr: *mut CScopeParts) -> bool {
    let p = unsafe { &*p_ptr };
    if p.nchanged != 0 || p.need_summary_excl {
        unsafe {
            sift_pg_w5a_xs_bypass(if p.nchanged != 0 {
                c"changed_pairs".as_ptr()
            } else {
                c"null_filter".as_ptr()
            })
        };
    }
    if !p.any_dirty
        || p.pair_gen == 0
        || p.nchanged != 0
        || p.need_summary_excl
        || !unsafe { sift_f2s_snap_cacheable(p_ptr) }
    {
        return false;
    }
    let ready = unsafe { parts_field::<bool>(p_ptr, OFF_PARTS_LIVE_SIG_READY) };
    let dv_sig = unsafe { parts_field::<u64>(p_ptr, OFF_PARTS_LIVE_DV_SIG) };
    if unsafe { *ready } {
        return unsafe { *dv_sig } != 0;
    }
    let snap_xmin = unsafe { sift_pg_vis_snap_xmin(p.snap) };
    let (mut all_settled, mut settled_after) = (snap_xmin != 0, 0u64);
    let mut stamps = Vec::with_capacity(p.n.max(1) as usize);
    for i in 0..p.n.max(0) as usize {
        let s_ptr = unsafe { p.s.add(i) };
        let s = unsafe { &*s_ptr.cast::<CScopeSlotFull>() };
        if s.part_gen == 0 || !unsafe { sift_f2s_slot_dirty(p_ptr.cast(), s_ptr.cast()) } {
            continue;
        }
        if s.unseen || s.d.dv_blk == INVALID_BLOCK_NUMBER {
            unsafe {
                sift_pg_w5a_xs_bypass(if s.unseen {
                    c"unsettled_xid".as_ptr()
                } else {
                    c"no_dv".as_ptr()
                });
                *ready = true;
                *dv_sig = 0;
            }
            return false;
        }
        let st = unsafe { slot_dv_stamp(p_ptr, s_ptr) };
        stamps.push(DvSigStampFfi {
            part_gen: s.part_gen,
            dv_gen: s.d.dv_gen,
            lsn: st.lsn,
            count: st.count,
            pages: st.pages,
            pad: 0,
        });
        all_settled &=
            unsafe { sift_pg_vis_part_inserts_settled((&raw const s.d).cast(), snap_xmin) }
                && (st.max_xid == 0 || st.max_xid < snap_xmin);
        if all_settled {
            settled_after = max_fxid(settled_after, max_fxid(s.d.max_xid, st.max_xid));
        }
    }
    unsafe {
        *dv_sig = sift_rs_f2b_live_dv_sig(stamps.as_ptr(), stamps.len() as u32);
        *parts_field::<bool>(p_ptr, OFF_PARTS_LIVE_ALL_SETTLED) = all_settled;
        *parts_field::<u64>(p_ptr, OFF_PARTS_LIVE_SETTLED_AFTER) =
            if all_settled { settled_after } else { 0 };
        *ready = true;
    }
    true
}

pub(super) unsafe fn live_key(
    p_ptr: *const CScopeParts,
    scope_key: i64,
    month: i32,
    unfiltered_excl: bool,
    distinct: bool,
) -> CSiftLiveCubeKey {
    let p = unsafe { &*p_ptr };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let mut loc = CRelFileLocator::default();
    unsafe { sift_pg_rel_locator_copy(p.rel, &mut loc) };
    CSiftLiveCubeKey {
        locator: loc,
        summary: sc.summary,
        relhash: unsafe { sift_pg_w5a_f2_rel_hash(p.rel) },
        has_relhash: true,
        pad0: [0; 3],
        meta_gen: p.pair_gen,
        dv_sig: unsafe { *parts_field::<u64>(p_ptr.cast_mut(), OFF_PARTS_LIVE_DV_SIG) },
        ord: sc.ord,
        excl_leaf: p.excl_leaf,
        unfiltered_excl,
        distinct,
        pad1: [0; 6],
        scope_key,
        month_id: month,
        pad2: 0,
        need: unsafe { *(&raw const p.need).cast() },
    }
}

/// Replaces `sift_f2s_live_cube_lookup` (`src/col/f2/scope/over_delta.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_live_cube_lookup(
    p_ptr: *mut CScopeParts,
    scope_key: i64,
    month: i32,
    unfiltered_excl: bool,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
    have: *mut bool,
) -> bool {
    if !unsafe { ensure_live_sig(p_ptr) } {
        return false;
    }
    let key = unsafe { live_key(p_ptr, scope_key, month, unfiltered_excl, distinct) };
    let mut is_empty = false;
    let snap = unsafe { (*p_ptr).snap };
    if !unsafe {
        sift_scope_live_cube_get(
            (&raw const key).cast(),
            snap,
            sift_pg_vis_snap_xmin(snap),
            out.cast(),
            &mut is_empty,
        )
    } {
        return false;
    }
    unsafe { *have = !is_empty };
    true
}

/// Replaces `sift_f2s_live_cube_store` (`src/col/f2/scope/over_delta.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_live_cube_store(
    p_ptr: *mut CScopeParts,
    scope_key: i64,
    month: i32,
    unfiltered_excl: bool,
    distinct: bool,
    cube: *const SiftScopeCubeAccC,
) {
    if !unsafe { ensure_live_sig(p_ptr) } {
        return;
    }
    let key = unsafe { live_key(p_ptr, scope_key, month, unfiltered_excl, distinct) };
    unsafe {
        sift_scope_live_cube_put(
            (&raw const key).cast(),
            (*p_ptr).snap,
            *parts_field::<bool>(p_ptr, OFF_PARTS_LIVE_ALL_SETTLED),
            *parts_field::<u64>(p_ptr, OFF_PARTS_LIVE_SETTLED_AFTER),
            cube.cast(),
        );
    }
}
