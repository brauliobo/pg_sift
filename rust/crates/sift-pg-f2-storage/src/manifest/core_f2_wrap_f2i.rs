use super::CSiftPartTailView;
use crate::manifest::core_f2::Cf2Alloc;
use crate::manifest::core_f2::*;
use crate::manifest::core_f2::{
    Cf2CompactCut, Cf2Crowded, Cf2DirtyGranules, Cf2FoldDue, Cf2Heap, Cf2InspectDead,
    Cf2InspectParts, Cf2MetaNow, Cf2OpenDesc, Cf2OpenPart, Cf2Partition, Cf2PendingIndex,
    Cf2PendingLive, Cf2PendingPages, Cf2ReadGuard, Cf2ReadSection, Cf2SlabRows, Cf2Status,
    Cf2Vacuum, PeekPhase,
};
use crate::manifest::core_f2_wrap::*;
use crate::manifest::rt::inspect::{CF2StatusFill, CInspectSpace, SiftF2PartitionFn};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::inspect::CSecDirEntry;
use sift_f2_manifest::wire::{
    SiftColDeltaAnchor, SiftColMetaPageData, SiftPartDesc, SiftPartitionEntry,
};
use sift_pg_base::pg_leaf;
/* ---- `f2_rt_inspect` wrappers (`sift_f2i_pg_*`) ---- */
#[inline]
pub(crate) unsafe fn sift_f2i_pg_horizon_guard_try(
    rel: *mut HostRel,
    out_guarded: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2ReadGuard; p0: rel);
    let st = unsafe { a.try_call() };
    *out_guarded = st.is_ok() && a.b0;
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_horizon_unguard(rel: *mut HostRel, guarded: bool) {
    unsafe { crate::host::sift_horizon_read_unguard(rel, guarded) };
}
pub(crate) struct SiftF2iPgVisitCbTryArgs<'a0> {
    pub(crate) visit: SiftF2PartitionFn,
    pub(crate) rel: *mut HostRel,
    pub(crate) e: *const SiftPartitionEntry,
    pub(crate) tail: *const CSiftPartTailView,
    pub(crate) parts: *const SiftPartDesc,
    pub(crate) nparts: c_int,
    pub(crate) arg: *mut c_void,
    pub(crate) out_more: &'a0 mut bool,
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_visit_cb_try(
    SiftF2iPgVisitCbTryArgs {
        visit,
        rel,
        e,
        tail,
        parts,
        nparts,
        arg,
        out_more,
    }: SiftF2iPgVisitCbTryArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2Partition; p5: arg, p4: parts.cast_mut(), p3: tail.cast_mut(), p2: e.cast_mut(), p1: rel, callback: Some(visit), i0: i64::from(nparts));
    let st = unsafe { a.try_call() };
    *out_more = st.is_ok() && a.b0;
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_derived_space_try(
    rel: *mut HostRel,
    meta: *const SiftColMetaPageData,
    is_scope: bool,
    out_parts: &mut i32,
    out_cow_dead: &mut u64,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2InspectDead; p1: meta.cast_mut(), p0: rel, b0: is_scope);
    let st = unsafe { a.try_call() };
    *out_parts = if st.is_ok() { a.i0 as i32 } else { 0 };
    *out_cow_dead = if st.is_ok() { a.u0 } else { 0 };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_space_extras(
    rel: *mut HostRel,
    shrink_blocked: u16,
    out_shrink_by: &mut *const c_char,
    out_vblock_cursor: &mut u64,
) {
    unsafe {
        *out_shrink_by = crate::host::sift_api_shrink_blocked_by(shrink_blocked);
        *out_vblock_cursor =
            crate::host::sift_lease_vblock_cursor(sift_f2_pg_rel_locator(rel).cast());
    }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_set_busy(s: *mut CInspectSpace, busy: bool) {
    unsafe { crate::host::sift_inspect_set_busy(s.cast(), busy) };
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_derived_parts_try(
    rel: *mut HostRel,
    meta: *const SiftColMetaPageData,
    row: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2InspectParts; n0: 0, p2: row, p1: meta.cast_mut(), p0: rel);
    unsafe { a.try_call() }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_emit_part_try(
    rel: *mut HostRel,
    part_id: u64,
    d: *const SiftPartDesc,
    row: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut a = Cf2InspectParts {
        n0: 1,
        p2: row,
        p1: d.cast_mut().cast(),
        p0: rel.cast(),
        u0: part_id,
    };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_emit_buffer_try(
    part_id: u64,
    row: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2InspectParts; n0: 2, p0: row, u0: part_id);
    unsafe { a.try_call() }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_l0_crowded_try(
    rel: *mut HostRel,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2Crowded; p0: rel);
    let st = unsafe { a.try_call() };
    *out = st.is_ok() && a.b0;
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_slab_rows_try(
    rel: *mut HostRel,
    part_id: u64,
    l0_head: u32,
    out_rows: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2SlabRows; p0: rel, u0: part_id, n0: l0_head);
    let st = unsafe { a.try_call() };
    *out_rows = if st.is_ok() { a.n1 } else { 0 };
    st
}
pub(crate) unsafe fn sift_f2i_pg_pend_read_live_try(
    rel: *mut HostRel,
    part_id: u64,
    pd_head: u32,
    out_tids: &mut *mut u64,
    out_n: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_tids = ptr::null_mut();
        *out_n = 0;
        let mut a = pg_leaf!(Cf2PendingLive; p0: rel, u0: part_id, n0: pd_head);
        sift_pg_base::try_status!(a.call(err));
        let recs = a.p1.cast::<u8>();
        let n = a.i0.max(0) as usize;
        let mut pa = pg_leaf!(Cf2Alloc; u0: (n.max(1) * 8) as u64);
        let st2 = pa.call(err);
        if st2 != SiftStatus::Ok {
            pfree(recs.cast());
            return st2;
        }
        let raw = pa.p1.cast::<u64>();
        for i in 0..n {
            *raw.add(i) = *recs.add(i * 16).cast::<u64>();
        }
        pfree(recs.cast());
        *out_tids = raw;
        *out_n = n as i32;
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_pdel_idx_build_try(
    tids: *const u64,
    n: c_int,
    out_px: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2PendingIndex; p0: tids.cast_mut(), i0: i64::from(n));
    let st = unsafe { a.try_call() };
    *out_px = if st.is_ok() {
        a.p1.cast()
    } else {
        ptr::null_mut()
    };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_pdel_idx_free(px: *mut c_void) {
    unsafe { crate::f2::storage::l0::del::pend::stamp::sift_pdel_idx_free(px.cast()) };
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_pend_del_pages_try(
    rel: *mut HostRel,
    part_id: u64,
    pd_head: u32,
    out_pages: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2PendingPages; p0: rel, u0: part_id, n0: pd_head);
    let st = unsafe { a.try_call() };
    *out_pages = if st.is_ok() { a.i0 as i32 } else { 0 };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_fold_due_try(
    rel: *mut HostRel,
    cd: *const SiftColDeltaAnchor,
    total_bytes: u64,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2FoldDue; p1: cd.cast_mut(), p0: rel, u0: total_bytes);
    let st = unsafe { a.try_call() };
    *out = st.is_ok() && a.b0;
    st
}
pub(crate) struct SiftF2iPgCompactDueTryArgs<'a0, 'a1> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part_id: u64,
    pub(crate) pd: *const SiftPartDesc,
    pub(crate) np: c_int,
    pub(crate) l0_crowded: bool,
    pub(crate) want_chain: bool,
    pub(crate) want_dead: bool,
    pub(crate) out_chain_due: &'a0 mut bool,
    pub(crate) out_dead_due: &'a1 mut bool,
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_compact_due_try(
    SiftF2iPgCompactDueTryArgs {
        rel,
        part_id,
        pd,
        np,
        l0_crowded,
        want_chain,
        want_dead,
        out_chain_due,
        out_dead_due,
    }: SiftF2iPgCompactDueTryArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2CompactCut; b3: false, b2: want_dead, b1: want_chain, b0: l0_crowded, i0: i64::from(np), u0: part_id);
    (a.p0, a.p1) = (rel.cast(), pd.cast_mut().cast());
    let st = unsafe { a.try_call() };
    (*out_chain_due, *out_dead_due) = if st.is_ok() {
        (a.b3, a.n0 != 0)
    } else {
        (false, false)
    };
    st
}
unsafe fn part_dirty_granules_rs(
    rel: *mut HostRel,
    d: *const SiftPartDesc,
    part: *mut sift_pg_col::host::types::CSiftPart,
    ng: u32,
    pend_px: *const c_void,
    out_dirty: &mut u32,
    err: &mut SiftErrBuf,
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
            !sift_part_tid_excludes(&*d, tid_min, tid_max)
        };
        if dr.dv_blk == INVALID_BLOCK_NUMBER && !pend_hits {
            return SiftStatus::Ok;
        }
        if !pend_hits {
            let mut a = pg_leaf!(Cf2DirtyGranules; p1: d.cast_mut(), p0: rel, n0: ng);
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *out_dirty = a.n1;
            }
            return st;
        }
        let words = ng.div_ceil(64) as usize;
        let mut bits = vec![0u64; words];
        if dr.dv_blk != INVALID_BLOCK_NUMBER {
            let mut grows = Vec::new();
            if dr.dv_nblocks > 1 && !part.is_null() {
                let mut ga = pg_leaf!(Cf2ReadSection; p1: part, p0: rel, b0: false);
                sift_pg_base::try_status!(ga.call(err));
                let dir = ga.p2.cast::<u8>();
                grows.reserve(ng as usize);
                for g in 0..ng as usize {
                    grows.push(*dir.add(g * 64 + 12).cast::<u16>());
                }
            }
            let mut da = pg_leaf!(Cf2DirtyGranules; p1: d.cast_mut(), p0: rel);
            da.p2 = if grows.is_empty() {
                ptr::null_mut()
            } else {
                grows.as_mut_ptr().cast()
            };
            da.p3 = bits.as_mut_ptr().cast();
            da.n0 = ng;
            sift_pg_base::try_status!(da.call(err));
        }
        if ng == 1 {
            bits[0] |= 1;
        } else if !part.is_null() {
            let mut sa = pg_leaf!(Cf2ReadSection; p1: part, p0: rel, b0: true);
            sift_pg_base::try_status!(sa.call(err));
            let tix = sa.p2.cast::<u8>();
            if !tix.is_null() && sa.u0 == u64::from(ng) * 24 {
                for g in 0..ng as usize {
                    if (bits[g >> 6] & (1u64 << (g & 63))) == 0
                        && sift_pdel_idx_may_hit_granule(pend_px.cast(), tix.add(g * 24).cast())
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
pub(crate) struct SiftF2iPgPartOpenInspectTryArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part_id: u32,
    pub(crate) d: *const SiftPartDesc,
    pub(crate) pend_px: *const c_void,
    pub(crate) out_secs: &'a0 mut *const CSecDirEntry,
    pub(crate) out_nsec: &'a1 mut i32,
    pub(crate) out_stream_bytes: &'a2 mut u64,
    pub(crate) out_ngranules: &'a3 mut u32,
    pub(crate) out_dirty_granules: &'a4 mut u32,
    pub(crate) err: &'a5 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2i_pg_part_open_inspect_try(
    SiftF2iPgPartOpenInspectTryArgs {
        rel,
        part_id,
        d,
        pend_px,
        out_secs,
        out_nsec,
        out_stream_bytes,
        out_ngranules,
        out_dirty_granules,
        err,
    }: SiftF2iPgPartOpenInspectTryArgs<'_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    let mut a = pg_leaf!(Cf2OpenDesc; p1: d.cast_mut(), p0: rel, n0: part_id);
    unsafe {
        *out_secs = ptr::null();
        *out_nsec = 0;
        *out_stream_bytes = 0;
        *out_ngranules = 0;
        *out_dirty_granules = 0;
        sift_pg_base::try_status!(a.call(err));
        *out_secs = a.p3.cast();
        *out_nsec = a.i0 as i32;
        *out_stream_bytes = a.u0;
        *out_ngranules = a.n1;
        part_dirty_granules_rs(
            rel,
            d,
            a.p2.cast(),
            a.n1,
            pend_px,
            &mut *(out_dirty_granules),
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_part_dirty_remote_try(
    rel: *mut HostRel,
    d: *const SiftPartDesc,
    pend_px: *const c_void,
    out_dirty: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        part_dirty_granules_rs(
            rel,
            d,
            ptr::null_mut(),
            (*d).ngranules,
            pend_px,
            &mut *(out_dirty),
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_scope_inspect_try(
    rel: *mut HostRel,
    header_blk: u32,
    meta_gen: u64,
    scope_ord: u16,
    out_stream_bytes: &mut u64,
    out_stale: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut a =
        pg_leaf!(Cf2OpenPart; p0: rel, n1: u32::from(scope_ord), n0: header_blk, u0: meta_gen);
    let st = unsafe { a.try_call() };
    *out_stream_bytes = if st.is_ok() { a.u1 } else { 0 };
    *out_stale = st.is_ok() && a.b0;
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_fill_status_row_try(
    row: *mut c_void,
    f: *const CF2StatusFill,
) -> Result<(), sift_host::SiftError> {
    let mut a = Cf2Status {
        p1: f.cast_mut().cast(),
        p0: row.cast(),
    };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) fn sift_f2i_pg_compact_l0_due_try(
    l0_count: i32,
    l0_bytes: u64,
    settled: u64,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *out = crate::f2::storage::compact::core::sift_compact_l0_due(
        l0_count, l0_bytes, settled, false, 0,
    );
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_col_meta_read_now_try(
    rel: *mut HostRel,
    out_meta: *mut SiftColMetaPageData,
    out_ok: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = pg_leaf!(Cf2MetaNow; p1: out_meta, p0: rel);
    let st = unsafe { a.call(err) };
    *out_ok = st == SiftStatus::Ok && a.b0;
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_shm_mf_invalidate(rel: *mut HostRel) {
    unsafe { crate::host::sift_shm_manifest_invalidate(sift_f2_pg_rel_locator(rel).cast()) };
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_maintain_acl_and_lock_try(
    rel: *mut HostRel,
    col: bool,
    out_got: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2Heap; p0: rel, b0: col);
    let st = unsafe { a.try_call() };
    *out_got = st.is_ok() && a.b1;
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_maintain_run_try(
    rel: *mut HostRel,
    col: bool,
    force: bool,
    out_step: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2Vacuum; p0: rel, b1: force, b0: col);
    let st = unsafe { a.try_call() };
    *out_step = if st.is_ok() { a.n0 } else { 0 };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_maintain_unlock(rel: *mut HostRel, col: bool) {
    unsafe {
        let rf = cf2_rel_flags(rel);
        let heapoid = if col { rf.n2 } else { rf.n1 };
        UnlockRelationOid(heapoid, 4);
        sift_f2_maint_lock_release(rel);
    }
}
#[inline]
pub(crate) fn sift_fsm_repack_phase_visit(kind: i32) {
    let mut a = PeekPhase {
        n1: kind as u32,
        n0: 2,
    };
    unsafe { a.read() };
}
