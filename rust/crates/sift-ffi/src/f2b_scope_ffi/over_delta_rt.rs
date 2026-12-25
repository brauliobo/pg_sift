//! Pure-Rust MVCC-safe cross-query mini-delta caches (L0 slab, dirty-part DV,
//! and rebuilt live-cube cache) (replaces 100% of `src/col/f2/scope/over_delta.c`).

#![allow(unused_imports)]
#![allow(private_interfaces)]

use super::pg_host::{sift_pg_over_dv_meta_excludes, sift_pg_w4_xs_fallback};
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

use super::INVALID_BLOCK_NUMBER;
use super::cfg_structs::{CRowBuf, CScopeCfgFull, base_measures_of, sift_pg_store_is_table};
use super::delta_api::{
    sift_f2s_decode_dv_granules, sift_f2s_dv_entry_rows, sift_f2s_sink_add, sift_f2s_slot_dirty,
};
use super::dims_decode_rt::{sift_f2s_dim_slab, sift_f2s_dims_slab_exact};
use super::ent_rt::{sift_f2s_owns, sift_f2s_owns_any};
use super::hot_cache_ffi::{CSiftDvDeltaKey, CSiftLiveCubeKey, CSiftSlabCacheKey};
use super::hot_cache_mvcc::{sift_scope_dv_delta_get, sift_scope_slab_cache_get};
use super::list_decode_rt::sift_f2s_lists_slab_exact;
use super::map_rows_ffi::{sift_f2s_maps_slab_complete, sift_f2s_maps_slab_exact};
use super::mem_replace::sift_f2s_mem_transient;
use super::over_core::{CSiftMeasMask, span_has};
use super::over_exec_ffi::{
    DvSigStampFfi, sift_rs_f2b_cached_slab_count, sift_rs_f2b_live_dv_sig,
    sift_rs_f2b_slab_meas_null, sift_rs_f2b_slab_path_exact,
};
use super::over_rowset_ffi::{
    sift_rs_f2b_dv_entry_alloc, sift_rs_f2b_match_slab_tids, sift_rs_f2b_rowset_append_cached_slab,
    sift_rs_f2b_rowset_copy_cached_part, sift_rs_f2b_rowset_to_cache_entry,
    sift_rs_f2b_slab_entry_alloc, sift_rs_f2b_slab_entry_free,
};
use super::over_rt::{sift_f2s_added_slab_rows, sift_f2s_rowset_new};
use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_invariant_fail, sift_pg_mcxt_create,
    sift_pg_mcxt_switch,
};
use super::query_rt::{sift_pg_vis_part_inserts_settled, sift_pg_vis_snap_xmin};
use super::scope_caches::CSiftScopeSpan;
use super::scope_cfg_api::sift_f2s_predicate_slab;
use super::scope_cow_api::{
    sift_scope_dv_delta_put, sift_scope_live_cube_get, sift_scope_live_cube_put,
    sift_scope_slab_cache_put,
};
use super::scope_ops_api::{sift_f2s_mem_hold, sift_f2s_mem_release, sift_f2s_mem_slab};
use super::scope_structs::{
    CScopeDv, CScopeDvDeltaEntry, CScopeParts, CScopeSlabCacheEntry, CScopeSlot,
};
use super::slot_meta_rt::{sift_f2s_granule_gone, sift_f2s_slot_dv};
use super::store_structs::sift_pg_rel_locator_copy;
use super::w5a_structs::{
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
#[path = "over_delta_rt_b.rs"]
mod b;
#[allow(unused_imports)]
pub use self::b::*;

pub(super) const SIFT_DV_PART_CACHE_MAX_ROWS: u32 = 16_384;
pub(super) const SIFT_SLAB_CACHE_MAX_ROWS: u32 = 16_384;

#[inline]
pub(super) fn max_fxid(a: u64, b: u64) -> u64 {
    if a == 0 {
        b
    } else if b == 0 {
        a
    } else {
        a.max(b)
    }
}

/// Replaces `sift_f2s_snap_cacheable` (`src/col/f2/scope/over_delta.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_snap_cacheable(p_ptr: *const CScopeParts) -> bool {
    let p = unsafe { &*p_ptr };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let why = if p.has_replacements {
        Some(c"column_delta")
    } else if !unsafe { sift_pg_w5a_snap_is_mvcc(p.snap) } {
        Some(c"not_mvcc")
    } else if unsafe { sift_pg_w5a_in_xact_xid() } {
        Some(c"in_xact_xid")
    } else if unsafe { sift_f2s_mem_transient(sc.mem.cast()) } {
        Some(c"transient_codes")
    } else {
        None
    };
    unsafe { sift_pg_w5a_xs_bypass(why.map_or(ptr::null(), |c| c.as_ptr())) };
    why.is_none()
}

