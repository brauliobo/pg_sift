//! Live C-ABI cutover replacing `src/col/f2/l0/hot/{table,read,promote,write,flush}.c`.

use core::cell::RefCell;
use core::ffi::{c_char, c_void};
use core::ptr;
use core::sync::atomic::{Ordering, fence};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::CPartDesc;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::pd_level_mut;
use crate::r3_f2_gp_ffi::l0_ffi::slab_flush::hot_widen_bounds_impl;
use crate::r3_f2_gp_ffi::l0_ffi::{
    CL0Bounds, INVALID_BLOCK_NUMBER, SIFT_COMB_HOT_STREAK, SIFT_L0_COLD, SIFT_L0_GC_STALE,
    SIFT_L0_HOT, SIFT_L0_HOT_MOVED, SIFT_L0_NOT_HOT, SIFT_L0_OTHER_KIND, SIFT_L0_REFUSED,
    SIFT_PT_L0_SLAB, sift_l0_hot_claim, sift_l0_hot_find, sift_l0_hot_unpin,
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
use crate::r3_f2_gp_ffi::uniq_ffi::{
    CChainStamp, CL0HeapRef, pe_key_hi, pe_key_lo, pe_part_id, sift_r3_uniq_rel_locator,
};
use crate::r3_f2_gp_ffi::{corrupt_err, err_from_buf};

const HELD_MAX: usize = 8;
#[allow(unused_imports)]
use crate::f2::consts::PART_LOCK_CHANGE;

thread_local! {
    static HELD: RefCell<Vec<*mut c_void>> = const { RefCell::new(Vec::new()) };
}

fn release_unpin(e: *mut c_void) {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_l0_hot_unpin(e.cast()) };
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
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

fn find_held(t: *mut c_void, rel: *mut c_void, part_id: u64) -> Result<*mut c_void, SiftError> {
    if t.is_null() {
        return Ok(ptr::null_mut());
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let loc = unsafe { sift_r3_uniq_rel_locator(rel) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let e = unsafe { sift_l0_hot_find(sift_r3_l0_hot_table_hot(t), &loc, part_id) }.cast();
    hold(e)
}

fn claim_held(t: *mut c_void, rel: *mut c_void, part_id: u64) -> Result<*mut c_void, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let loc = unsafe { sift_r3_uniq_rel_locator(rel) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let e = unsafe { sift_l0_hot_claim(sift_r3_l0_hot_table_hot(t), &loc, part_id) }.cast();
    hold(e)
}

fn hot_entry(
    t: *mut c_void,
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    href: bool,
) -> Result<(Option<*mut c_void>, u32, u32), SiftError> {
    let shm = find_held(t, rel, part_id)?;
    let dir = if !shm.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_l0_shm_dir_blk(shm) }
    } else {
        INVALID_BLOCK_NUMBER
    };
    fence(Ordering::Acquire);
    let miss = if dir == INVALID_BLOCK_NUMBER {
        SIFT_L0_NOT_HOT
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    } else if (unsafe { sift_r3_l0_shm_heapref(shm) } != 0) != href {
        SIFT_L0_OTHER_KIND
    } else {
        let mut entry = [0u64; 24];
        let mut matches = false;
        if let Err(e) = crate::guard::host_try(|eb| {
            // SAFETY: checks manifest route under `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_l0_manifest_route_check_try(
                    rel,
                    part_id,
                    key_lo,
                    key_hi,
                    entry.as_mut_ptr().cast(),
                    &mut matches,
                    eb,
                )
            }
        }) {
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

unsafe extern "C" fn count_rows_cb(ctx: *mut c_void, _blk: u32, pg: *const c_char) {
    let (mut lsn, mut lower, mut ptype, mut is_dir, mut prows, mut nrecs, mut max_xid) =
        (0, 0, 0, false, 0, 0, 0);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_r3_l0_hot_page_info(
            pg,
            &mut lsn,
            &mut lower,
            &mut ptype,
            &mut is_dir,
            &mut prows,
            &mut nrecs,
            &mut max_xid,
        );
        if ptype == SIFT_PT_L0_SLAB && !is_dir {
            *ctx.cast::<u64>() += prows as u64;
        }
    }
}

unsafe extern "C" fn add_stamp_cb(ctx: *mut c_void, _blk: u32, pg: *const c_char) {
    let (mut lsn, mut lower, mut ptype, mut is_dir, mut prows, mut nrecs, mut max_xid) =
        (0, 0, 0, false, 0, 0, 0);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_r3_l0_hot_page_info(
            pg,
            &mut lsn,
            &mut lower,
            &mut ptype,
            &mut is_dir,
            &mut prows,
            &mut nrecs,
            &mut max_xid,
        );
        let st = &mut *ctx.cast::<CChainStamp>();
        st.lsn = st.lsn.wrapping_add(lsn);
        st.pages = st.pages.wrapping_add(1);
        if ptype != SIFT_PT_L0_SLAB || is_dir {
            return;
        }
        st.count = st.count.wrapping_add(prows as u64);
        // max_xid is at offset 24 of CChainStamp (which is _pad[1..3] -> u64 at offset 24)
        let mx_p = (st as *mut CChainStamp).cast::<u8>().add(24).cast::<u64>();
        if *mx_p == 0 || max_xid > *mx_p {
            *mx_p = max_xid;
        }
    }
}

