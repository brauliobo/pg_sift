//! Rust runtime orchestration for Format 2 FSM ffi_bridge & unpublished release
//! (`core/f2/fsm/ffi_bridge.c` + `core/f2/fsm/release.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::HostRel;
use sift_f2_fsm::wire::SiftFsmExtent;
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::CSiftExtent;
use crate::f2_fsm_manifest_ffi::CSiftFsmStats;
use crate::f2_fsm_manifest_ffi::fsm_alloc_ffi::sift_rs_fsm_check_release_owner;
use crate::f2_fsm_manifest_ffi::fsm_check::{
    sift_rs_fsm_check, sift_rs_fsm_quarantine_backpressure_eval, sift_rs_fsm_rehome_cut,
};
use crate::f2_fsm_manifest_ffi::fsm_core::sift_fsm_class_floor;
use crate::f2_fsm_manifest_ffi::fsm_ops_ext::sift_fsm_root_seal;
use crate::f2_fsm_manifest_ffi::fsm_rt_core::ctx_open_shared_inner;
use crate::f2_fsm_manifest_ffi::fsm_rt_core::{CtxGuard, ctx_lock_inner, read_root_inner};
use crate::f2_fsm_manifest_ffi::fsm_rt_lists::{
    push_class_in_inner, slab_can_put_inner, slab_contains_in_inner, slab_put_inner,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_reclaim::{
    queue_new_head_inner, reclaim_locked_inner, release_mvcc_in_inner, release_room_inner,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_slab::{
    alloc_meta_batch_inner, alloc_meta_page_inner, free_meta_batch_inner,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_struct::prepare_struct_tail_inner;
use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_track_alloc;
use crate::f2_fsm_manifest_ffi::fsm_slab_sweep_ffi::{
    sift_rs_fsm_meta_pool_forget, sift_rs_fsm_meta_pool_set_dry,
    sift_rs_fsm_meta_pool_should_refill,
};
use crate::f2_fsm_manifest_ffi::pg_io::{
    CReclaimArg, sift_f2_pg_maint_request_try, sift_f2_pg_rel_is_derived,
    sift_f2_pg_standby_conflicts, sift_f2_pg_standby_safe_horizon_try,
};
use crate::r3_core_ffi::CRelFileLocator;
use crate::r3_f2_fm_ffi::fsm_rehome_coalesce::sift_fsm_meta_move_active;
use crate::r3_f2_fm_ffi::fsm_release_guard::sift_rs_fsm_release_guard;
use crate::tbc_rest_ffi::shm_lease::{
    sift_lease_page_drain, sift_lease_page_fill, sift_lease_page_recovered, sift_lease_page_room,
    sift_lease_page_take, sift_lease_retired_drain,
};
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_f2_fsm::wire::{SIFT_FSM_POOL_SPAN, SIFT_FSM_QUEUE_CAP};
use sift_shm::RelFileLocator;
const META_POOL_RETRY_EVERY: u32 = 8;

use crate::f2_fsm_manifest_ffi::fsm_rt_reclaim::reclaim_maintenance_inner;
use crate::f2_fsm_manifest_ffi::fsm_rt_slab::grow_meta_inner;
use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::{
    sift_fsm_note_orphans, sift_fsm_swept_clean_forget,
};
use crate::f2_fsm_manifest_ffi::fsm_slab_sweep_ffi::{CRsRelLocator, sift_fsm_chain_memo_forget};
use crate::f2_fsm_manifest_ffi::pg_io::{
    BUFFER_LOCK_EXCLUSIVE, CFsmCtx, MAX_GENERIC_XLOG_PAGES, PgXlog, pg_call_res,
    pg_check_interrupts, rel_nblocks, sift_f2_pg_horizon_try, sift_f2_pg_next_fxid,
    sift_f2_pg_phase_visit, sift_f2_pg_point_try, sift_f2_pg_rel_is_index, sift_f2_pg_rel_locator,
    sift_f2_pg_standby_streams, sift_f2_pg_top_fxid,
};
use crate::f2d_storage_ffi::part_preferred_ffi::sift_part_discard_preferred;
use crate::guard::host_try;

const SIFT_FSM_PIN_MIN_BLOCKS: u64 = 32;

use crate::r3_f2_fm_ffi::fm_leaf::{sift_r3_hold_interrupts, sift_r3_resume_interrupts};

/* ---- Remaining ffi_bridge & release.c exports ---- */

/// Direct C-ABI export replacing `sift_fsm_rehome_cut`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_rehome_cut(rel: *mut c_void, top: u32, end: u32) -> u32 {
    pg_call_res(rel, || {
        unsafe { sift_f2_pg_phase_visit(11) };
        let mut out = top;
        host_try(|eb| unsafe {
            sift_rs_fsm_rehome_cut(rel.cast::<HostRel>(), top, end, &mut out, eb)
        })?;
        Ok(out)
    })
}

/// Direct C-ABI export replacing `sift_fsm_check`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_check(rel: *mut c_void) -> CSiftFsmStats {
    pg_call_res(rel, || {
        let mut st = CSiftFsmStats::default();
        let is_index = unsafe { sift_f2_pg_rel_is_index(rel) };
        host_try(|eb| unsafe { sift_rs_fsm_check(rel.cast::<HostRel>(), is_index, &mut st, eb) })?;
        Ok(st)
    })
}

/// Direct C-ABI export replacing `sift_fsm_cache_discard_rel`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_cache_discard_rel(rel: *mut c_void) {
    // SAFETY: clears per-relation backend FSM caches.
    unsafe {
        let loc = sift_f2_pg_rel_locator(rel);
        sift_part_discard_preferred(loc);
        sift_fsm_chain_memo_forget(loc.cast::<CRsRelLocator>());
        sift_fsm_swept_clean_forget(loc);
        sift_fsm_meta_pool_forget(loc);
    }
}

