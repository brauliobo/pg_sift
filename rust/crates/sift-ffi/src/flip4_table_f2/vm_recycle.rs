//! Live C-ABI vblock recycling SHM orchestration, backed by `#![forbid(unsafe_code)]`
//! `sift_table_f2::vm::recycle`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_shm::RelFileLocator;
use sift_table_f2::vm::recycle::{ActiveResvTracker, vm_recycle_compute_gaps, vm_recycle_hash64};
pub use sift_table_f2::vm::recycle::{
    SIFT_VBLK_MAX_RESV, SIFT_VBLK_RUNS_PER_REL, ShmVblkRelPool as CSiftVblkRelPool,
    ShmVblkResv as CSiftVblkResv, ShmVblkRun as CSiftVblkRun,
};
pub use sift_table_f2::vm::state::VmClearRange as CSiftVmClearRange;

use crate::flip4_table_f2::vm_clear_orphan::sift_tbl_vm_clear_ranges;
use crate::guard::opt_slice;
use crate::r3_tbl2_ffi::INVALID_BLOCK_NUMBER;
use crate::tbc_rest_ffi::shm_tid::sift_rs_shm_tid_lease_floor;
use crate::tbc_rest_ffi::tbl_vm_lease::sift_tbl_vm_active;

thread_local! {
    static ACTIVE_RESV: RefCell<ActiveResvTracker> = RefCell::new(ActiveResvTracker::default());
}

use crate::r3_tbl2_ffi::pg_leaf::vm::{
    vmr_attach as sift_pg_vmr_attach, vmr_delete as sift_pg_vmr_delete,
    vmr_delete_db as sift_pg_vmr_delete_db, vmr_lookup_copy as sift_pg_vmr_lookup_copy,
    vmr_mutate as sift_pg_vmr_mutate, vmr_register_exit as sift_pg_vmr_register_exit,
    vmr_register_invalidators as sift_pg_vmr_register_invalidators,
    vmr_rel_loc_temp as sift_pg_vmr_rel_loc_temp,
};

/* ---- Plain Rust helpers (also used by `tests/flip4_table_f2_ffi.rs`) ---- */

/// # Safety
/// `loc` must be null or valid.
pub unsafe fn sift_rs_vm_recycle_hash64(loc: *const RelFileLocator) -> u64 {
    // SAFETY: caller guarantees `loc` is valid when non-null.
    unsafe { loc.as_ref() }.map_or(0, |&l| vm_recycle_hash64(l))
}

/// # Safety
/// `p` and output pointers must be valid.
pub unsafe fn sift_rs_vm_recycle_pool_pop(
    p: *mut CSiftVblkRelPool,
    want: u64,
    min_want: u64,
    out_blk: *mut u32,
    take_out: *mut u32,
    token_out: *mut u64,
) {
    // SAFETY: caller holds SHM dhash shard lock over `p` and guarantees output pointers are writable.
    unsafe {
        let (blk, take, tok) = p
            .as_mut()
            .map_or((u32::MAX, 0, 0), |pool| pool.pop_lowest(want, min_want));
        *out_blk = blk;
        *take_out = take;
        *token_out = tok;
    }
}

/// # Safety
/// `p` must point to a shard-locked `CSiftVblkRelPool`.
pub unsafe fn sift_rs_vm_recycle_pool_confirm(p: *mut CSiftVblkRelPool, token: u64) {
    // SAFETY: caller holds SHM dhash shard lock over `p`.
    if let Some(pool) = unsafe { p.as_mut() } {
        pool.confirm_resv(token);
    }
}

/// # Safety
/// `p` must point to a shard-locked `CSiftVblkRelPool`; `gaps` readable for `ngaps`.
pub unsafe fn sift_rs_vm_recycle_pool_push_batch(
    p: *mut CSiftVblkRelPool,
    pop_gen_start: u64,
    gaps: *const CSiftVmClearRange,
    ngaps: c_int,
) {
    if ngaps <= 0 {
        return;
    }
    // SAFETY: caller holds SHM dhash shard lock over `p` and guarantees `gaps` has `ngaps` items.
    let (Some(pool), slice) = (unsafe { (p.as_mut(), opt_slice(gaps, ngaps as usize)) }) else {
        return;
    };
    pool.push_batch(pop_gen_start, slice);
}

