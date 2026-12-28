use crate::f2::storage::abi::base::CPartDesc;
use crate::f2::storage::common::{corrupt_err, err_from_buf};
use crate::f2::storage::l0::ops::slab_flush::hot_widen_bounds_impl;
use crate::f2::storage::l0::ops::{
    CL0Bounds, INVALID_BLOCK_NUMBER, SIFT_COMB_HOT_STREAK, SIFT_L0_COLD, SIFT_L0_GC_STALE,
    SIFT_L0_HOT, SIFT_L0_HOT_MOVED, SIFT_L0_NOT_HOT, SIFT_L0_OTHER_KIND, SIFT_L0_REFUSED,
    SIFT_PT_L0_SLAB, SiftR3L0HotFlushBodyTryArgs, SiftR3L0HotPageInfoArgs,
    SiftR3L0HotPeekHeadTryArgs, SiftR3L0HotSettleBodyTryArgs, SiftR3L0HotWriteBatchesTryArgs,
    SiftR3L0HotWriteRefsTryArgs, sift_l0_hot_claim, sift_l0_hot_find, sift_l0_hot_unpin,
    sift_r3_l0_fsm_note_orphans, sift_r3_l0_hot_flush_body_try, sift_r3_l0_hot_flush_post_try,
    sift_r3_l0_hot_is_dir_try, sift_r3_l0_hot_my_shard, sift_r3_l0_hot_page_info,
    sift_r3_l0_hot_partition_is_hot, sift_r3_l0_hot_peek_head_try, sift_r3_l0_hot_scan_dir_try,
    sift_r3_l0_hot_settle_body_try, sift_r3_l0_hot_table_hot, sift_r3_l0_hot_table_try_c,
    sift_r3_l0_hot_test_draining_try, sift_r3_l0_hot_test_fatal_try,
    sift_r3_l0_hot_write_batches_try, sift_r3_l0_hot_write_refs_try,
    sift_r3_l0_manifest_route_check_try, sift_r3_l0_part_lock_acquire_try,
    sift_r3_l0_part_lock_release, sift_r3_l0_shm_active, sift_r3_l0_shm_dir_blk,
    sift_r3_l0_shm_heapref,
};
use crate::f2::storage::l0::uniq::{
    CChainStamp, CL0HeapRef, pe_key_hi, pe_key_lo, pe_part_id, sift_r3_uniq_rel_locator,
};
use crate::f2::storage::part::base::format_abi::pd_level_mut;
use core::cell::RefCell;
use core::ffi::{c_char, c_void};
use core::ptr;
use core::sync::atomic::{Ordering, fence};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
const HELD_MAX: usize = 8;
use crate::f2::consts::PART_LOCK_CHANGE;
sift_pg_base::pg_backend_local! {
static HELD: RefCell<Vec<*mut c_void>> = const { RefCell::new(Vec::new()) };
}
fn release_unpin(e: *mut c_void) {
    unsafe { sift_l0_hot_unpin(e.cast()) };
}
pub unsafe extern "C" fn sift_r3_l0_hot_release_held_on_exit() {
    HELD.with(|c| {
        let mut h = c.borrow_mut();
        while let Some(e) = h.pop() {
            release_unpin(e);
        }
    });
}
fn hold(e: *mut c_void) -> Result<*mut c_void, SiftError> {
    if !e.is_null() {
        HELD.with(|c| {
            let mut h = c.borrow_mut();
            if h.len() >= HELD_MAX {
                return Err(corrupt_err(format!(
                    "sift: a backend holds at most {HELD_MAX} entries of the hot partitions"
                )));
            }
            h.push(e);
            Ok(())
        })?;
    }
    Ok(e)
}
fn unhold(e: *mut c_void) {
    HELD.with(|c| {
        let mut h = c.borrow_mut();
        if let Some(pos) = h.iter().rposition(|&x| x == e) {
            h.swap_remove(pos);
        }
    });
    release_unpin(e);
}
fn find_held(t: *mut c_void, rel: *mut HostRel, part_id: u64) -> Result<*mut c_void, SiftError> {
    unsafe {
        if t.is_null() {
            return Ok(ptr::null_mut());
        }
        let loc = sift_r3_uniq_rel_locator(rel);
        let e = (sift_l0_hot_find(sift_r3_l0_hot_table_hot(t), &loc, part_id)).cast();
        hold(e)
    }
}
fn claim_held(t: *mut c_void, rel: *mut HostRel, part_id: u64) -> Result<*mut c_void, SiftError> {
    unsafe {
        let loc = sift_r3_uniq_rel_locator(rel);
        let e = (sift_l0_hot_claim(sift_r3_l0_hot_table_hot(t), &loc, part_id)).cast();
        hold(e)
    }
}
fn hot_entry(
    t: *mut c_void,
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    href: bool,
) -> Result<(Option<*mut c_void>, u32, u32), SiftError> {
    unsafe {
        let shm = find_held(t, rel, part_id)?;
        let dir = if !shm.is_null() {
            sift_r3_l0_shm_dir_blk(shm.cast_const().cast())
        } else {
            INVALID_BLOCK_NUMBER
        };
        fence(Ordering::Acquire);
        let miss = if dir == INVALID_BLOCK_NUMBER {
            SIFT_L0_NOT_HOT
        } else if (sift_r3_l0_shm_heapref(shm.cast_const().cast()) != 0) != href {
            SIFT_L0_OTHER_KIND
        } else {
            let mut entry = [0u64; 24];
            let mut matches = false;
            if let Err(e) = sift_pg_base::host_result!(sift_r3_l0_manifest_route_check_try(
                rel,
                part_id,
                key_lo,
                key_hi,
                entry.as_mut_ptr().cast(),
                &mut matches
            )) {
                unhold(shm);
                return Err(e);
            }
            if matches {
                return Ok((Some(shm), dir, 0));
            }
            SIFT_L0_HOT_MOVED
        };
        if !shm.is_null() {
            unhold(shm);
        }
        Ok((None, dir, miss))
    }
}
unsafe extern "C" fn count_rows_cb(ctx: *mut c_void, _blk: u32, pg: *const c_char) {
    let (_lsn, _lower, ptype, is_dir, prows, _nrecs, _max_xid) = unsafe { read_hot_page_info(pg) };
    unsafe {
        if ptype == SIFT_PT_L0_SLAB && !is_dir {
            *ctx.cast::<u64>() += prows as u64;
        }
    }
}
unsafe extern "C" fn add_stamp_cb(ctx: *mut c_void, _blk: u32, pg: *const c_char) {
    let (lsn, _lower, ptype, is_dir, prows, _nrecs, max_xid) = unsafe { read_hot_page_info(pg) };
    unsafe {
        let st = &mut *ctx.cast::<CChainStamp>();
        st.lsn = st.lsn.wrapping_add(lsn);
        st.pages = st.pages.wrapping_add(1);
        if ptype != SIFT_PT_L0_SLAB || is_dir {
            return;
        }
        st.count = st.count.wrapping_add(prows as u64);
        let mx_p = (st as *mut CChainStamp).byte_add(24).cast::<u64>();
        if *mx_p == 0 || max_xid > *mx_p {
            *mx_p = max_xid;
        }
    }
}
pub(crate) fn lock_range_impl(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    entry_out: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        let mut got = false;
        let mut eb = SiftErrBuf::default();
        let rc = sift_r3_l0_part_lock_acquire_try(
            rel,
            part_id,
            PART_LOCK_CHANGE,
            false,
            &mut got,
            &mut eb,
        );
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        let mut ok = false;
        let rc = sift_r3_l0_manifest_route_check_try(
            rel, part_id, key_lo, key_hi, entry_out, &mut ok, &mut eb,
        );
        if rc != SiftStatus::Ok {
            sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE);
            return Err(err_from_buf(rc, &eb));
        }
        if !ok {
            sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE);
        }
        Ok(ok)
    }
}
pub(crate) fn hot_flush_impl(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    anchor: u32,
    started: *const u64,
) -> Result<bool, SiftError> {
    unsafe {
        let t = sift_r3_l0_hot_table_try_c();
        let shm = if !t.is_null() {
            claim_held(t, rel, part_id)?
        } else {
            ptr::null_mut()
        };
        if shm.is_null() && !started.is_null() && !t.is_null() {
            return Ok(false);
        }
        let mut admitted = false;
        let mut has_part = false;
        let mut part: CPartDesc = FromZeros::new_zeroed();
        let mut eb = SiftErrBuf::default();
        let rc = {
            let __a = SiftR3L0HotFlushBodyTryArgs::new(
                anchor,
                started,
                &mut admitted,
                &mut has_part,
                &mut part,
                &mut eb,
            );
            sift_r3_l0_hot_flush_body_try(t, shm.cast(), rel, part_id, key_lo, spec, __a)
        };
        if !shm.is_null() {
            unhold(shm);
        }
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        if admitted {
            let lvl = *pd_level_mut(&mut part);
            let rc = sift_r3_l0_hot_flush_post_try(rel, part_id, has_part, lvl, &mut eb);
            sift_pg_base::pg::error::check_status(rc, &eb)?;
        }
        Ok(admitted)
    }
}
pub unsafe fn sift_r3_l0_slab_is_dir(
    rel: *mut HostRel,
    _part_id: u64,
    blk: u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_l0_hot_is_dir_try(rel, blk, out) }?;
    Ok(())
}
pub unsafe fn sift_r3_l0_dir_pages(
    rel: *mut HostRel,
    part_id: u64,
    anchor: u32,
    visit: unsafe extern "C" fn(*mut c_void, u32, *const c_char),
    ctx: *mut c_void,
) -> Result<(), SiftError> {
    unsafe { sift_r3_l0_hot_scan_dir_try(rel, part_id, anchor, Some(visit), None, ctx) }?;
    Ok(())
}
pub unsafe fn sift_r3_l0_slab_units(
    rel: *mut HostRel,
    part_id: u64,
    anchor: u32,
    visit: unsafe extern "C" fn(*mut c_void, u32),
    ctx: *mut c_void,
) -> Result<(), SiftError> {
    unsafe { sift_r3_l0_hot_scan_dir_try(rel, part_id, anchor, None, Some(visit), ctx) }?;
    Ok(())
}
unsafe fn scan_dir_with_cb<T: Default>(
    rel: *mut HostRel,
    part_id: u64,
    anchor: u32,
    cb: unsafe extern "C" fn(*mut c_void, u32, *const c_char),
) -> Result<T, SiftError> {
    let mut acc = T::default();
    unsafe {
        sift_r3_l0_hot_scan_dir_try(rel, part_id, anchor, Some(cb), None, (&raw mut acc).cast())
    }?;
    Ok(acc)
}
pub unsafe fn sift_r3_l0_dir_rows(
    rel: *mut HostRel,
    part_id: u64,
    anchor: u32,
    out: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let rows: u64 = scan_dir_with_cb(rel, part_id, anchor, count_rows_cb)?;
        *out = rows;
        Ok(())
    }
}
pub unsafe fn sift_r3_l0_dir_stamp(
    rel: *mut HostRel,
    part_id: u64,
    anchor: u32,
    out: *mut CChainStamp,
) -> Result<(), SiftError> {
    unsafe {
        let st: CChainStamp = scan_dir_with_cb(rel, part_id, anchor, add_stamp_cb)?;
        *out = st;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftR3L0SettleArgs<'a0, 'a1> {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub key_lo: *const u8,
    pub e: *const c_void,
    pub href: bool,
    pub busy: bool,
    pub out: &'a0 mut i32,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_r3_l0_settle(
    SiftR3L0SettleArgs {
        rel,
        part_id,
        key_lo,
        e,
        href,
        busy,
        out,
        err,
    }: SiftR3L0SettleArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let t = sift_r3_l0_hot_table_try_c();
            if t.is_null() {
                *out = SIFT_L0_COLD;
                return Ok(());
            }
            let (mut is_dir, mut other_kind, mut l0_head) = (false, false, INVALID_BLOCK_NUMBER);
            let mut tv = [0u64; 36];
            sift_r3_l0_hot_peek_head_try(SiftR3L0HotPeekHeadTryArgs {
                rel,
                entry: e.cast(),
                part_id,
                href,
                is_dir_out: &mut is_dir,
                other_kind_out: &mut other_kind,
                l0_head_out: &mut l0_head,
                tv_buf: tv.as_mut_ptr().cast(),
            })?;
            if other_kind || (!is_dir && !sift_r3_l0_hot_partition_is_hot(rel, part_id, busy)) {
                *out = SIFT_L0_COLD;
                return Ok(());
            }
            let shm = claim_held(t, rel, part_id)?;
            if shm.is_null() {
                *out = if is_dir {
                    SIFT_L0_REFUSED
                } else {
                    SIFT_L0_COLD
                };
                return Ok(());
            }
            let result = sift_pg_base::guard::call_host(|__err| {
                sift_r3_l0_hot_settle_body_try(SiftR3L0HotSettleBodyTryArgs {
                    rel,
                    t,
                    shm: shm.cast(),
                    entry: e.cast(),
                    part_id,
                    key_lo,
                    href,
                    is_dir,
                    l0_head,
                    tv_buf: tv.as_ptr().cast(),
                    err: __err,
                })
            });
            unhold(shm);
            if let Err(error) = result {
                sift_r3_l0_fsm_note_orphans(rel);
                return Err(error);
            }
            *out = SIFT_L0_HOT;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_l0_hot_active(rel: *mut HostRel, part_id: u64) -> bool {
    unsafe {
        let t = sift_r3_l0_hot_table_try_c();
        let Ok(shm) = find_held(t, rel, part_id) else {
            return false;
        };
        if shm.is_null() {
            return false;
        }
        let active = sift_r3_l0_shm_dir_blk(shm.cast_const().cast()) != INVALID_BLOCK_NUMBER;
        unhold(shm);
        active
    }
}
unsafe fn hot_write_guarded(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    href: bool,
    bounds: *const CL0Bounds,
    applied: *mut u32,
    out: *mut u32,
    write_fn: impl FnOnce(*mut c_void, *mut c_void, u32, u32, &mut SiftErrBuf) -> SiftStatus,
) -> Result<(), SiftError> {
    unsafe {
        *applied = 0;
        let t = sift_r3_l0_hot_table_try_c();
        let (shm_opt, dir, miss) = hot_entry(t, rel, part_id, key_lo, key_hi, href)?;
        let Some(shm) = shm_opt else {
            *out = miss;
            return Ok(());
        };
        let widened = match hot_widen_bounds_impl(rel, part_id, key_lo, key_hi, dir, bounds) {
            Ok(v) => v,
            Err(e) => {
                unhold(shm);
                return Err(e);
            }
        };
        if !widened {
            unhold(shm);
            *out = SIFT_L0_GC_STALE;
            return Ok(());
        }
        let shard = sift_r3_l0_hot_my_shard();
        let res = host_result!(write_fn(t, shm, shard, dir));
        unhold(shm);
        res
    }
}
#[derive(Debug)]
pub struct SiftR3L0HotRefsArgs {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub key_lo: *const u8,
    pub key_hi: *const u8,
    pub refs: *const CL0HeapRef,
    pub n: u32,
    pub bounds: *const CL0Bounds,
    pub applied: *mut u32,
    pub out: *mut u32,
}
pub unsafe fn sift_r3_l0_hot_refs(
    SiftR3L0HotRefsArgs {
        rel,
        part_id,
        key_lo,
        key_hi,
        refs,
        n,
        bounds,
        applied,
        out,
    }: SiftR3L0HotRefsArgs,
) -> Result<(), SiftError> {
    unsafe {
        hot_write_guarded(
            rel,
            part_id,
            key_lo,
            key_hi,
            true,
            bounds,
            applied,
            out,
            |t, shm, shard, dir, eb| {
                sift_r3_l0_hot_write_refs_try(SiftR3L0HotWriteRefsTryArgs {
                    t,
                    shm,
                    rel,
                    part_id,
                    key_lo,
                    shard,
                    dir,
                    refs,
                    n,
                    applied,
                    res_out: out,
                    err: eb,
                })
            },
        )
    }
}
#[derive(Debug)]
pub struct SiftR3L0HotBatchesArgs {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub key_lo: *const u8,
    pub key_hi: *const u8,
    pub recs: *const *const c_void,
    pub nrecs: u32,
    pub bounds: *const CL0Bounds,
    pub applied: *mut u32,
    pub committed: *mut bool,
    pub out: *mut u32,
}
pub unsafe fn sift_r3_l0_hot_batches(
    SiftR3L0HotBatchesArgs {
        rel,
        part_id,
        key_lo,
        key_hi,
        recs,
        nrecs,
        bounds,
        applied,
        committed,
        out,
    }: SiftR3L0HotBatchesArgs,
) -> Result<(), SiftError> {
    unsafe {
        hot_write_guarded(
            rel,
            part_id,
            key_lo,
            key_hi,
            false,
            bounds,
            applied,
            out,
            |t, shm, shard, dir, eb| {
                sift_r3_l0_hot_write_batches_try(SiftR3L0HotWriteBatchesTryArgs {
                    t,
                    shm,
                    rel,
                    part_id,
                    key_lo,
                    shard,
                    dir,
                    recs,
                    nrecs,
                    applied,
                    committed,
                    res_out: out,
                    err: eb,
                })
            },
        )
    }
}
pub unsafe fn sift_r3_l0_lock_busy(
    rel: *mut HostRel,
    part_id: u64,
    out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut got = false;
        let mut eb = SiftErrBuf::default();
        let rc = sift_r3_l0_part_lock_acquire_try(
            rel,
            part_id,
            PART_LOCK_CHANGE,
            true,
            &mut got,
            &mut eb,
        );
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        if got {
            sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE);
        }
        *out = !got;
        Ok(())
    }
}
pub unsafe fn sift_r3_l0_lock_range(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    entry_out: *mut c_void,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { *out = lock_range_impl(rel, part_id, key_lo, key_hi, entry_out)? };
    Ok(())
}
pub unsafe fn sift_r3_l0_hot_test_hold_fatal(
    rel: *mut HostRel,
    part_id: u64,
) -> Result<(), SiftError> {
    unsafe {
        let t = sift_r3_l0_hot_table_try_c();
        let shm = if !t.is_null() {
            claim_held(t, rel, part_id)?
        } else {
            ptr::null_mut()
        };
        if shm.is_null() {
            return Err(SiftError::invalid(format!(
                "sift: no entry of the hot partitions for partition {part_id}"
            )));
        }
        sift_r3_l0_hot_test_fatal_try(part_id)?;
        Ok(())
    }
}
pub unsafe fn sift_r3_l0_hot_test_draining(
    rel: *mut HostRel,
    part_id: u64,
    anchor: u32,
    out: &mut u32,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    let rc = unsafe { sift_r3_l0_hot_test_draining_try(rel, part_id, anchor, out, &mut eb) };
    sift_pg_base::pg::error::check_status(rc, &eb)?;
    Ok(())
}
pub unsafe fn sift_r3_l0_hot_test_promote(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    href: bool,
    out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let pid = pe_part_id(part.cast());
        let mut e = [0u64; 24];
        if !lock_range_impl(
            rel,
            pid,
            pe_key_lo(part.cast()),
            pe_key_hi(part.cast()),
            e.as_mut_ptr().cast(),
        )? {
            *out = false;
            return Ok(());
        }
        let ep = e.as_ptr().cast::<u8>();
        let epid = pe_part_id(ep);
        let mut route = SIFT_L0_COLD;
        let mut eb = SiftErrBuf::default();
        for _ in 0..SIFT_COMB_HOT_STREAK {
            if route == SIFT_L0_HOT {
                break;
            }
            let rc = sift_r3_l0_settle(SiftR3L0SettleArgs {
                rel,
                part_id: epid,
                key_lo: pe_key_lo(ep),
                e: e.as_ptr().cast(),
                href,
                busy: true,
                out: &mut route,
                err: &mut eb,
            });
            if rc != SiftStatus::Ok {
                sift_r3_l0_part_lock_release(rel, epid, PART_LOCK_CHANGE);
                return Err(err_from_buf(rc, &eb));
            }
        }
        sift_r3_l0_part_lock_release(rel, epid, PART_LOCK_CHANGE);
        *out = route == SIFT_L0_HOT;
        Ok(())
    }
}
pub unsafe fn sift_l0_hot_test_holders(rel: *mut HostRel, part_id: u64) -> u32 {
    unsafe {
        let t = sift_r3_l0_hot_table_try_c();
        let Ok(shm) = find_held(t, rel, part_id) else {
            return 0;
        };
        if shm.is_null() {
            return 0;
        }
        let n = sift_r3_l0_shm_active(shm.cast_const().cast()).saturating_sub(1);
        unhold(shm);
        n
    }
}

#[inline]
unsafe fn read_hot_page_info(pg: *const c_char) -> (u64, u16, u16, bool, u32, u16, u64) {
    let (mut lsn, mut lower, mut ptype, mut is_dir, mut prows, mut nrecs, mut max_xid) =
        (0, 0, 0, false, 0, 0, 0);
    unsafe {
        sift_r3_l0_hot_page_info(
            pg,
            &mut lsn,
            &mut lower,
            &mut ptype,
            &mut is_dir,
            &mut prows,
            SiftR3L0HotPageInfoArgs::new(&mut nrecs, &mut max_xid),
        );
    }
    (lsn, lower, ptype, is_dir, prows, nrecs, max_xid)
}