pub(super) unsafe fn slot_dv_stamp(p_ptr: *mut CScopeParts, s_ptr: *mut CScopeSlot) -> CChainStamp {
    let s = unsafe { &mut *s_ptr.cast::<CScopeSlotFull>() };
    if !s.dv_stamp_read {
        if s.d.dv_blk == INVALID_BLOCK_NUMBER {
            s.dv_stamp = CChainStamp::default();
        } else if (u32::from(s.d.flags) & SIFT_PART_FLAG_DV_SETTLED) != 0 {
            s.dv_stamp = CChainStamp {
                lsn: 0,
                count: s.d.ndead,
                pages: 0,
                _pad: 0,
                max_xid: s.d.dv_max_xid,
            };
        } else {
            let mut st = CChainStamp::default();
            unsafe {
                pg_rs_call((*p_ptr).rel, |eb| {
                    sift_pg_w5a_dv_stamp((*p_ptr).rel, s.d.dv_blk, &mut st, eb)
                })
            };
            s.dv_stamp = st;
        }
        s.dv_stamp_read = true;
    }
    s.dv_stamp
}

/// Replaces `sift_f2s_added_part_cached` (`src/col/f2/scope/over_delta.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_added_part_cached(
    a_ptr: *mut CScopeRowSetFull,
    p_ptr: *mut CScopeParts,
    slot: i32,
    key_out: *mut CSiftSlabCacheKey,
) -> bool {
    let p = unsafe { &*p_ptr };
    let s_ptr = unsafe { p.s.add(slot as usize) };
    let s = unsafe { &*s_ptr.cast::<CScopeSlotFull>() };
    let list_meas = unsafe { *parts_field::<CSiftMeasMask>(p_ptr, OFF_PARTS_LIST_MEAS) };
    let cacheable = s.d.level < 2
        && s.d.nrows <= u64::from(SIFT_SLAB_CACHE_MAX_ROWS)
        && s.px.is_null()
        && !s.px_lazy
        && s.d.col_delta_blk == INVALID_BLOCK_NUMBER
        && p.nchanged == 0
        && p.nfkeys <= 1
        && p.added_span.all
        && !list_meas.any()
        && !p.map_meas.any()
        && unsafe { sift_f2s_snap_cacheable(p_ptr) };
    if !cacheable {
        return false;
    }
    let dv = unsafe { slot_dv_stamp(p_ptr, s_ptr) };
    let mut loc = CRelFileLocator::default();
    unsafe { sift_pg_rel_locator_copy(p.rel, &mut loc) };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let key = CSiftSlabCacheKey {
        locator: loc,
        summary: CRelFileLocator::default(),
        relhash: unsafe { sift_pg_w5a_f2_rel_hash(p.rel) },
        has_relhash: true,
        pad0: [0; 3],
        part_id: s.part_id,
        part_gen: s.part_gen,
        dv_gen: s.d.dv_gen,
        dv_lsn: dv.lsn,
        dv_count: dv.count,
        dv_pages: dv.pages,
        pad1: 0,
        scope_key: if p.nfkeys > 0 { unsafe { *p.fkeys } } else { 0 },
        keyed: p.nfkeys > 0,
        pad2: [0; 7],
        need: unsafe { *(&raw const p.need).cast() },
        slab_blk: 0,
        pad3: 0,
        slab_lsn: 0,
        slab_count: 0,
        slab_pages: 0,
        pend_del_blk: 0,
        pd_lsn: 0,
        pd_count: 0,
        pd_pages: 0,
        ord: sc.ord,
        meta_gen: p.pair_gen,
        excl_leaf: p.excl_leaf,
        pad4: 0,
    };
    unsafe { *key_out = key };
    let mut pin: *mut SiftCachePin = ptr::null_mut();
    let c =
        unsafe { sift_scope_slab_cache_get(&key, p.snap, sift_pg_vis_snap_xmin(p.snap), &mut pin) };
    if c.is_null() {
        return false;
    }
    let a_sc = unsafe { &*(*a_ptr).sc };
    unsafe {
        pg_rs_call(p.rel, |eb| {
            sift_rs_f2b_rowset_copy_cached_part(
                a_ptr.cast(),
                c.cast(),
                slot,
                a_sc.time_leaf >= 0,
                a_sc.nrings.max(0) as u32,
                a_sc.shape.ndims,
                a_sc.shape.nmeas,
                eb,
            )
        });
        sift_pin_cache_unpin(pin);
    }
    true
}