fn quarantine_backpressure_inner(
    rel: *mut c_void,
    min_blocks: u64,
    extra_blocks: u64,
) -> Result<bool, SiftError> {
    reclaim_maintenance_inner(rel)?;
    let my_xid = unsafe { sift_f2_pg_top_fxid() };
    let target = if my_xid != 0 {
        my_xid
    } else {
        unsafe { sift_f2_pg_next_fxid() }
    };
    let mut h = 0u64;
    let mut vac = false;
    let mut _stby_lag = 0u64;
    host_try(|eb| unsafe { sift_f2_pg_horizon_try(rel, &mut h, &mut vac, &mut _stby_lag, eb) })?;
    let horizon_pinned = (h != 0 && h < target) || vac || unsafe { sift_f2_pg_standby_streams() };
    let nblocks = rel_nblocks(rel)?;
    let mut out = false;
    host_try(|eb| unsafe {
        sift_rs_fsm_quarantine_backpressure_eval(
            rel.cast::<HostRel>(),
            nblocks,
            min_blocks,
            extra_blocks,
            horizon_pinned,
            &mut out,
            eb,
        )
    })?;
    Ok(out)
}

/// Direct C-ABI export replacing `sift_fsm_quarantine_backpressure_min`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_quarantine_backpressure_min(
    rel: *mut c_void,
    min_blocks: u64,
) -> bool {
    pg_call_res(rel, || quarantine_backpressure_inner(rel, min_blocks, 0))
}

/// Direct C-ABI export replacing `sift_fsm_quarantine_backpressure_for`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_quarantine_backpressure_for(
    rel: *mut c_void,
    extra_blocks: u64,
) -> bool {
    pg_call_res(rel, || {
        quarantine_backpressure_inner(rel, SIFT_FSM_PIN_MIN_BLOCKS, extra_blocks)
    })
}

/// Direct C-ABI export replacing `sift_fsm_quarantine_backpressure`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_quarantine_backpressure(rel: *mut c_void) -> bool {
    pg_call_res(rel, || {
        quarantine_backpressure_inner(rel, SIFT_FSM_PIN_MIN_BLOCKS, 0)
    })
}

