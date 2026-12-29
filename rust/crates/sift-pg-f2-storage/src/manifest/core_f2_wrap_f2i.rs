use super::CSiftPartTailView;
use crate::manifest::core_f2::*;
use crate::manifest::core_f2::{
    Cf2CompactCut, Cf2Heap, Cf2InspectDead, Cf2InspectParts, Cf2OpenPart, Cf2Status, Cf2Vacuum,
    PeekPhase,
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
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| sift_pg_table::host::sift_horizon_read_guard(rel))
    } {
        Ok(g) => {
            *out_guarded = g;
            Ok(())
        }
        Err(e) => {
            *out_guarded = false;
            Err(e)
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_horizon_unguard(rel: *mut HostRel, guarded: bool) {
    unsafe { crate::host::sift_horizon_read_unguard(rel, guarded) };
}

#[inline]
pub(crate) unsafe fn sift_f2i_pg_visit_cb_try(
    visit: SiftF2PartitionFn,
    rel: *mut HostRel,
    e: *const SiftPartitionEntry,
    tail: *const CSiftPartTailView,
    parts: *const SiftPartDesc,
    nparts: c_int,
    arg: *mut c_void,
    out_more: &mut bool,
) -> Result<(), sift_host::SiftError> {
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            visit(rel, e.cast(), tail.cast(), parts.cast(), nparts, arg)
        })
    } {
        Ok(more) => {
            *out_more = more;
            Ok(())
        }
        Err(e) => {
            *out_more = false;
            Err(e)
        }
    }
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
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::compact::runner::vac::maint_api::sift_f2_l0_crowded(rel)
        })
    } {
        Ok(v) => {
            *out = v;
            Ok(())
        }
        Err(e) => {
            *out = false;
            Err(e)
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_slab_rows_try(
    rel: *mut HostRel,
    part_id: u64,
    l0_head: u32,
    out_rows: &mut u32,
) -> Result<(), sift_host::SiftError> {
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::l0::ops::slab::sift_l0_slab_rows(rel, part_id, l0_head) as u32
        })
    } {
        Ok(v) => {
            *out_rows = v;
            Ok(())
        }
        Err(e) => {
            *out_rows = 0;
            Err(e)
        }
    }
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
        let mut n_raw: c_int = 0;
        let recs = match sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::l0::del::sift_pend_del_read_live(rel, part_id, pd_head, &mut n_raw)
        }) {
            Ok(p) => p.cast::<u8>(),
            Err(e) => return crate::guard::write_err_buf(err, &e),
        };
        let n = n_raw.max(0) as usize;
        let raw = match sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::externs::MemoryContextAllocExtended(
                sift_pg_base::pg::externs::CurrentMemoryContext,
                n.max(1) * 8,
                0,
            )
        }) {
            Ok(p) => p.cast::<u64>(),
            Err(e) => {
                pfree(recs.cast());
                return crate::guard::write_err_buf(err, &e);
            }
        };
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
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::l0::del::pend::stamp::sift_pdel_idx_build(tids, n)
        })
    } {
        Ok(p) => {
            *out_px = p.cast();
            Ok(())
        }
        Err(e) => {
            *out_px = ptr::null_mut();
            Err(e)
        }
    }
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
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let mut n = 0;
            let mut np = 0;
            let mut pages = ptr::null_mut();
            let recs = crate::f2::storage::l0::del::pend::stamp::sift_pend_del_read(
                rel, part_id, pd_head, &mut n, &mut pages, &mut np,
            );
            pfree(recs.cast());
            pfree(pages.cast());
            np
        })
    } {
        Ok(np) => {
            *out_pages = np;
            Ok(())
        }
        Err(e) => {
            *out_pages = 0;
            Err(e)
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_f2i_pg_fold_due_try(
    rel: *mut HostRel,
    cd: *const SiftColDeltaAnchor,
    total_bytes: u64,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_table::host::sift_f2_fold_due(rel, ptr::read(cd.cast()), total_bytes)
        })
    } {
        Ok(v) => {
            *out = v;
            Ok(())
        }
        Err(e) => {
            *out = false;
            Err(e)
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_f2i_pg_compact_due_try(
    rel: *mut HostRel,
    part_id: u64,
    pd: *const SiftPartDesc,
    np: c_int,
    l0_crowded: bool,
    want_chain: bool,
    want_dead: bool,
    out_chain_due: &mut bool,
    out_dead_due: &mut bool,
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
            return match sift_pg_base::pg::pg_try_call(|| {
                crate::f2::storage::l0::delvec::api::sift_dv_dirty_granules(
                    rel,
                    d.cast(),
                    ptr::null(),
                    ng,
                    ptr::null_mut(),
                )
            }) {
                Ok(cnt) => {
                    *out_dirty = cnt;
                    SiftStatus::Ok
                }
                Err(e) => crate::guard::write_err_buf(err, &e),
            };
        }
        let words = ng.div_ceil(64) as usize;
        let mut bits = vec![0u64; words];
        if dr.dv_blk != INVALID_BLOCK_NUMBER {
            let mut grows = Vec::new();
            if dr.dv_nblocks > 1 && !part.is_null() {
                let dir = match sift_pg_base::pg::pg_try_call(|| {
                    crate::f2::storage::abi::sift_part_granule_dir(rel, part.cast())
                }) {
                    Ok(p) => p.cast::<u8>(),
                    Err(e) => return crate::guard::write_err_buf(err, &e),
                };
                grows.reserve(ng as usize);
                for g in 0..ng as usize {
                    grows.push(*dir.add(g * 64 + 12).cast::<u16>());
                }
            }
            let grows_ptr = if grows.is_empty() {
                ptr::null()
            } else {
                grows.as_ptr()
            };
            let bits_ptr = bits.as_mut_ptr();
            if let Err(e) = sift_pg_base::pg::pg_try_call(|| {
                crate::f2::storage::l0::delvec::api::sift_dv_dirty_granules(
                    rel,
                    d.cast(),
                    grows_ptr,
                    ng,
                    bits_ptr,
                )
            }) {
                return crate::guard::write_err_buf(err, &e);
            }
        }
        if ng == 1 {
            bits[0] |= 1;
        } else if !part.is_null() {
            let mut tix_len = 0u64;
            let tix = match sift_pg_base::pg::pg_try_call(|| {
                crate::f2::storage::part::base::api::sift_part_read_section(
                    rel,
                    part.cast(),
                    crate::abi::consts::SEC_TID_INDEX,
                    &mut tix_len,
                )
            }) {
                Ok(p) => p.cast::<u8>(),
                Err(e) => return crate::guard::write_err_buf(err, &e),
            };
            if !tix.is_null() && tix_len == u64::from(ng) * 24 {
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

pub(crate) unsafe fn sift_f2i_pg_part_open_inspect_try(
    rel: *mut HostRel,
    part_id: u32,
    d: *const SiftPartDesc,
    pend_px: *const c_void,
    out_secs: &mut *const CSecDirEntry,
    out_nsec: &mut i32,
    out_stream_bytes: &mut u64,
    out_ngranules: &mut u32,
    out_dirty_granules: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_secs = ptr::null();
        *out_nsec = 0;
        *out_stream_bytes = 0;
        *out_ngranules = 0;
        *out_dirty_granules = 0;
        let part = match sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::part::base::api::sift_part_open_desc(rel, d.cast(), part_id)
        }) {
            Ok(p) => p,
            Err(e) => return crate::guard::write_err_buf(err, &e),
        };
        *out_secs = (*part).secdir.cast();
        *out_nsec = i32::from((*part).hdr.nsec);
        *out_stream_bytes = (*part).hdr.stream_bytes;
        *out_ngranules = (*part).hdr.ngranules;
        part_dirty_granules_rs(
            rel,
            d,
            part.cast(),
            (*part).hdr.ngranules,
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
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::root::rel::meta_ops::sift_col_meta_read_now(rel, out_meta)
        })
    } {
        Ok(ok) => {
            *out_ok = ok;
            SiftStatus::Ok
        }
        Err(e) => {
            *out_ok = false;
            crate::guard::write_err_buf(err, &e)
        }
    }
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
