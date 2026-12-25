//! Unified `pub(crate)` PG leaf wrappers for `f2_rt_inspect` (`sift_f2i_pg_*`)
//! and `sift_fsm_repack_phase_visit`.

#![allow(dead_code, clippy::too_many_arguments, clippy::missing_safety_doc)]

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{
    SiftColDeltaAnchor, SiftColMetaPageData, SiftPartDesc, SiftPartitionEntry,
};

use super::CSiftPartTailView;
use super::core_f2_leaf::*;
use super::core_f2_wrap_pg::*;
use super::f2_rt_inspect::{CF2StatusFill, CSiftApiSpace, SiftF2PartitionFn};
use sift_f2_manifest::inspect_ops::CSecDirEntry;

/* ---- `f2_rt_inspect` wrappers (`sift_f2i_pg_*`) ---- */

#[inline]
pub(crate) unsafe fn sift_f2i_pg_horizon_guard_try(
    rel: *mut c_void,
    out_guarded: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    let st = unsafe { cf2_op(85, &mut a, err) };
    unsafe { *out_guarded = st == SiftStatus::Ok && a.b[0] };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_horizon_unguard(rel: *mut c_void, guarded: bool) {
    unsafe { crate::r3_core_ffi::horizon::sift_horizon_read_unguard(rel, guarded) };
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_visit_cb_try(
    visit: SiftF2PartitionFn,
    rel: *mut c_void,
    e: *const SiftPartitionEntry,
    tail: *const CSiftPartTailView,
    parts: *const SiftPartDesc,
    nparts: c_int,
    arg: *mut c_void,
    out_more: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = (visit as usize) as *mut c_void;
    a.p[1] = rel;
    a.p[2] = e.cast_mut().cast();
    a.p[3] = tail.cast_mut().cast();
    a.p[4] = parts.cast_mut().cast();
    a.p[5] = arg;
    a.i[0] = i64::from(nparts);
    let st = unsafe { cf2_op(86, &mut a, err) };
    unsafe { *out_more = st == SiftStatus::Ok && a.b[0] };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_derived_space_try(
    rel: *mut c_void,
    meta: *const SiftColMetaPageData,
    is_scope: bool,
    out_parts: *mut i32,
    out_cow_dead: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = meta.cast_mut().cast();
    a.b[0] = is_scope;
    let st = unsafe { cf2_op(87, &mut a, err) };
    unsafe {
        *out_parts = if st == SiftStatus::Ok {
            a.i[0] as i32
        } else {
            0
        };
        *out_cow_dead = if st == SiftStatus::Ok { a.u[0] } else { 0 };
    }
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_space_extras(
    rel: *mut c_void,
    shrink_blocked: u16,
    out_shrink_by: *mut *const c_char,
    out_vblock_cursor: *mut u64,
) {
    unsafe {
        *out_shrink_by = crate::r3_csys_ffi::sql_api::sift_api_shrink_blocked_by(shrink_blocked);
        *out_vblock_cursor = crate::tbc_rest_ffi::shm_lease::sift_lease_vblock_cursor(
            sift_f2_pg_rel_locator(rel).cast(),
        );
    }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_set_busy(s: *mut CSiftApiSpace, busy: bool) {
    unsafe { crate::r3_csys_ffi::sql_api::sift_inspect_set_busy(s.cast(), busy) };
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_derived_parts_try(
    rel: *mut c_void,
    meta: *const SiftColMetaPageData,
    row: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 0;
    a.p[0] = rel;
    a.p[1] = meta.cast_mut().cast();
    a.p[2] = row;
    unsafe { cf2_op(88, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_emit_part_try(
    rel: *mut c_void,
    part_id: u64,
    d: *const SiftPartDesc,
    row: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 1;
    a.p[0] = rel;
    a.p[1] = d.cast_mut().cast();
    a.p[2] = row;
    a.u[0] = part_id;
    unsafe { cf2_op(88, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_emit_buffer_try(
    part_id: u64,
    row: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 2;
    a.p[0] = row;
    a.u[0] = part_id;
    unsafe { cf2_op(88, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_l0_crowded_try(
    rel: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    let st = unsafe { cf2_op(89, &mut a, err) };
    unsafe { *out = st == SiftStatus::Ok && a.b[0] };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_slab_rows_try(
    rel: *mut c_void,
    part_id: u64,
    l0_head: u32,
    out_rows: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.u[0] = part_id;
    a.n[0] = l0_head;
    let st = unsafe { cf2_op(90, &mut a, err) };
    unsafe { *out_rows = if st == SiftStatus::Ok { a.n[1] } else { 0 } };
    st
}
pub(crate) unsafe fn sift_f2i_pg_pend_read_live_try(
    rel: *mut c_void,
    part_id: u64,
    pd_head: u32,
    out_tids: *mut *mut u64,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_tids = ptr::null_mut();
        *out_n = 0;
        let mut a = SiftCoreF2PgArgs::default();
        a.p[0] = rel;
        a.u[0] = part_id;
        a.n[0] = pd_head;
        let st = cf2_op(91, &mut a, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let recs = a.p[1].cast::<u8>();
        let n = a.i[0].max(0) as usize;
        let mut pa = SiftCoreF2PgArgs::default();
        pa.u[0] = (n.max(1) * 8) as u64;
        let st2 = cf2_op(1, &mut pa, err);
        if st2 != SiftStatus::Ok {
            pfree(recs.cast());
            return st2;
        }
        let raw = pa.p[1].cast::<u64>();
        // Verified via GCC probe: sizeof(SiftPendDelRec) == 16, offsetof(tid) == 0.
        for i in 0..n {
            *raw.add(i) = *recs.add(i * 16).cast::<u64>();
        }
        pfree(recs.cast());
        *out_tids = raw;
        *out_n = n as c_int;
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_pdel_idx_build_try(
    tids: *const u64,
    n: c_int,
    out_px: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = tids.cast_mut().cast();
    a.i[0] = i64::from(n);
    let st = unsafe { cf2_op(92, &mut a, err) };
    unsafe {
        *out_px = if st == SiftStatus::Ok {
            a.p[1]
        } else {
            ptr::null_mut()
        }
    };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_pdel_idx_free(px: *mut c_void) {
    unsafe { crate::r3_f2_gp_ffi::del_ops_ffi::pend::stamp::sift_pdel_idx_free(px.cast()) };
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_pend_del_pages_try(
    rel: *mut c_void,
    part_id: u64,
    pd_head: u32,
    out_pages: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.u[0] = part_id;
    a.n[0] = pd_head;
    let st = unsafe { cf2_op(93, &mut a, err) };
    unsafe {
        *out_pages = if st == SiftStatus::Ok {
            a.i[0] as c_int
        } else {
            0
        }
    };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_fold_due_try(
    rel: *mut c_void,
    cd: *const SiftColDeltaAnchor,
    total_bytes: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = cd.cast_mut().cast();
    a.u[0] = total_bytes;
    let st = unsafe { cf2_op(94, &mut a, err) };
    unsafe { *out = st == SiftStatus::Ok && a.b[0] };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_compact_due_try(
    rel: *mut c_void,
    part_id: u64,
    pd: *const SiftPartDesc,
    np: c_int,
    l0_crowded: bool,
    want_chain: bool,
    want_dead: bool,
    out_chain_due: *mut bool,
    out_dead_due: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs {
        u: [part_id, 0, 0, 0],
        i: [i64::from(np), 0, 0, 0],
        b: [l0_crowded, want_chain, want_dead, false],
        ..SiftCoreF2PgArgs::default()
    };
    (a.p[0], a.p[1]) = (rel, pd.cast_mut().cast());
    let st = unsafe { cf2_op(95, &mut a, err) };
    unsafe {
        (*out_chain_due, *out_dead_due) = if st == SiftStatus::Ok {
            (a.b[3], a.n[0] != 0)
        } else {
            (false, false)
        };
    }
    st
}

unsafe fn part_dirty_granules_rs(
    rel: *mut c_void,
    d: *const SiftPartDesc,
    part: *mut c_void,
    ng: u32,
    pend_px: *const c_void,
    out_dirty: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_dirty = 0;
        let dr = &*d;
        if ng == 0 {
            return SiftStatus::Ok;
        }
        if dr.level == 0 {
            *out_dirty = ng;
            return SiftStatus::Ok;
        }
        let pend_hits = if pend_px.is_null() {
            false
        } else {
            let tid_min = *pend_px.cast::<u64>();
            let tid_max = *pend_px.cast::<u64>().add(1);
            !sift_part_tid_excludes(d, tid_min, tid_max)
        };
        if dr.dv_blk == INVALID_BLOCK_NUMBER && !pend_hits {
            return SiftStatus::Ok;
        }
        if !pend_hits {
            let mut a = SiftCoreF2PgArgs::default();
            a.p[0] = rel;
            a.p[1] = d.cast_mut().cast();
            a.n[0] = ng;
            let st = cf2_op(97, &mut a, err);
            if st == SiftStatus::Ok {
                *out_dirty = a.n[1];
            }
            return st;
        }
        let words = ng.div_ceil(64) as usize;
        let mut bits = vec![0u64; words];
        if dr.dv_blk != INVALID_BLOCK_NUMBER {
            let mut grows = Vec::new();
            if dr.dv_nblocks > 1 && !part.is_null() {
                let mut ga = SiftCoreF2PgArgs::default();
                ga.p[0] = rel;
                ga.p[1] = part;
                ga.b[0] = false;
                let st = cf2_op(98, &mut ga, err);
                if st != SiftStatus::Ok {
                    return st;
                }
                let dir = ga.p[2].cast::<u8>();
                grows.reserve(ng as usize);
                // Verified via GCC probe: sizeof(SiftGranuleDesc) == 64, offsetof(nrows) == 12.
                for g in 0..ng as usize {
                    grows.push(*dir.add(g * 64 + 12).cast::<u16>());
                }
            }
            let mut da = SiftCoreF2PgArgs::default();
            da.p[0] = rel;
            da.p[1] = d.cast_mut().cast();
            da.p[2] = if grows.is_empty() {
                ptr::null_mut()
            } else {
                grows.as_mut_ptr().cast()
            };
            da.p[3] = bits.as_mut_ptr().cast();
            da.n[0] = ng;
            let st = cf2_op(97, &mut da, err);
            if st != SiftStatus::Ok {
                return st;
            }
        }
        if ng == 1 {
            bits[0] |= 1;
        } else if !part.is_null() {
            let mut sa = SiftCoreF2PgArgs::default();
            sa.p[0] = rel;
            sa.p[1] = part;
            sa.b[0] = true;
            let st = cf2_op(98, &mut sa, err);
            if st != SiftStatus::Ok {
                return st;
            }
            let tix = sa.p[2].cast::<u8>();
            // Verified via GCC probe: sizeof(SiftTidIndexEntry) == 24.
            if !tix.is_null() && sa.u[0] == u64::from(ng) * 24 {
                for g in 0..ng as usize {
                    if (bits[g >> 6] & (1u64 << (g & 63))) == 0
                        && sift_pdel_idx_may_hit_granule(pend_px, tix.add(g * 24).cast())
                    {
                        bits[g >> 6] |= 1u64 << (g & 63);
                    }
                }
            }
        }
        *out_dirty = bits.iter().map(|w| w.count_ones()).sum();
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_f2i_pg_part_open_inspect_try(
    rel: *mut c_void,
    part_id: u32,
    d: *const SiftPartDesc,
    pend_px: *const c_void,
    out_secs: *mut *const CSecDirEntry,
    out_nsec: *mut i32,
    out_stream_bytes: *mut u64,
    out_ngranules: *mut u32,
    out_dirty_granules: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = d.cast_mut().cast();
    a.n[0] = part_id;
    unsafe {
        *out_secs = ptr::null();
        *out_nsec = 0;
        *out_stream_bytes = 0;
        *out_ngranules = 0;
        *out_dirty_granules = 0;
        let st = cf2_op(96, &mut a, err);
        if st != SiftStatus::Ok {
            return st;
        }
        *out_secs = a.p[3].cast();
        *out_nsec = a.i[0] as i32;
        *out_stream_bytes = a.u[0];
        *out_ngranules = a.n[1];
        part_dirty_granules_rs(rel, d, a.p[2], a.n[1], pend_px, out_dirty_granules, err)
    }
}

#[inline]
pub(crate) unsafe fn sift_f2i_pg_part_dirty_remote_try(
    rel: *mut c_void,
    d: *const SiftPartDesc,
    pend_px: *const c_void,
    out_dirty: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        part_dirty_granules_rs(
            rel,
            d,
            ptr::null_mut(),
            (*d).ngranules,
            pend_px,
            out_dirty,
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_scope_inspect_try(
    rel: *mut c_void,
    header_blk: u32,
    meta_gen: u64,
    scope_ord: u16,
    out_stream_bytes: *mut u64,
    out_stale: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.n[0] = header_blk;
    a.n[1] = u32::from(scope_ord);
    a.u[0] = meta_gen;
    let st = unsafe { cf2_op(99, &mut a, err) };
    unsafe {
        *out_stream_bytes = if st == SiftStatus::Ok { a.u[1] } else { 0 };
        *out_stale = st == SiftStatus::Ok && a.b[0];
    }
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_fill_status_row_try(
    row: *mut c_void,
    f: *const CF2StatusFill,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = row;
    a.p[1] = f.cast_mut().cast();
    unsafe { cf2_op(100, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_compact_l0_due_try(
    l0_count: i32,
    l0_bytes: u64,
    settled: u64,
    out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::f2_derived_compact_ffi::compact::sift_compact_l0_due(
            l0_count, l0_bytes, settled, false, 0,
        );
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_col_meta_read_now_try(
    rel: *mut c_void,
    out_meta: *mut SiftColMetaPageData,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = out_meta.cast();
    let st = unsafe { cf2_op(20, &mut a, err) };
    unsafe { *out_ok = st == SiftStatus::Ok && a.b[0] };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_shm_mf_invalidate(rel: *mut c_void) {
    unsafe {
        crate::tbc_rest_ffi::shm_manifest_epoch::sift_shm_manifest_invalidate(
            sift_f2_pg_rel_locator(rel).cast(),
        );
    }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_maintain_acl_and_lock_try(
    rel: *mut c_void,
    col: bool,
    out_got: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.b[0] = col;
    let st = unsafe { cf2_op(101, &mut a, err) };
    unsafe { *out_got = st == SiftStatus::Ok && a.b[1] };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_maintain_run_try(
    rel: *mut c_void,
    col: bool,
    force: bool,
    out_step: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.b[0] = col;
    a.b[1] = force;
    let st = unsafe { cf2_op(102, &mut a, err) };
    unsafe { *out_step = if st == SiftStatus::Ok { a.n[0] } else { 0 } };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_maintain_unlock(rel: *mut c_void, col: bool) {
    unsafe {
        let rf = cf2_rel_flags(rel);
        let heapoid = if col { rf.n[2] } else { rf.n[1] };
        UnlockRelationOid(heapoid, 4);
        sift_f2_maint_lock_release(rel);
    }
}
#[inline]
pub(crate) unsafe fn sift_fsm_repack_phase_visit(kind: i32) {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 2;
    a.n[1] = kind as u32;
    unsafe { cf2_q(0, &mut a) };
}