pub(crate) fn release_unpublished_inner(
    rel: *mut c_void,
    single_blocks: bool,
    blocks: *const u32,
    extents: *mut CSiftExtent,
    count: *mut c_int,
) -> Result<(), SiftError> {
    let cur_cnt = unsafe { *count };
    if cur_cnt <= 0 {
        return Ok(());
    }
    let mut cg = CtxGuard(CFsmCtx {
        rel,
        ..CFsmCtx::default()
    });
    unsafe { ctx_lock_inner(&mut cg.0)? };
    host_try(|eb| unsafe {
        sift_rs_fsm_check_release_owner(
            rel.cast::<HostRel>(),
            single_blocks,
            blocks,
            extents,
            *count,
            eb,
        )
    })?;
    while unsafe { *count } > 0 {
        pg_check_interrupts()?;
        let ok = release_unpublished_batch(&mut cg.0, single_blocks, blocks, extents, count)?;
        if !ok {
            grow_meta_inner(&mut cg.0)?;
            if !release_unpublished_batch(&mut cg.0, single_blocks, blocks, extents, count)? {
                return Err(SiftError::CorruptIndex {
                    msg: "The allocator could not return an unpublished run after growing its reserve."
                        .to_owned(),
                    detail: String::new(),
                });
            }
        }
        if unsafe { *count } > 0 {
            host_try(|eb| unsafe {
                sift_f2_pg_point_try(c"sift-fsm-release-unpublished-batch".as_ptr(), eb)
            })?;
        }
    }
    Ok(())
}

fn release_unpublished_batch(
    c: &mut CFsmCtx,
    single_blocks: bool,
    blocks: *const u32,
    extents: *mut CSiftExtent,
    count: *mut c_int,
) -> Result<bool, SiftError> {
    let rel = c.rel;
    let mut i = unsafe { *count } - 1;
    let mut off = 0u32;
    let mut x = PgXlog::start(rel, c.buf0)?;
    let root_buf = read_root_inner(rel, BUFFER_LOCK_EXCLUSIVE)?;
    let root = x.register_owned(root_buf, 0)?;
    while i >= 0 && x.raw.n < MAX_GENERIC_XLOG_PAGES {
        off = 0;
        let ext = if single_blocks {
            CSiftExtent {
                start: unsafe { *blocks.add(i as usize) },
                nblocks: 1,
            }
        } else {
            unsafe { *extents.add(i as usize) }
        };
        if unsafe { slab_contains_in_inner(rel, root, &mut x.raw, ext.start)? } {
            while off < ext.nblocks
                && unsafe { slab_can_put_inner(rel, root, &mut x.raw, ext.start + off)? }
            {
                unsafe { slab_put_inner(rel, &mut x.raw, root, ext.start + off)? };
                off += 1;
            }
        } else {
            while off < ext.nblocks && x.raw.n < MAX_GENERIC_XLOG_PAGES {
                let cls = sift_fsm_class_floor(u64::from(ext.nblocks - off));
                let part = SiftFsmExtent {
                    start: ext.start + off,
                    nblocks: 1u32 << cls,
                    fence: 0,
                };
                if unsafe { push_class_in_inner(c, &mut x.raw, root, cls, &part, 1)? } == 0 {
                    break;
                }
                off += part.nblocks;
            }
        }
        if off < ext.nblocks {
            break;
        }
        i -= 1;
    }
    if i + 1 == unsafe { *count } && off == 0 {
        x.abort();
        return Ok(false);
    }
    unsafe { sift_fsm_root_seal(root) };
    x.finish()?;
    if off > 0 && !single_blocks {
        unsafe {
            let slot = &mut *extents.add(i as usize);
            slot.start += off;
            slot.nblocks -= off;
        }
    }
    unsafe { *count = i + 1 };
    Ok(true)
}

/// Direct C-ABI export replacing `sift_fsm_release_unpublished`.
///
/// # Safety
/// `rel`, `ext`, and `n` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_release_unpublished(
    rel: *mut c_void,
    ext: *mut CSiftExtent,
    n: *mut c_int,
) {
    pg_call_res(rel, || {
        release_unpublished_inner(rel, false, ptr::null(), ext, n)
    });
}