/// # Safety
/// `snap` and `floor` must be valid pointers.
pub unsafe fn sift_rs_vm_recycle_resv_floor_snap(snap: *const CSiftVblkRelPool, floor: *mut u64) {
    // SAFETY: caller guarantees `snap` and `floor` are valid when non-null.
    if let (Some(pool), Some(f)) = unsafe { (snap.as_ref(), floor.as_mut()) } {
        *f = pool.clamp_resv_floor(*f);
    }
}

/// # Safety
/// `occ` must have `nocc` readable items; `snap` may be null; `flush_cb` must not longjmp.
pub unsafe fn sift_rs_vm_recycle_compute_gaps(
    limit: u64,
    occ: *const CSiftVmClearRange,
    nocc: c_int,
    snap: *const CSiftVblkRelPool,
    flush_ctx: *mut c_void,
    flush_cb: unsafe extern "C" fn(ctx: *mut c_void, gaps: *mut CSiftVmClearRange, ngaps: c_int),
) {
    // SAFETY: caller guarantees `occ` has `nocc` items when `nocc > 0` and `snap` is null or valid.
    let (occ_slice, snap_ref) = unsafe { (opt_slice(occ, nocc.max(0) as usize), snap.as_ref()) };
    vm_recycle_compute_gaps(limit, occ_slice, snap_ref, |batch| {
        // SAFETY: `flush_cb` is caller's non-longjmping batch callback.
        unsafe { flush_cb(flush_ctx, batch.as_mut_ptr(), batch.len() as c_int) };
    });
}

/// # Safety
/// `loc` must be a valid `RelFileLocator` pointer.
pub unsafe fn sift_rs_vm_resv_set(loc: *const RelFileLocator, token: u64) {
    // SAFETY: caller guarantees `loc` is valid when non-null.
    if let Some(&l) = unsafe { loc.as_ref() } {
        ACTIVE_RESV.with(|cell| cell.borrow_mut().set(l, token));
    }
}

/// # Safety
/// `loc` must be valid when non-null.
pub unsafe fn sift_rs_vm_resv_clear(loc: *const RelFileLocator, token: u64) {
    // SAFETY: caller guarantees `loc` is valid when non-null.
    let loc_opt = unsafe { loc.as_ref() }.copied();
    ACTIVE_RESV.with(|cell| cell.borrow_mut().clear(loc_opt, token));
}

pub fn sift_rs_vm_resv_clear_db(db: u32) {
    ACTIVE_RESV.with(|cell| cell.borrow_mut().clear_db(db));
}

/// # Safety
/// `loc_out` and `token_out` must be valid writable pointers.
pub unsafe fn sift_rs_vm_resv_take_exit(loc_out: *mut RelFileLocator, token_out: *mut u64) -> bool {
    let Some((loc, tok)) = ACTIVE_RESV.with(|cell| cell.borrow_mut().take_exit()) else {
        return false;
    };
    // SAFETY: caller guarantees output pointers are writable.
    unsafe {
        *loc_out = loc;
        *token_out = tok;
    }
    true
}

/* ---- Direct C-ABI exports (`sift_tbl_vm_recycle_*`) ---- */

struct PopArg {
    want: u64,
    min_want: u64,
    out: u32,
    take: u32,
    token: u64,
}

unsafe extern "C" fn pop_mutate_cb(val: *mut c_void, _created: bool, arg: *mut c_void) {
    // SAFETY: shard-locked pool pointer and caller's `PopArg`.
    unsafe {
        let a = &mut *arg.cast::<PopArg>();
        sift_rs_vm_recycle_pool_pop(
            val.cast(),
            a.want,
            a.min_want,
            &mut a.out,
            &mut a.take,
            &mut a.token,
        );
    }
}

unsafe extern "C" fn confirm_mutate_cb(val: *mut c_void, _created: bool, arg: *mut c_void) {
    // SAFETY: shard-locked pool pointer and caller's token pointer.
    unsafe { sift_rs_vm_recycle_pool_confirm(val.cast(), *arg.cast::<u64>()) };
}

unsafe extern "C" fn drain_mutate_cb(val: *mut c_void, _created: bool, _arg: *mut c_void) {
    // SAFETY: shard-locked pool pointer.
    unsafe { (*val.cast::<CSiftVblkRelPool>()).nruns = 0 };
}

struct PushBatchArg {
    pop_gen_start: u64,
    gaps: *const CSiftVmClearRange,
    ngaps: c_int,
}