/// Replaces `sift_f2s_cache_added_part` (`src/col/f2/scope/over_delta.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_cache_added_part(
    a: *const CScopeRowSetFull,
    p_ptr: *mut CScopeParts,
    s_ptr: *const CScopeSlot,
    key: *const CSiftSlabCacheKey,
    at: u32,
) {
    let p = unsafe { &*p_ptr };
    let s = unsafe { &*s_ptr.cast::<CScopeSlotFull>() };
    let xmin = unsafe { sift_pg_vis_snap_xmin(p.snap) };
    let dv_xid = s.dv_stamp.max_xid;
    let settled = unsafe { sift_pg_vis_part_inserts_settled((&raw const s.d).cast(), xmin) }
        && (s.d.dv_blk == INVALID_BLOCK_NUMBER
            || (u32::from(s.d.flags) & SIFT_PART_FLAG_DV_SETTLED) != 0
            || (dv_xid != 0 && dv_xid < xmin));
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let mut v: CScopeSlabCacheEntry = unsafe { core::mem::zeroed() };
    unsafe {
        sift_rs_f2b_rowset_to_cache_entry(a.cast(), at, sc.nrings as u8, (&raw mut v).cast());
        sift_scope_slab_cache_put(
            key.cast(),
            p.snap,
            settled,
            max_fxid(dv_xid, s.d.max_xid),
            (&raw const v).cast(),
        );
    }
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct CSlabExact {
    path: CSiftMeasMask,
    dim: u32,
    _pad: u32,
    map: CSiftMeasMask,
}

pub(super) unsafe fn slab_exact(
    p_ptr: *const CScopeParts,
    rb_ptr: *const CRowBuf,
    want: CSlabExact,
    span: *const CSiftScopeSpan,
) -> CSlabExact {
    let p = unsafe { &*p_ptr };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let rb = unsafe { &*rb_ptr };
    let tl = sc.time_leaf;
    let mut x = CSlabExact {
        path: want.path,
        dim: 0,
        _pad: 0,
        map: CSiftMeasMask::default(),
    };
    for m in 0..usize::from(sc.shape.nmeas).min(128) {
        if !want.path.test(m as u32) {
            continue;
        }
        let leaf = sc.meas_leaf[m] as usize;
        let ok = rb.tag.is_null()
            || unsafe { (*rb.tag.add(leaf)).is_null() }
            || unsafe {
                sift_rs_f2b_slab_path_exact(
                    *rb.tag.add(leaf),
                    rb.n as u32,
                    *span,
                    sc.time_unit,
                    if tl >= 0 {
                        *rb.i.add(tl as usize)
                    } else {
                        ptr::null()
                    },
                    if tl >= 0 {
                        *rb.isnull.add(tl as usize)
                    } else {
                        ptr::null()
                    },
                )
            };
        if !ok {
            let bit = CSiftMeasMask::bit(m as u32);
            x.path = CSiftMeasMask {
                w: [x.path.w[0] & !bit.w[0], x.path.w[1] & !bit.w[1]],
            };
        }
    }
    x.dim = unsafe { sift_f2s_dims_slab_exact(p_ptr, rb_ptr, want.dim) };
    let m1 = unsafe { sift_f2s_maps_slab_exact(p_ptr.cast(), rb_ptr.cast(), want.map, span) };
    let m2 = unsafe { sift_f2s_lists_slab_exact(p_ptr, rb_ptr, want.map, span) };
    x.map = m1.and(m2);
    x
}

#[inline]
pub(super) fn slab_exact_covers(have: CSlabExact, need: CSlabExact) -> bool {
    let mp = CSiftMeasMask {
        w: [
            need.path.w[0] & !have.path.w[0],
            need.path.w[1] & !have.path.w[1],
        ],
    };
    let mm = CSiftMeasMask {
        w: [
            need.map.w[0] & !have.map.w[0],
            need.map.w[1] & !have.map.w[1],
        ],
    };
    !mp.any() && (need.dim & !have.dim) == 0 && !mm.any()
}

#[inline]
pub(super) unsafe fn query_exact_need(p_ptr: *const CScopeParts) -> CSlabExact {
    let p = unsafe { &*p_ptr };
    let list_meas = unsafe { *parts_field::<CSiftMeasMask>(p_ptr.cast_mut(), OFF_PARTS_LIST_MEAS) };
    CSlabExact {
        path: p.path_meas,
        dim: p.need.dim_mask,
        _pad: 0,
        map: p.map_meas.or(list_meas),
    }
}

/// Replaces `sift_f2s_rows_exact` (`src/col/f2/scope/over_delta.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_rows_exact(
    p_ptr: *const CScopeParts,
    rb: *const CRowBuf,
) -> bool {
    let p = unsafe { &*p_ptr };
    let need = unsafe { query_exact_need(p_ptr) };
    slab_exact_covers(unsafe { slab_exact(p_ptr, rb, need, &p.added_span) }, need)
        && (!unsafe { *parts_field::<bool>(p_ptr.cast_mut(), OFF_PARTS_NEED_COMPLETE_MAPS) }
            || unsafe { sift_f2s_maps_slab_complete(p_ptr.cast(), rb.cast(), &p.added_span) })
}