pub(crate) fn lock_range_impl(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    entry_out: *mut c_void,
) -> Result<bool, SiftError> {
    let mut got = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rc = unsafe {
        sift_r3_l0_part_lock_acquire_try(rel, part_id, PART_LOCK_CHANGE, false, &mut got, &mut eb)
    };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    let mut ok = false;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rc = unsafe {
        sift_r3_l0_manifest_route_check_try(
            rel, part_id, key_lo, key_hi, entry_out, &mut ok, &mut eb,
        )
    };
    if rc != SiftStatus::Ok {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE) };
        return Err(err_from_buf(rc, &eb));
    }
    if !ok {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE) };
    }
    Ok(ok)
}

pub(crate) fn hot_flush_impl(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    spec: *const c_void,
    anchor: u32,
    started: *const u64,
) -> Result<bool, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let t = unsafe { sift_r3_l0_hot_table_try_c() };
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
    // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
    let mut part: CPartDesc = unsafe { core::mem::zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rc = unsafe {
        sift_r3_l0_hot_flush_body_try(
            t,
            shm,
            rel,
            part_id,
            key_lo,
            spec,
            anchor,
            started,
            &mut admitted,
            &mut has_part,
            &mut part,
            &mut eb,
        )
    };
    if !shm.is_null() {
        unhold(shm);
    }
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    if admitted {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let lvl = unsafe { *pd_level_mut(&mut part) };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0_hot_flush_post_try(rel, part_id, has_part, lvl, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
    }
    Ok(admitted)
}

// ---- Exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_slab_is_dir(
    rel: *mut c_void,
    _part_id: u64,
    blk: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0_hot_is_dir_try(rel, blk, out, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_dir_pages(
    rel: *mut c_void,
    part_id: u64,
    anchor: u32,
    visit: unsafe extern "C" fn(*mut c_void, u32, *const c_char),
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_l0_hot_scan_dir_try(rel, part_id, anchor, Some(visit), None, ctx, &mut eb)
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_slab_units(
    rel: *mut c_void,
    part_id: u64,
    anchor: u32,
    visit: unsafe extern "C" fn(*mut c_void, u32),
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_l0_hot_scan_dir_try(rel, part_id, anchor, None, Some(visit), ctx, &mut eb)
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

unsafe fn scan_dir_with_cb<T: Default>(
    rel: *mut c_void,
    part_id: u64,
    anchor: u32,
    cb: unsafe extern "C" fn(*mut c_void, u32, *const c_char),
) -> Result<T, SiftError> {
    let mut acc = T::default();
    crate::guard::host_try(|eb| {
        // SAFETY: scans directory with `cb` into `acc` under `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_l0_hot_scan_dir_try(
                rel,
                part_id,
                anchor,
                Some(cb),
                None,
                (&raw mut acc).cast(),
                eb,
            )
        }
    })?;
    Ok(acc)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_dir_rows(
    rel: *mut c_void,
    part_id: u64,
    anchor: u32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: scans directory row counts.
        let rows: u64 = unsafe { scan_dir_with_cb(rel, part_id, anchor, count_rows_cb)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = rows };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_dir_stamp(
    rel: *mut c_void,
    part_id: u64,
    anchor: u32,
    out: *mut CChainStamp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: scans directory chain stamp.
        let st: CChainStamp = unsafe { scan_dir_with_cb(rel, part_id, anchor, add_stamp_cb)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = st };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_settle(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    e: *const c_void,
    href: bool,
    busy: bool,
    out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let t = unsafe { sift_r3_l0_hot_table_try_c() };
        if t.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = SIFT_L0_COLD };
            return Ok(());
        }
        let mut is_dir = false;
        let mut other_kind = false;
        let mut l0_head = INVALID_BLOCK_NUMBER;
        let mut tv = [0u64; 36];
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_l0_hot_peek_head_try(
                rel,
                e,
                part_id,
                href,
                &mut is_dir,
                &mut other_kind,
                &mut l0_head,
                tv.as_mut_ptr().cast(),
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if other_kind
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            || (!is_dir && !unsafe { sift_r3_l0_hot_partition_is_hot(rel, part_id, busy) })
        {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = SIFT_L0_COLD };
            return Ok(());
        }
        let shm = claim_held(t, rel, part_id)?;
        if shm.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *out = if is_dir {
                    SIFT_L0_REFUSED
                } else {
                    SIFT_L0_COLD
                }
            };
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_l0_hot_settle_body_try(
                rel,
                t,
                shm,
                e,
                part_id,
                key_lo,
                href,
                is_dir,
                l0_head,
                tv.as_ptr().cast(),
                &mut eb,
            )
        };
        unhold(shm);
        if rc != SiftStatus::Ok {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_l0_fsm_note_orphans(rel) };
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = SIFT_L0_HOT };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_hot_active(rel: *mut c_void, part_id: u64) -> bool {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let t = unsafe { sift_r3_l0_hot_table_try_c() };
    let Ok(shm) = find_held(t, rel, part_id) else {
        return false;
    };
    if shm.is_null() {
        return false;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let active = unsafe { sift_r3_l0_shm_dir_blk(shm) } != INVALID_BLOCK_NUMBER;
    unhold(shm);
    active
}

#[allow(clippy::too_many_arguments)]
unsafe fn hot_write_guarded(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    href: bool,
    bounds: *const CL0Bounds,
    applied: *mut u32,
    out: *mut u32,
    write_fn: impl FnOnce(*mut c_void, *mut c_void, u32, u32, *mut SiftErrBuf) -> SiftStatus,
) -> Result<(), SiftError> {
    // SAFETY: `applied` and `out` are writable per caller contract.
    unsafe { *applied = 0 };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let t = unsafe { sift_r3_l0_hot_table_try_c() };
    let (shm_opt, dir, miss) = hot_entry(t, rel, part_id, key_lo, key_hi, href)?;
    let Some(shm) = shm_opt else {
        // SAFETY: `out` is writable.
        unsafe { *out = miss };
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
        // SAFETY: `out` is writable.
        unsafe { *out = SIFT_L0_GC_STALE };
        return Ok(());
    }
    // SAFETY: reads current backend's shard index.
    let shard = unsafe { sift_r3_l0_hot_my_shard() };
    let res = crate::guard::host_try(|eb| write_fn(t, shm, shard, dir, eb));
    unhold(shm);
    res
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_l0_hot_refs(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    refs: *const CL0HeapRef,
    n: u32,
    bounds: *const CL0Bounds,
    applied: *mut u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: writes hot heap-refs via guarded helper.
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
                    sift_r3_l0_hot_write_refs_try(
                        t, shm, rel, part_id, key_lo, shard, dir, refs, n, applied, out, eb,
                    )
                },
            )
        }
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_l0_hot_batches(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    recs: *const *const c_void,
    nrecs: u32,
    bounds: *const CL0Bounds,
    applied: *mut u32,
    committed: *mut bool,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: writes hot batches via guarded helper.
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
                    sift_r3_l0_hot_write_batches_try(
                        t, shm, rel, part_id, key_lo, shard, dir, recs, nrecs, applied, committed,
                        out, eb,
                    )
                },
            )
        }
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_lock_busy(
    rel: *mut c_void,
    part_id: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut got = false;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_l0_part_lock_acquire_try(
                rel,
                part_id,
                PART_LOCK_CHANGE,
                true,
                &mut got,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if got {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE) };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = !got };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_lock_range(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    entry_out: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = lock_range_impl(rel, part_id, key_lo, key_hi, entry_out)? };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_hot_test_hold_fatal(
    rel: *mut c_void,
    part_id: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let t = unsafe { sift_r3_l0_hot_table_try_c() };
        let shm = if !t.is_null() {
            claim_held(t, rel, part_id)?
        } else {
            ptr::null_mut()
        };
        if shm.is_null() {
            return Err(SiftError::InvalidParam {
                msg: format!("sift: no entry of the hot partitions for partition {part_id}"),
            });
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0_hot_test_fatal_try(part_id, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_hot_test_draining(
    rel: *mut c_void,
    part_id: u64,
    anchor: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0_hot_test_draining_try(rel, part_id, anchor, out, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_hot_test_promote(
    rel: *mut c_void,
    part: *const c_void,
    href: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let pid = pe_part_id(part.cast());
        let mut e = [0u64; 24];
        if !lock_range_impl(
            rel,
            pid,
            pe_key_lo(part.cast()),
            pe_key_hi(part.cast()),
            e.as_mut_ptr().cast(),
        )? {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = false };
            return Ok(());
        }
        let ep = e.as_ptr().cast::<u8>();
        let epid = pe_part_id(ep);
        let mut route = SIFT_L0_COLD;
        let mut eb = SiftErrBuf::zeroed();
        for _ in 0..SIFT_COMB_HOT_STREAK {
            if route == SIFT_L0_HOT {
                break;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_l0_settle(
                    rel,
                    epid,
                    pe_key_lo(ep),
                    e.as_ptr().cast(),
                    href,
                    true,
                    &mut route,
                    &mut eb,
                )
            };
            if rc != SiftStatus::Ok {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_l0_part_lock_release(rel, epid, PART_LOCK_CHANGE) };
                return Err(err_from_buf(rc, &eb));
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_r3_l0_part_lock_release(rel, epid, PART_LOCK_CHANGE);
            *out = route == SIFT_L0_HOT;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_hot_test_holders(rel: *mut c_void, part_id: u64) -> u32 {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let t = unsafe { sift_r3_l0_hot_table_try_c() };
    let Ok(shm) = find_held(t, rel, part_id) else {
        return 0;
    };
    if shm.is_null() {
        return 0;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let n = unsafe { sift_r3_l0_shm_active(shm) }.saturating_sub(1);
    unhold(shm);
    n
}