/// Direct C-ABI export replacing `sift_fsm_release_unpublished_blocks`.
///
/// # Safety
/// `rel`, `blocks`, and `n` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_release_unpublished_blocks(
    rel: *mut c_void,
    blocks: *const u32,
    n: *mut c_int,
) {
    pg_call_res(rel, || {
        release_unpublished_inner(rel, true, blocks, ptr::null_mut(), n)
    });
}

/// Direct C-ABI export replacing `sift_fsm_release_unpublished_quiet`.
///
/// # Safety
/// `rel` may be null; `ext` and `n` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_release_unpublished_quiet(
    rel: *mut c_void,
    ext: *mut CSiftExtent,
    n: *mut c_int,
) {
    if rel.is_null() || n.is_null() || unsafe { *n } <= 0 {
        return;
    }
    // SAFETY: holds interrupts and swallows any release error into orphan hints.
    unsafe { sift_r3_hold_interrupts() };
    if release_unpublished_inner(rel, false, ptr::null(), ext, n).is_err() {
        unsafe { sift_fsm_note_orphans(sift_f2_pg_rel_locator(rel)) };
    }
    unsafe { sift_r3_resume_interrupts() };
}

/// Direct C-ABI export replacing `sift_fsm_release_unpublished_blocks_quiet`.
///
/// # Safety
/// `rel` may be null; `blocks` and `n` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_release_unpublished_blocks_quiet(
    rel: *mut c_void,
    blocks: *const u32,
    n: *mut c_int,
) {
    if rel.is_null() || n.is_null() || unsafe { *n } <= 0 {
        return;
    }
    // SAFETY: holds interrupts and swallows any release error into orphan hints.
    unsafe { sift_r3_hold_interrupts() };
    if release_unpublished_inner(rel, true, blocks, ptr::null_mut(), n).is_err() {
        unsafe { sift_fsm_note_orphans(sift_f2_pg_rel_locator(rel)) };
    }
    unsafe { sift_r3_resume_interrupts() };
}

/* ---- Meta pool lease refill & drain ---- */

/// Direct C-ABI export replacing `sift_fsm_meta_pool_forget`.
///
/// # Safety
/// `loc` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_meta_pool_forget(loc: *const CRelFileLocator) {
    // SAFETY: delegates to Rust meta pool dry table.
    unsafe { sift_rs_fsm_meta_pool_forget(loc.cast::<CRsRelLocator>()) };
}

fn meta_pool_reclaim_retired(
    rel: *mut c_void,
    pages: &mut [u32; SIFT_FSM_POOL_SPAN as usize],
) -> Result<bool, SiftError> {
    let loc = unsafe { sift_f2_pg_rel_locator(rel).cast::<RelFileLocator>() };
    let mut recovered = false;
    loop {
        let n = unsafe { sift_lease_retired_drain(loc, pages.as_mut_ptr()) };
        if n < 0 {
            break;
        }
        if n > 0 {
            unsafe { sift_fsm_track_alloc(rel) };
        }
        free_meta_batch_inner(rel, &pages[..n as usize])?;
        recovered = true;
    }
    Ok(recovered)
}

fn meta_pool_refill(rel: *mut c_void) -> Result<bool, SiftError> {
    let mut pages = [0u32; SIFT_FSM_POOL_SPAN as usize];
    let loc_rs = unsafe { sift_f2_pg_rel_locator(rel).cast::<CRsRelLocator>() };
    let loc_l = loc_rs.cast::<RelFileLocator>();
    if !unsafe { sift_rs_fsm_meta_pool_should_refill(loc_rs, META_POOL_RETRY_EVERY) } {
        return Ok(false);
    }
    let mut pool_lost = false;
    if !unsafe { sift_lease_page_room(loc_l, &mut pool_lost) } {
        return Ok(false);
    }
    let res: Result<i32, SiftError> = (|| {
        let recovered = pool_lost && meta_pool_reclaim_retired(rel, &mut pages)?;
        if recovered {
            sift_lease_page_recovered();
        }
        let mut n = alloc_meta_batch_inner(rel, &mut pages, pool_lost && !recovered)?;
        if n < 0 {
            unsafe { sift_fsm_note_orphans(loc_rs.cast::<CRelFileLocator>()) };
            let derived = unsafe { sift_f2_pg_rel_is_derived(rel) };
            host_try(|eb| unsafe { sift_f2_pg_maint_request_try(rel, derived, eb) })?;
            n = 0;
        }
        Ok(n)
    })();
    let n = match res {
        Ok(n) => n,
        Err(e) => {
            unsafe {
                let _ = sift_lease_page_fill(ptr::null(), 0);
            }
            return Err(e);
        }
    };
    let kept = unsafe { sift_lease_page_fill(pages.as_ptr(), n) };
    if kept < n {
        free_meta_batch_inner(rel, &pages[kept as usize..n as usize])?;
    }
    unsafe { sift_rs_fsm_meta_pool_set_dry(loc_rs, kept == 0) };
    Ok(kept > 0)
}