/// Replaces `sift_f2s_slab_meas_null` (`src/col/f2/scope/over_delta.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_slab_meas_null(rb_ptr: *const CRowBuf, leaf: i32, r: i32) -> u8 {
    let rb = unsafe { &*rb_ptr };
    let lu = leaf as usize;
    let ru = r as usize;
    let has_tag = !rb.tag.is_null() && !unsafe { *rb.tag.add(lu) }.is_null();
    let tag = if has_tag {
        unsafe { *(*rb.tag.add(lu)).add(ru) }
    } else {
        0
    };
    sift_rs_f2b_slab_meas_null(unsafe { *(*rb.isnull.add(lu)).add(ru) }, has_tag, tag)
}

pub(super) unsafe fn cache_slab_entry(
    p_ptr: *mut CScopeParts,
    px: *const c_void,
    rb_ptr: *const CRowBuf,
    key: *const CSiftSlabCacheKey,
    href: bool,
    settled: bool,
    settled_after: u64,
) {
    let rb = unsafe { &*rb_ptr };
    if (rb.n as u32) > SIFT_SLAB_CACHE_MAX_ROWS {
        return;
    }
    let p = unsafe { &*p_ptr };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let nbase = unsafe { base_measures_of(sc) }.max(0) as usize;
    let mut val: CScopeSlabCacheEntry = unsafe { core::mem::zeroed() };
    val.columns.nmeas = nbase as u16;
    val.columns.ndims = sc.shape.ndims;
    val.nrings = sc.nrings as u8;
    val.columns.has_time = sc.time_leaf >= 0;
    val.is_href = !unsafe { sift_pg_store_is_table(p.store) } && href;
    let mut want = CSlabExact {
        path: sc.path_meas,
        dim: (1u32 << sc.shape.ndims) - 1,
        _pad: 0,
        map: sc.list_slot_mask,
    };
    if !sc.map_meas.is_null() {
        let mm = unsafe { &*sc.map_meas };
        for i in 0..usize::from(mm.n).min(128) {
            want.map.set(u32::from(mm.entry[i].slot));
        }
    }
    let all_sp = CSiftScopeSpan {
        lo: 0,
        hi: 0,
        all: true,
        hi_open: false,
        pad: [0; 6],
    };
    let ex_all = unsafe { slab_exact(p_ptr, rb_ptr, want, &all_sp) };
    unsafe {
        ptr::copy_nonoverlapping((&raw const ex_all).cast::<u8>(), val.exact.as_mut_ptr(), 40)
    };
    val.time_min = i64::MAX;
    val.time_max = i64::MIN;
    let mut n = 0usize;
    let mut has_t = false;
    if rb.n > 0 {
        unsafe {
            pg_rs_call(p.rel, |eb| {
                sift_rs_f2b_slab_entry_alloc(
                    (&raw mut val).cast(),
                    rb.n as u32,
                    val.columns.has_time,
                    sc.nrings.max(0) as u32,
                    sc.shape.ndims,
                    nbase as u16,
                    eb,
                )
            });
        }
        if !sc.mem.is_null() {
            unsafe { sift_f2s_mem_hold(sc.mem.cast()) };
        }
        let rb_xmin = unsafe { *rb_ptr.cast::<u8>().add(32).cast::<*const u32>() };
        let rb_cmin = unsafe { *rb_ptr.cast::<u8>().add(40).cast::<*const u32>() };
        let rb_tid = unsafe { *rb_ptr.cast::<u8>().add(24).cast::<*const u64>() };
        let xc = unsafe { parts_field::<c_void>(p_ptr, OFF_PARTS_XC) };
        let float_mm = CSiftMeasMask {
            w: sc.shape.float_meas.w,
        };
        for r in 0..rb.n as usize {
            if !unsafe { sift_pg_w5a_vis_inserted_cached(xc, *rb_xmin.add(r), *rb_cmin.add(r)) }
                || (!px.is_null() && unsafe { sift_pg_w5a_pdel_idx_has(px, *rb_tid.add(r)) })
                || (p.excl_leaf >= 0 && !unsafe { *(*rb.isnull.add(p.excl_leaf as usize)).add(r) })
            {
                continue;
            }
            let mut member = 0i64;
            if !unsafe { sift_f2s_mem_slab(p.sc.cast(), rb_ptr.cast(), r as i32, &mut member) }
                || !unsafe { sift_f2s_predicate_slab(p_ptr.cast(), rb_ptr.cast(), r as i32) }
            {
                continue;
            }
            unsafe {
                *val.columns.member.add(n) = member;
                *val.tid.add(n) = *rb_tid.add(r);
                *val.raw_row.add(n) = r as u32;
                if val.columns.has_time {
                    let tl = sc.time_leaf as usize;
                    let t = scale_time_i64(*(*rb.i.add(tl)).add(r), sc.time_unit);
                    let tn = u8::from(*(*rb.isnull.add(tl)).add(r));
                    *val.columns.time.add(n) = t;
                    *val.columns.time_null.add(n) = tn;
                    if tn == 0 {
                        if !has_t || t < val.time_min {
                            val.time_min = t;
                        }
                        if !has_t || t > val.time_max {
                            val.time_max = t;
                        }
                        has_t = true;
                    }
                }
                for q in 1..(sc.nrings.max(0) as usize).min(4) {
                    let rl = sc.ring_leaf[q - 1] as usize;
                    *val.ring[q - 1].add(n) =
                        scale_time_i64(*(*rb.i.add(rl)).add(r), sc.ring_unit[q - 1]);
                    *val.ring_null[q - 1].add(n) = u8::from(*(*rb.isnull.add(rl)).add(r));
                }
                for d in 0..usize::from(sc.shape.ndims).min(8) {
                    *val.columns.dim[d].add(n) =
                        sift_f2s_dim_slab(p_ptr, rb_ptr, r as i32, d as i32);
                }
                for m in 0..nbase {
                    let leaf = sc.meas_leaf[m] as usize;
                    *val.columns.meas[m].add(n) = if float_mm.test(m as u32) {
                        (*(*rb.f.add(leaf)).add(r)).to_bits() as i64
                    } else {
                        *(*rb.i.add(leaf)).add(r)
                    };
                    *val.columns.meas_null[m].add(n) =
                        sift_f2s_slab_meas_null(rb_ptr, leaf as i32, r as i32);
                }
            }
            n += 1;
        }
        if !sc.mem.is_null() {
            unsafe { sift_f2s_mem_release(sc.mem.cast()) };
        }
    }
    val.columns.nrows = n as u32;
    if !has_t {
        val.time_min = i64::MAX;
        val.time_max = i64::MIN;
    }
    unsafe {
        sift_scope_slab_cache_put(
            key.cast(),
            p.snap,
            settled,
            settled_after,
            (&raw const val).cast(),
        );
        sift_rs_f2b_slab_entry_free(
            (&raw mut val).cast(),
            sc.nrings.max(0) as u32,
            sc.shape.ndims,
            nbase as u16,
        );
    }
}