unsafe extern "C" fn push_batch_mutate_cb(val: *mut c_void, _created: bool, arg: *mut c_void) {
    // SAFETY: shard-locked pool pointer and caller's `PushBatchArg`.
    unsafe {
        let a = &*arg.cast::<PushBatchArg>();
        sift_rs_vm_recycle_pool_push_batch(val.cast(), a.pop_gen_start, a.gaps, a.ngaps);
    }
}

/// Exit callback confirming any in-flight recycle reservation.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_vm_recycle_exit_cb() {
    let mut loc = RelFileLocator::default();
    let mut tok = 0u64;
    // SAFETY: stack outputs are valid.
    if unsafe { sift_rs_vm_resv_take_exit(&mut loc, &mut tok) } {
        // SAFETY: confirms reservation on exit.
        unsafe { sift_tbl_vm_recycle_confirm(&loc, tok) };
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_recycle_pop`.
///
/// # Safety
/// `rel` and `got` must be valid; `resv_token` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_recycle_pop(
    rel: *mut c_void,
    want: u64,
    min_want: u64,
    got: *mut u64,
    resv_token: *mut u64,
) -> u32 {
    // SAFETY: caller provides writable `got` and optional `resv_token`.
    unsafe {
        *got = 0;
        if !resv_token.is_null() {
            *resv_token = 0;
        }
    }
    let mut loc = RelFileLocator::default();
    // SAFETY: reads locator and temp flag.
    let is_temp = unsafe { sift_pg_vmr_rel_loc_temp(rel, &mut loc) };
    if want == 0 || is_temp || !unsafe { sift_pg_vmr_attach(false) } {
        return INVALID_BLOCK_NUMBER;
    }
    // SAFETY: ensures exit callback is registered once.
    unsafe { sift_pg_vmr_register_exit() };
    let mut arg = PopArg {
        want,
        min_want: min_want.max(1),
        out: INVALID_BLOCK_NUMBER,
        take: 0,
        token: 0,
    };
    let h = vm_recycle_hash64(loc);
    // SAFETY: mutates recycle pool under SHM dhash shard lock.
    unsafe {
        let _ = sift_pg_vmr_mutate(&loc, h, false, pop_mutate_cb, (&raw mut arg).cast());
    }
    if arg.out != INVALID_BLOCK_NUMBER && arg.take > 0 {
        ACTIVE_RESV.with(|c| c.borrow_mut().set(loc, arg.token));
        // SAFETY: caller provides writable outputs.
        unsafe {
            if !resv_token.is_null() {
                *resv_token = arg.token;
            }
            *got = u64::from(arg.take);
        }
    }
    arg.out
}

/// Direct C-ABI entrypoint `sift_tbl_vm_recycle_confirm`.
///
/// # Safety
/// `loc` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_recycle_confirm(
    loc: *const RelFileLocator,
    mut resv_token: u64,
) {
    if resv_token == 0 || loc.is_null() {
        return;
    }
    // SAFETY: `loc` is valid; clears active resv and confirms in SHM.
    unsafe {
        sift_rs_vm_resv_clear(loc, resv_token);
        if !sift_pg_vmr_attach(false) {
            return;
        }
        let h = vm_recycle_hash64(*loc);
        let _ = sift_pg_vmr_mutate(
            loc,
            h,
            false,
            confirm_mutate_cb,
            (&raw mut resv_token).cast(),
        );
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_recycle_gen`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_recycle_gen(rel: *mut c_void) -> u64 {
    let mut loc = RelFileLocator::default();
    // SAFETY: reads locator and SHM snapshot.
    unsafe {
        if sift_pg_vmr_rel_loc_temp(rel, &mut loc) || !sift_pg_vmr_attach(false) {
            return 0;
        }
        let mut snap = core::mem::MaybeUninit::<CSiftVblkRelPool>::zeroed();
        if !sift_pg_vmr_lookup_copy(&loc, vm_recycle_hash64(loc), snap.as_mut_ptr()) {
            return 0;
        }
        snap.assume_init().pop_gen
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_recycle_drain_runs`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_recycle_drain_runs(rel: *mut c_void) {
    let mut loc = RelFileLocator::default();
    // SAFETY: drains runs under SHM dhash shard lock.
    unsafe {
        if sift_pg_vmr_rel_loc_temp(rel, &mut loc) || !sift_pg_vmr_attach(false) {
            return;
        }
        let _ = sift_pg_vmr_mutate(
            &loc,
            vm_recycle_hash64(loc),
            false,
            drain_mutate_cb,
            ptr::null_mut(),
        );
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_recycle_resv_floor`.
///
/// # Safety
/// `rel` and `floor` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_recycle_resv_floor(rel: *mut c_void, floor: *mut u64) {
    let mut loc = RelFileLocator::default();
    // SAFETY: reads snapshot and clamps floor.
    unsafe {
        if sift_pg_vmr_rel_loc_temp(rel, &mut loc) || !sift_pg_vmr_attach(false) {
            return;
        }
        let mut snap = core::mem::MaybeUninit::<CSiftVblkRelPool>::zeroed();
        if sift_pg_vmr_lookup_copy(&loc, vm_recycle_hash64(loc), snap.as_mut_ptr()) {
            let s = snap.assume_init();
            sift_rs_vm_recycle_resv_floor_snap(&s, floor);
        }
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_recycle_drop_rel`.
///
/// # Safety
/// `loc` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_recycle_drop_rel(loc: *const RelFileLocator) {
    if loc.is_null() {
        return;
    }
    // SAFETY: clears active resv and removes SHM dhash entry.
    unsafe {
        sift_rs_vm_resv_clear(loc, 0);
        if sift_pg_vmr_attach(false) {
            sift_pg_vmr_delete(loc, vm_recycle_hash64(*loc));
        }
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_recycle_drop_db`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_vm_recycle_drop_db(db: u32) {
    sift_rs_vm_resv_clear_db(db);
    // SAFETY: removes all entries for `db` from SHM dhash.
    unsafe {
        if sift_pg_vmr_attach(false) {
            sift_pg_vmr_delete_db(db);
        }
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_recycle_init`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_vm_recycle_init() {
    // SAFETY: registers manifest invalidator callbacks.
    unsafe {
        sift_pg_vmr_register_invalidators(
            sift_tbl_vm_recycle_drop_rel,
            sift_tbl_vm_recycle_drop_db,
        );
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_recycle_sweep`.
///
/// # Safety
/// `rel` must be valid; `occ` readable for `nocc` entries when `nocc > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_recycle_sweep(
    rel: *mut c_void,
    mut limit: u64,
    pop_gen_start: u64,
    occ: *mut CSiftVmClearRange,
    nocc: c_int,
) {
    let mut loc = RelFileLocator::default();
    // SAFETY: checks relation temp flag, lease floor, and SHM pool snapshot.
    unsafe {
        if limit == 0 || sift_pg_vmr_rel_loc_temp(rel, &mut loc) {
            return;
        }
        let mut now_floor = limit;
        let mut interrupted = false;
        if sift_rs_shm_tid_lease_floor(&loc, limit, &mut now_floor, &mut interrupted) {
            limit = limit.min(now_floor);
        }
        if limit == 0 || sift_tbl_vm_recycle_gen(rel) != pop_gen_start {
            return;
        }
        let mut snap = core::mem::MaybeUninit::<CSiftVblkRelPool>::zeroed();
        let has_snap = sift_pg_vmr_attach(false)
            && sift_pg_vmr_lookup_copy(&loc, vm_recycle_hash64(loc), snap.as_mut_ptr());
        let snap_val = if has_snap {
            let s = snap.assume_init();
            if s.nresv > 0 {
                if s.pop_gen != pop_gen_start {
                    return;
                }
                Some(s)
            } else {
                None
            }
        } else {
            None
        };
        let occ_slice = opt_slice(occ.cast_const(), nocc.max(0) as usize);
        vm_recycle_compute_gaps(limit, occ_slice, snap_val.as_ref(), |batch| {
            if batch.is_empty() || sift_tbl_vm_recycle_gen(rel) != pop_gen_start {
                return;
            }
            if sift_tbl_vm_active(rel) {
                sift_tbl_vm_clear_ranges(rel, batch.as_mut_ptr(), batch.len() as c_int);
            }
            if !sift_pg_vmr_attach(true) {
                return;
            }
            let mut arg = PushBatchArg {
                pop_gen_start,
                gaps: batch.as_ptr(),
                ngaps: batch.len() as c_int,
            };
            let _ = sift_pg_vmr_mutate(
                &loc,
                vm_recycle_hash64(loc),
                true,
                push_batch_mutate_cb,
                (&raw mut arg).cast(),
            );
        });
    }
}