pub(crate) fn meta_pool_drain_inner(rel: *mut c_void) -> Result<(), SiftError> {
    let mut pages = [0u32; SIFT_FSM_POOL_SPAN as usize];
    let loc = unsafe { sift_f2_pg_rel_locator(rel).cast::<RelFileLocator>() };
    let n = unsafe { sift_lease_page_drain(loc, pages.as_mut_ptr()) };
    if n > 0 {
        unsafe { sift_fsm_track_alloc(rel) };
        free_meta_batch_inner(rel, &pages[..n as usize])?;
    }
    let _ = meta_pool_reclaim_retired(rel, &mut pages)?;
    Ok(())
}

/// Direct C-ABI export replacing `sift_fsm_meta_pool_drain`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_meta_pool_drain(rel: *mut c_void) {
    pg_call_res(rel, || meta_pool_drain_inner(rel));
}

pub(crate) fn alloc_meta_page_top_inner(rel: *mut c_void) -> Result<u32, SiftError> {
    unsafe { sift_fsm_track_alloc(rel) };
    let loc_rs = unsafe { sift_f2_pg_rel_locator(rel).cast::<CRsRelLocator>() };
    let loc_l = loc_rs.cast::<RelFileLocator>();
    let mut blk = INVALID_BLOCK_NUMBER;
    if !unsafe { sift_fsm_meta_move_active(rel) }
        && (unsafe { sift_lease_page_take(loc_l, &mut blk, 1) }
            || (meta_pool_refill(rel)? && unsafe { sift_lease_page_take(loc_l, &mut blk, 1) }))
    {
        return Ok(blk);
    }
    let mut cg = CtxGuard(unsafe { ctx_open_shared_inner(rel)? });
    let mut grew = false;
    blk = alloc_meta_page_inner(&mut cg.0, &mut grew)?;
    drop(cg);
    if grew {
        unsafe { sift_rs_fsm_meta_pool_set_dry(loc_rs, false) };
    }
    Ok(blk)
}

/// Direct C-ABI export replacing `sift_fsm_alloc_meta_page`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_alloc_meta_page(rel: *mut c_void) -> u32 {
    pg_call_res(rel, || alloc_meta_page_top_inner(rel))
}

pub(crate) fn prepare_release_inner(rel: *mut c_void, n: c_int) -> Result<(), SiftError> {
    if release_room_inner(rel, n)? {
        return Ok(());
    }
    let mut cg = CtxGuard(unsafe { ctx_open_shared_inner(rel)? });
    queue_new_head_inner(&mut cg.0)
}

/// Direct C-ABI export replacing `sift_fsm_prepare_release`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_prepare_release(rel: *mut c_void, n: c_int) {
    pg_call_res(rel, || prepare_release_inner(rel, n));
}

pub(crate) fn reserve_release_inner(
    rel: *mut c_void,
    n: c_int,
    nstruct: c_int,
) -> Result<i32, SiftError> {
    let mut cg = CtxGuard(CFsmCtx {
        rel,
        ..CFsmCtx::default()
    });
    unsafe { ctx_lock_inner(&mut cg.0)? };
    if nstruct > 0 {
        prepare_struct_tail_inner(&mut cg.0, nstruct)?;
    }
    if n > 0 && !release_room_inner(rel, n)? {
        queue_new_head_inner(&mut cg.0)?;
    }
    let buf0 = cg.0.buf0;
    cg.0.buf0 = INVALID_BUFFER;
    Ok(buf0)
}