pub(super) unsafe extern "C" fn slab_owns_any_cb(
    arg: *mut c_void,
    member: i64,
    owns_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = arg.cast::<CScopeParts>();
    unsafe { *owns_out = sift_f2s_owns_any(p, member, (*p).fkeys, (*p).nfkeys) };
    SiftStatus::Ok
}

/// Replaces `sift_f2s_added_slab_cached` (`src/col/f2/scope/over_delta.c`).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_added_slab_cached(
    a_ptr: *mut *mut CScopeRowSetFull,
    p_ptr: *mut CScopeParts,
    e_ptr: *const CSiftPartitionEntry,
    tv_ptr: *const CSiftPartTailView,
    px: *const c_void,
    cx: *mut c_void,
    rows: *mut u64,
    max_rows: u64,
) -> bool {
    let p = unsafe { &*p_ptr };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let e = unsafe { &*e_ptr };
    let tv = unsafe { &*tv_ptr };
    let list_meas = unsafe { *parts_field::<CSiftMeasMask>(p_ptr, OFF_PARTS_LIST_MEAS) };
    let can_cache =
        unsafe { sift_f2s_snap_cacheable(p_ptr) } && !p.map_meas.any() && !list_meas.any();
    let snap_xmin = if can_cache {
        unsafe { sift_pg_vis_snap_xmin(p.snap) }
    } else {
        0
    };
    let mut key: CSiftSlabCacheKey = unsafe { core::mem::zeroed() };
    let (mut settled, mut settled_after) = (false, 0u64);
    if can_cache {
        let (mut st, mut pd) = (CChainStamp::default(), CChainStamp::default());
        unsafe {
            pg_rs_call(p.rel, |eb| {
                let rs = sift_pg_w5a_l0_slab_stamp(p.rel, e.part_id, tv.l0_head, &mut st, eb);
                if rs != SiftStatus::Ok {
                    return rs;
                }
                if tv.pd_head != INVALID_BLOCK_NUMBER {
                    return sift_pg_w5a_pend_del_stamp(p.rel, e.part_id, tv.pd_head, &mut pd, eb);
                }
                SiftStatus::Ok
            });
        }
        let slab_s = st.count == 0 || (st.max_xid != 0 && snap_xmin != 0 && st.max_xid < snap_xmin);
        let pd_s = tv.pd_head == INVALID_BLOCK_NUMBER
            || pd.count == 0
            || (pd.max_xid != 0 && snap_xmin != 0 && pd.max_xid < snap_xmin);
        settled = slab_s && pd_s;
        if settled {
            settled_after = max_fxid(
                if st.count > 0 { st.max_xid } else { 0 },
                if pd.count > 0 { pd.max_xid } else { 0 },
            );
        }
        let mut loc = CRelFileLocator::default();
        unsafe { sift_pg_rel_locator_copy(p.rel, &mut loc) };
        key = CSiftSlabCacheKey {
            locator: loc,
            summary: sc.summary,
            relhash: unsafe { sift_pg_w5a_f2_rel_hash(p.rel) },
            has_relhash: true,
            pad0: [0; 3],
            part_id: e.part_id,
            part_gen: 0,
            dv_gen: 0,
            dv_lsn: 0,
            dv_count: 0,
            dv_pages: 0,
            pad1: 0,
            scope_key: 0,
            keyed: false,
            pad2: [0; 7],
            need: unsafe { core::mem::zeroed() },
            slab_blk: tv.l0_head,
            pad3: 0,
            slab_lsn: st.lsn,
            slab_count: st.count,
            slab_pages: st.pages,
            pend_del_blk: tv.pd_head,
            pd_lsn: pd.lsn,
            pd_count: pd.count,
            pd_pages: pd.pages,
            ord: sc.ord,
            meta_gen: p.pair_gen,
            excl_leaf: p.excl_leaf,
            pad4: 0,
        };
        let mut pin: *mut SiftCachePin = ptr::null_mut();
        let cached = unsafe { sift_scope_slab_cache_get(&key, p.snap, snap_xmin, &mut pin) };
        if !cached.is_null() {
            let c = unsafe { &*cached.cast::<CScopeSlabCacheEntry>() };
            let c_exact: CSlabExact = unsafe { ptr::read(c.exact.as_ptr().cast()) };
            let covers = slab_exact_covers(c_exact, unsafe { query_exact_need(p_ptr) });
            let ok = if covers {
                let matched = unsafe {
                    sift_rs_f2b_cached_slab_count(
                        c.columns.nrows,
                        p.added_span,
                        c.columns.has_time,
                        c.time_min,
                        c.time_max,
                        c.columns.time,
                        c.columns.time_null,
                    )
                };
                if matched == 0 {
                    true
                } else {
                    unsafe { *rows += matched };
                    if unsafe { *rows } > max_rows {
                        false
                    } else {
                        unsafe {
                            if (*a_ptr).is_null() {
                                *a_ptr = sift_f2s_rowset_new(p_ptr, true);
                            }
                            let a = &mut **a_ptr;
                            if a.cslabs.is_null() {
                                pg_rs_call(p.rel, |eb| {
                                    let cs = sift_host_alloc(
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        (p.mr_n.max(1) as usize) * size_of::<CCachedSlabRef>(),
                                        0,
                                        false,
                                        eb,
                                    );
                                    if cs.is_null() {
                                        return SiftStatus::ErrOom;
                                    }
                                    a.cslabs = cs.cast();
                                    SiftStatus::Ok
                                });
                            }
                            let (cidx, before) = (a.ncslabs, a.n);
                            pg_rs_call(p.rel, |eb| {
                                sift_rs_f2b_rowset_append_cached_slab(
                                    (*a_ptr).cast(),
                                    cached.cast(),
                                    cidx,
                                    matched as u32,
                                    p.added_span,
                                    Some(slab_owns_any_cb),
                                    p_ptr.cast(),
                                    sc.time_leaf >= 0,
                                    sc.nrings.max(0) as u32,
                                    sc.shape.ndims,
                                    sc.shape.nmeas,
                                    eb,
                                )
                            });
                            if a.n > before {
                                *a.cslabs.add(a.ncslabs as usize) = CCachedSlabRef {
                                    part_id: e.part_id,
                                    slab_blk: tv.l0_head,
                                    is_href: c.is_href,
                                    _pad: [0; 3],
                                };
                                a.ncslabs += 1;
                            }
                        }
                        true
                    }
                }
            } else {
                true
            };
            unsafe { sift_pin_cache_unpin(pin) };
            if covers {
                return ok;
            }
        }
    }
    let mut rb: *mut CRowBuf = ptr::null_mut();
    let mut href = false;
    unsafe {
        pg_rs_call(p.rel, |eb| {
            let rs = sift_pg_w5a_rowbuf_new(p.store.cast(), &mut rb, eb);
            if rs != SiftStatus::Ok {
                return rs;
            }
            sift_pg_w5a_l0_slab_read(
                p.rel,
                e.part_id,
                tv.l0_head,
                rb,
                p.store.cast(),
                p.snap,
                &mut href,
                eb,
            )
        });
    }
    if can_cache {
        unsafe { cache_slab_entry(p_ptr, px, rb, &key, href, settled, settled_after) };
    }
    let rbr = unsafe { &*rb };
    let matched = if !p.added_span.all && sc.time_leaf >= 0 {
        let tl = sc.time_leaf as usize;
        (0..rbr.n.max(0) as usize)
            .filter(|&r| unsafe {
                !*(*rbr.isnull.add(tl)).add(r)
                    && span_has(
                        &p.added_span,
                        scale_time_i64(*(*rbr.i.add(tl)).add(r), sc.time_unit),
                        false,
                    )
            })
            .count() as u64
    } else {
        rbr.n.max(0) as u64
    };
    if !p.added_span.all && sc.time_leaf >= 0 && matched == 0 {
        unsafe { sift_pg_w5a_rowbuf_free(rb) };
        return true;
    }
    unsafe { *rows += matched };
    if unsafe { *rows } > max_rows || !unsafe { sift_f2s_rows_exact(p_ptr, rb) } {
        unsafe {
            sift_pg_w4_xs_fallback(if *rows > max_rows {
                c"overlay row limit exceeded".as_ptr()
            } else {
                c"slab columns cannot be decoded exactly".as_ptr()
            });
            sift_pg_w5a_rowbuf_free(rb);
        }
        return false;
    }
    if rbr.n == 0 {
        unsafe { sift_pg_w5a_rowbuf_free(rb) };
        return true;
    }
    unsafe {
        if (*a_ptr).is_null() {
            *a_ptr = sift_f2s_rowset_new(p_ptr, true);
        }
        let a = &mut **a_ptr;
        if a.bufs.is_null() {
            pg_rs_call(p.rel, |eb| {
                let bs = sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    (p.mr_n.max(1) as usize) * size_of::<*mut CRowBuf>(),
                    0,
                    false,
                    eb,
                );
                if bs.is_null() {
                    return SiftStatus::ErrOom;
                }
                a.bufs = bs.cast();
                SiftStatus::Ok
            });
        }
        let before = a.n;
        sift_f2s_added_slab_rows(*a_ptr, p_ptr, rb, px, a.nbufs);
        if a.n == before {
            sift_pg_w5a_rowbuf_free(rb);
            return true;
        }
        sift_pg_w5a_rowbuf_reparent(rb, cx);
        *a.bufs.add(a.nbufs as usize) = rb;
        a.nbufs += 1;
    }
    true
}