/// Direct C-ABI export replacing `sift_fsm_reserve_release`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_reserve_release(
    rel: *mut c_void,
    n: c_int,
    nstruct: c_int,
) -> i32 {
    pg_call_res(rel, || reserve_release_inner(rel, n, nstruct))
}

pub(crate) fn release_inner(
    rel: *mut c_void,
    ext: &[CSiftExtent],
    safexid: u64,
) -> Result<(), SiftError> {
    if ext.is_empty() {
        return Ok(());
    }
    let mut cg = CtxGuard(CFsmCtx {
        rel,
        ..CFsmCtx::default()
    });
    unsafe { ctx_lock_inner(&mut cg.0)? };
    let mut off = 0usize;
    while off < ext.len() {
        let take = (ext.len() - off).min(SIFT_FSM_QUEUE_CAP);
        if !release_room_inner(rel, take as c_int)? {
            queue_new_head_inner(&mut cg.0)?;
        }
        let mut x = PgXlog::start(rel, cg.0.buf0)?;
        let root_buf = read_root_inner(rel, BUFFER_LOCK_EXCLUSIVE)?;
        let root = x.register_owned(root_buf, 0)?;
        host_try(|eb| unsafe {
            sift_rs_fsm_release_guard(
                rel,
                root.cast_const(),
                ext.as_ptr().add(off),
                take as c_int,
                eb,
            )
        })?;
        release_mvcc_in_inner(rel, &mut x.raw, root, &ext[off..off + take], safexid)?;
        x.finish()?;
        off += take;
    }
    Ok(())
}

/// Direct C-ABI export replacing `sift_fsm_release`.
///
/// # Safety
/// `rel` and `ext[0..n]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_release(
    rel: *mut c_void,
    ext: *const CSiftExtent,
    n: c_int,
    safexid: u64,
) {
    if n <= 0 || ext.is_null() {
        return;
    }
    pg_call_res(rel, || {
        // SAFETY: `ext` holds `n` readable extents.
        let slice = unsafe { core::slice::from_raw_parts(ext, n as usize) };
        release_inner(rel, slice, safexid)
    });
}

/// Direct C-ABI export replacing `sift_fsm_reclaim_cb`.
///
/// # Safety
/// `c` and `arg` (`*mut CReclaimArg`) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_reclaim_cb(c: *mut CFsmCtx, arg: *mut c_void) {
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || {
        let a = unsafe { &mut *arg.cast::<CReclaimArg>() };
        a.freed = reclaim_locked_inner(unsafe { &mut *c }, a.new_hw)?;
        Ok(())
    });
}

pub(crate) fn reclaim_rel_inner(
    rel: *mut c_void,
    exclusive: bool,
    keep_empty: bool,
) -> Result<u64, SiftError> {
    let mut standby = 0u64;
    if exclusive && unsafe { sift_f2_pg_standby_streams() } {
        host_try(|eb| unsafe { sift_f2_pg_standby_safe_horizon_try(rel, &mut standby, eb) })?;
        if standby != 0
            && !unsafe { sift_f2_pg_standby_conflicts() }
            && standby == unsafe { sift_f2_pg_next_fxid() }
        {
            standby = 0;
        }
    }
    let mut cg = CtxGuard(CFsmCtx {
        rel,
        exclusive,
        keep_empty,
        standby_horizon: standby,
        ..CFsmCtx::default()
    });
    unsafe { ctx_lock_inner(&mut cg.0)? };
    reclaim_locked_inner(&mut cg.0, ptr::null_mut())
}

/// Direct C-ABI export replacing `sift_fsm_reclaim`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_reclaim(rel: *mut c_void) -> u64 {
    pg_call_res(rel, || reclaim_rel_inner(rel, false, false))
}

/// Direct C-ABI export replacing `sift_fsm_reclaim_exclusive`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_reclaim_exclusive(rel: *mut c_void, keep_empty: bool) -> u64 {
    pg_call_res(rel, || reclaim_rel_inner(rel, true, keep_empty))
}
