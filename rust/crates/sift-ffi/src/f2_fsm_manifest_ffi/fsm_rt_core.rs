//! Rust runtime orchestration for Format 2 FSM core allocator & unpublished release
//! (`core/f2/fsm/fsm.c`, `core/f2/fsm/release.c`, `core/f2/fsm/ffi_bridge.c`),
//! replacing `core_f2_fsm_core_pg.c` and `core_f2_fsm_ext_pg.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostRel;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_f2_fsm::wire::{
    SIFT_FSM_CLASS_QUEUE, SIFT_FSM_MAX_EXTENT, SIFT_FSM_PAGE_DIRECTORY, SIFT_FSM_ROOT_V2_OFF,
    SIFT_FSM_VERSION, SIFT_FSM_WINDOW_CLASSES, SiftFsmExtent, SiftFsmMetaPageData, SiftFsmRootV2,
    SiftQueueDirectory,
};
use sift_f2_manifest::meta::meta_seal_buf;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_realloc};
use crate::f2_fsm_manifest_ffi::CSiftExtent;
use crate::f2_fsm_manifest_ffi::core_io_ops::sift_page_seal;
use crate::f2_fsm_manifest_ffi::fsm_alloc_ffi::{
    sift_rs_fsm_alloc_below_locked, sift_rs_fsm_alloc_locked, sift_rs_fsm_alloc_reused_locked,
    sift_rs_fsm_alloc_stream_locked, sift_rs_fsm_push_free_run,
};
use crate::f2_fsm_manifest_ffi::fsm_core::{sift_fsm_list_page_ok, sift_fsm_queue_summarize};
use crate::f2_fsm_manifest_ffi::fsm_ops_ext::{
    sift_fsm_root_seal, sift_rs_fsm_check_root, sift_rs_fsm_high_water_check,
    sift_rs_fsm_init_list_page, sift_rs_fsm_pop_list_head,
};
#[allow(unused_imports)]
use crate::f2_fsm_manifest_ffi::fsm_rt_core::{};
use crate::f2_fsm_manifest_ffi::fsm_rt_lists::{
    push_free_run_step_inner, sift_fsm_recycle_empty_slabs, slab_put_inner,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_reclaim::{
    coalesce_lists_inner, ctx_horizon_inner, reclaim_batch_inner, reclaim_locked_inner,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_slab::{
    claim_slab_inner, grow_meta_inner, slab_drain_pool_inner, slab_meta_take_inner,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_struct::reclaim_struct_batch_inner;
use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_track_alloc;
use crate::f2_fsm_manifest_ffi::pg_io::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, CFsmCtx, CSiftFsmPageHdr, CSiftXlog, PgBuf, PgXlog,
    SIFT_FSM_BLKNO, SIFT_PT_FSM_META, SIFT_PT_FSM_PAGE, pg_call_res, sift_f2_pg_buf_page,
    sift_f2_pg_buf_unlock_release, sift_f2_pg_note_block0_x, sift_f2_pg_page_expect_try,
    sift_f2_pg_phase_visit, sift_f2_pg_point_try, sift_f2_pg_xlog_register_try,
};
use crate::guard::host_try;
use crate::r3_f2_fm_ffi::fsm_rehome_coalesce::sift_fsm_meta_move_active;
use crate::r3_f2_fm_ffi::fsm_release_guard::CExtVec;

const SIFT_ROCOMPAT_FSM_CHAIN: u64 = 1 << 6;
const SIFT_B0_FSM: c_int = 1;

#[inline]
pub(crate) unsafe fn fsm_meta_mut<'a>(root: *mut u8) -> &'a mut SiftFsmMetaPageData {
    // SAFETY: caller provides a valid BLCKSZ FSM root page.
    unsafe {
        &mut *root
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftFsmMetaPageData>()
    }
}

#[inline]
pub(crate) unsafe fn fsm_v2_mut<'a>(root: *mut u8) -> &'a mut SiftFsmRootV2 {
    // SAFETY: caller provides a valid BLCKSZ FSM root page.
    unsafe {
        &mut *root
            .add(SIFT_PAGE_DATA_OFFSET + SIFT_FSM_ROOT_V2_OFF)
            .cast::<SiftFsmRootV2>()
    }
}

#[inline]
pub(crate) unsafe fn list_page_mut<'a>(page: *mut u8) -> &'a mut CSiftFsmPageHdr {
    // SAFETY: caller provides a valid BLCKSZ FSM list page.
    unsafe { &mut *page.add(SIFT_PAGE_DATA_OFFSET).cast::<CSiftFsmPageHdr>() }
}

#[inline]
pub(crate) unsafe fn page_set_used(page: *mut u8, used: usize) {
    let lower = (SIFT_PAGE_DATA_OFFSET + used) as u16;
    // SAFETY: `pd_lower` is u16 at byte offset 12 of `PageHeaderData`.
    unsafe { ptr::write_unaligned(page.add(12).cast::<u16>(), lower) };
}

#[inline]
pub(crate) unsafe fn window_popped(root: *mut u8, cls: c_int, head: u32) {
    // SAFETY: updates `window_prev` in v2 root trailer if `cls` is in active window.
    unsafe {
        let m = fsm_meta_mut(root);
        let slot = cls - i32::from(m.window_first);
        if m.version == SIFT_FSM_VERSION && slot >= 0 && (slot as usize) < SIFT_FSM_WINDOW_CLASSES {
            let v2 = fsm_v2_mut(root);
            if v2.window_prev[slot as usize] == head {
                v2.window_prev[slot as usize] = INVALID_BLOCK_NUMBER;
            }
        }
    }
}

pub(crate) unsafe fn extvec_add_inner(
    e: *mut CExtVec,
    start: u32,
    nblocks: u32,
    safexid: u64,
) -> Result<(), SiftError> {
    let ev = unsafe { &mut *e };
    if ev.n == ev.max {
        let new_max = (ev.max * 2).max(64);
        let bytes = new_max * size_of::<SiftFsmExtent>();
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let p = if ev.v.is_null() {
            unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, false, &mut eb) }
        } else {
            unsafe { sift_host_realloc(ev.v.cast(), ptr::null_mut(), bytes, &mut eb) }
        };
        if p.is_null() {
            return Err(SiftError::from_err_buf(sift_abi::SiftStatus::ErrOom, &eb));
        }
        ev.v = p.cast();
        ev.max = new_max;
    }
    unsafe {
        *ev.v.add(ev.n) = SiftFsmExtent {
            start,
            nblocks,
            fence: safexid,
        };
    }
    ev.n += 1;
    Ok(())
}

/// Direct C-ABI export replacing `sift_fsm_extvec_add`.
///
/// # Safety
/// `e` must be a valid writable `ExtVec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_extvec_add(
    e: *mut CExtVec,
    start: u32,
    nblocks: u32,
    safexid: u64,
) {
    pg_call_res(ptr::null_mut(), || unsafe {
        extvec_add_inner(e, start, nblocks, safexid)
    });
}

/// Direct C-ABI export replacing `sift_fsm_list_seal`.
///
/// # Safety
/// `page` must be a writable BLCKSZ FSM list page.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_list_seal(page: *mut u8) {
    // SAFETY: updates queue summary, sets `pd_lower`, and seals page CRC.
    unsafe {
        let p = list_page_mut(page);
        if p.size_class == SIFT_FSM_CLASS_QUEUE {
            sift_f2_pg_phase_visit(1);
            sift_fsm_queue_summarize((p as *mut CSiftFsmPageHdr).cast::<u8>());
        }
        let head = if p.size_class == SIFT_FSM_CLASS_QUEUE + 1 {
            p.pad as usize
        } else {
            0
        };
        let dir_bytes = if (p.flags & SIFT_FSM_PAGE_DIRECTORY) != 0 {
            size_of::<SiftQueueDirectory>()
        } else {
            0
        };
        let used = 24 + (head + p.nentries as usize) * size_of::<SiftFsmExtent>() + dir_bytes;
        page_set_used(page, used);
        sift_page_seal(page);
    }
}

pub(crate) fn check_root_page(
    rel: *mut c_void,
    page: *const u8,
    blk: u32,
) -> Result<(), SiftError> {
    host_try(|eb| {
        // SAFETY: validates page header and type.
        unsafe { sift_f2_pg_page_expect_try(rel, page, blk, SIFT_PT_FSM_META, 0, 0, eb) }
    })?;
    host_try(|eb| {
        // SAFETY: validates FSM root payload and CRC.
        unsafe { sift_rs_fsm_check_root(page, eb) }
    })
}

pub(crate) fn read_root_inner(rel: *mut c_void, mode: c_int) -> Result<PgBuf, SiftError> {
    let buf = PgBuf::read(rel, SIFT_FSM_BLKNO, mode)?;
    check_root_page(rel, buf.page.cast_const(), SIFT_FSM_BLKNO)?;
    Ok(buf)
}

/// Direct C-ABI export replacing `sift_fsm_lock_root`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_lock_root(rel: *mut c_void) -> i32 {
    pg_call_res(rel, || {
        Ok(read_root_inner(rel, BUFFER_LOCK_EXCLUSIVE)?.into_raw())
    })
}

/// Direct C-ABI export replacing `sift_fsm_share_root`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_share_root(rel: *mut c_void) -> i32 {
    pg_call_res(rel, || {
        Ok(read_root_inner(rel, BUFFER_LOCK_SHARE)?.into_raw())
    })
}

pub(crate) fn read_list_page_inner(
    rel: *mut c_void,
    blk: u32,
    size_class: u16,
    mode: c_int,
) -> Result<PgBuf, SiftError> {
    let buf = PgBuf::read(rel, blk, mode)?;
    host_try(|eb| {
        // SAFETY: validates FSM list page header and type.
        unsafe {
            sift_f2_pg_page_expect_try(rel, buf.page.cast_const(), blk, SIFT_PT_FSM_PAGE, 0, 0, eb)
        }
    })?;
    // SAFETY: validates FSM list page layout and checksum.
    if !unsafe { sift_fsm_list_page_ok(buf.page.cast_const(), size_class) } {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blk}: the allocator list page is damaged."),
            detail: String::new(),
        });
    }
    if size_class == SIFT_FSM_CLASS_QUEUE {
        host_try(|eb| {
            // SAFETY: optional test crash point.
            unsafe { sift_f2_pg_point_try(c"sift-fsm-read-quarantine".as_ptr(), eb) }
        })?;
    }
    Ok(buf)
}

/// Direct C-ABI export replacing `sift_fsm_lock_list_page`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_lock_list_page(
    rel: *mut c_void,
    blk: u32,
    size_class: u16,
) -> i32 {
    pg_call_res(rel, || {
        Ok(read_list_page_inner(rel, blk, size_class, BUFFER_LOCK_EXCLUSIVE)?.into_raw())
    })
}

/// Direct C-ABI export replacing `sift_fsm_share_list_page`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_share_list_page(
    rel: *mut c_void,
    blk: u32,
    size_class: u16,
) -> i32 {
    pg_call_res(rel, || {
        Ok(read_list_page_inner(rel, blk, size_class, BUFFER_LOCK_SHARE)?.into_raw())
    })
}

/// Direct C-ABI export replacing `sift_fsm_init_list_page`.
///
/// # Safety
/// `page` must be a writable BLCKSZ buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_init_list_page(
    page: *mut u8,
    size_class: u16,
    flags: u16,
    next: u32,
) {
    // SAFETY: delegates to `sift_rs_fsm_init_list_page`.
    unsafe { sift_rs_fsm_init_list_page(page, size_class, flags, next) };
}

pub(crate) unsafe fn set_high_water_inner(
    c: &CFsmCtx,
    x: *mut CSiftXlog,
    high_water: u32,
) -> Result<(), SiftError> {
    let mut p0 = ptr::null_mut();
    host_try(|eb| {
        // SAFETY: registers block 0 buffer in `x`.
        unsafe { sift_f2_pg_xlog_register_try(x, c.buf0, 0, &mut p0, eb) }
    })?;
    // SAFETY: updates `high_water` and seals metapage.
    unsafe {
        let m = &mut *p0.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>();
        m.high_water = high_water;
        let sz = m.common.struct_size as usize;
        meta_seal_buf(&mut *p0.cast::<[u8; BLCKSZ]>(), sz);
    }
    Ok(())
}

/// Direct C-ABI export replacing `sift_fsm_set_high_water`.
///
/// # Safety
/// `c` and `x` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_set_high_water(
    c: *mut CFsmCtx,
    x: *mut CSiftXlog,
    high_water: u32,
) {
    // SAFETY: `c` is valid.
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || unsafe { set_high_water_inner(&*c, x, high_water) });
}

pub(crate) unsafe fn set_chain_flag_inner(
    c: &CFsmCtx,
    x: *mut CSiftXlog,
    on: bool,
) -> Result<(), SiftError> {
    let mut p0 = ptr::null_mut();
    host_try(|eb| {
        // SAFETY: registers block 0 buffer in `x`.
        unsafe { sift_f2_pg_xlog_register_try(x, c.buf0, 0, &mut p0, eb) }
    })?;
    // SAFETY: sets/clears `SIFT_ROCOMPAT_FSM_CHAIN` and seals metapage.
    unsafe {
        let m = &mut *p0.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>();
        if on {
            m.common.ro_compat_flags |= SIFT_ROCOMPAT_FSM_CHAIN;
        } else {
            m.common.ro_compat_flags &= !SIFT_ROCOMPAT_FSM_CHAIN;
        }
        let sz = m.common.struct_size as usize;
        meta_seal_buf(&mut *p0.cast::<[u8; BLCKSZ]>(), sz);
    }
    Ok(())
}

/// Direct C-ABI export replacing `sift_fsm_set_chain_flag`.
///
/// # Safety
/// `c` and `x` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_set_chain_flag(c: *mut CFsmCtx, x: *mut CSiftXlog, on: bool) {
    // SAFETY: `c` is valid.
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || unsafe { set_chain_flag_inner(&*c, x, on) });
}

/// Direct C-ABI export replacing `sift_fsm_high_water`.
///
/// # Safety
/// `c` must be a valid `FsmCtx` with locked `buf0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_high_water(c: *mut CFsmCtx) -> u32 {
    // SAFETY: reads `high_water` from locked block 0 buffer.
    unsafe {
        let p0 = sift_f2_pg_buf_page((*c).buf0);
        (*p0.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>()).high_water
    }
}

pub(crate) fn high_water_check_inner(start: u32, n: u32) -> Result<(), SiftError> {
    host_try(|eb| {
        // SAFETY: validates high-water addition bounds.
        unsafe { sift_rs_fsm_high_water_check(start, n, eb) }
    })
}

/// Direct C-ABI export replacing `sift_fsm_high_water_check`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_high_water_check(rel: *mut c_void, start: u32, n: u32) {
    pg_call_res(rel, || high_water_check_inner(start, n));
}

pub(crate) unsafe fn pop_class_in_inner(
    c: &CFsmCtx,
    x: *mut CSiftXlog,
    root: *mut u8,
    cls: c_int,
    e: &mut SiftFsmExtent,
    emptied: &mut u32,
) -> Result<bool, SiftError> {
    *emptied = INVALID_BLOCK_NUMBER;
    // SAFETY: reads class head and free extent count from root.
    let m = unsafe { fsm_meta_mut(root) };
    let head = m.class_head[cls as usize];
    let cnt = m.class_free_extents[cls as usize];
    if head == INVALID_BLOCK_NUMBER && cnt == 0 {
        return Ok(false);
    }
    if head == INVALID_BLOCK_NUMBER || cnt == 0 {
        return Err(SiftError::CorruptIndex {
            msg: format!("The allocator has no free extent of class {cls}."),
            detail: String::new(),
        });
    }
    let hbuf = read_list_page_inner(c.rel, head, cls as u16, BUFFER_LOCK_EXCLUSIVE)?;
    let mut hp = ptr::null_mut();
    let raw_hbuf = hbuf.buf;
    let r = host_try(|eb| unsafe { sift_f2_pg_xlog_register_try(x, raw_hbuf, 0, &mut hp, eb) });
    if r.is_ok() {
        let _ = hbuf.into_raw();
    }
    r?;
    let mut is_empty = false;
    let mut next_blk = INVALID_BLOCK_NUMBER;
    host_try(|eb| {
        // SAFETY: pops last extent from head list page.
        unsafe { sift_rs_fsm_pop_list_head(hp, cls as u16, e, &mut is_empty, &mut next_blk, eb) }
    })?;
    if is_empty {
        m.class_head[cls as usize] = next_blk;
        // SAFETY: clears window cache if head was popped.
        unsafe { window_popped(root, cls, head) };
        *emptied = head;
    }
    m.class_free_extents[cls as usize] -= 1;
    Ok(true)
}

/// Direct C-ABI export replacing `sift_fsm_pop_class_in`.
///
/// # Safety
/// `c`, `x`, `root`, `e`, and `emptied` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_pop_class_in(
    c: *mut CFsmCtx,
    x: *mut CSiftXlog,
    root: *mut u8,
    cls: c_int,
    e: *mut SiftFsmExtent,
    emptied: *mut u32,
) -> bool {
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || unsafe {
        pop_class_in_inner(&*c, x, root, cls, &mut *e, &mut *emptied)
    })
}

pub(crate) unsafe fn pop_class_inner(
    c: &mut CFsmCtx,
    cls: c_int,
    e: &mut SiftFsmExtent,
) -> Result<bool, SiftError> {
    let mut x = PgXlog::start(c.rel, c.buf0)?;
    let root_buf = read_root_inner(c.rel, BUFFER_LOCK_EXCLUSIVE)?;
    let root = x.register_owned(root_buf, 0)?;
    let mut emptied = INVALID_BLOCK_NUMBER;
    if !unsafe { pop_class_in_inner(c, &mut x.raw, root, cls, e, &mut emptied)? } {
        x.abort();
        return Ok(false);
    }
    if emptied != INVALID_BLOCK_NUMBER {
        // SAFETY: returns emptied list page block to slab bitmap.
        unsafe { slab_put_inner(c.rel, &mut x.raw, root, emptied)? };
    }
    // SAFETY: seals root page.
    unsafe { sift_fsm_root_seal(root) };
    x.finish()?;
    Ok(true)
}

pub(crate) unsafe fn ctx_lock_inner(c: &mut CFsmCtx) -> Result<(), SiftError> {
    // SAFETY: tracks allocator touch and captures horizon before locking block 0.
    unsafe { sift_fsm_track_alloc(c.rel) };
    ctx_horizon_inner(c)?;
    // SAFETY: records block 0 exclusive lock telemetry.
    unsafe { sift_f2_pg_note_block0_x(SIFT_B0_FSM) };
    let buf0 = PgBuf::lock_meta(c.rel, BUFFER_LOCK_EXCLUSIVE)?;
    c.buf0 = buf0.into_raw();
    Ok(())
}

pub(crate) unsafe fn ctx_open_shared_inner(rel: *mut c_void) -> Result<CFsmCtx, SiftError> {
    // SAFETY: tracks allocator touch.
    unsafe { sift_fsm_track_alloc(rel) };
    let buf0 = PgBuf::lock_meta(rel, BUFFER_LOCK_SHARE)?;
    Ok(CFsmCtx {
        rel,
        buf0: buf0.into_raw(),
        shared: true,
        ..CFsmCtx::default()
    })
}

pub(crate) unsafe fn ctx_exclusive_inner(c: &mut CFsmCtx) -> Result<(), SiftError> {
    if !c.shared {
        return Ok(());
    }
    // SAFETY: releases shared block 0 before upgrading to exclusive lock.
    unsafe { sift_f2_pg_buf_unlock_release(c.buf0) };
    c.buf0 = INVALID_BUFFER;
    c.shared = false;
    unsafe { ctx_lock_inner(c) }
}

/// Direct C-ABI export replacing `sift_fsm_ctx_open`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_ctx_open(rel: *mut c_void) -> CFsmCtx {
    pg_call_res(rel, || {
        let mut c = CFsmCtx {
            rel,
            ..CFsmCtx::default()
        };
        unsafe { ctx_lock_inner(&mut c)? };
        Ok(c)
    })
}

/// Direct C-ABI export replacing `sift_fsm_ctx_close`.
///
/// # Safety
/// `c` must be a valid `FsmCtx`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_ctx_close(c: *mut CFsmCtx) {
    // SAFETY: releases block 0 buffer held by `FsmCtx`.
    unsafe {
        sift_f2_pg_buf_unlock_release((*c).buf0);
        (*c).buf0 = INVALID_BUFFER;
    }
}

/// Direct C-ABI export replacing `sift_fsm_ctx_exclusive`.
///
/// # Safety
/// `c` must be a valid `FsmCtx`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_ctx_exclusive(c: *mut CFsmCtx) {
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || unsafe { ctx_exclusive_inner(&mut *c) });
}

/* ---- Direct Rust hooks for `fsm_alloc_ffi.rs` (zero C ping-pong!) ---- */

pub(crate) unsafe fn fsm_h_ctx_info_rs(ctx: *const c_void) -> (*mut HostRel, u32) {
    // SAFETY: `ctx` is a valid `CFsmCtx`.
    let c = unsafe { &*ctx.cast::<CFsmCtx>() };
    let p0 = unsafe { sift_f2_pg_buf_page(c.buf0) };
    let shrink_blocked =
        unsafe { (*p0.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>()).shrink_blocked };
    let mask = u32::from(c.shared)
        | (u32::from(c.in_reclaim) << 1)
        | (u32::from(c.keep_empty) << 2)
        | (u32::from(c.recycled_empty) << 3)
        | (u32::from(unsafe { sift_fsm_meta_move_active(c.rel) }) << 4)
        | (u32::from(c.reclaimed_batch) << 5)
        | (u32::from(shrink_blocked != 0) << 6);
    (c.rel.cast::<HostRel>(), mask)
}

pub(crate) unsafe fn fsm_h_set_flag_rs(ctx: *mut c_void, which: i32, val: bool) {
    // SAFETY: `ctx` is a valid `CFsmCtx`.
    let c = unsafe { &mut *ctx.cast::<CFsmCtx>() };
    if which == 0 {
        c.recycled_empty = val;
    } else if which == 1 {
        c.in_reclaim = val;
    }
}

pub(crate) unsafe fn fsm_h_op_rs(
    ctx: *mut c_void,
    op: i32,
    a0: u64,
    a1: u64,
) -> Result<(u64, u64), SiftError> {
    // SAFETY: `ctx` is a valid `CFsmCtx`.
    let c = unsafe { &mut *ctx.cast::<CFsmCtx>() };
    let (mut o0, mut o1) = (0u64, 0u64);
    match op {
        1 => unsafe { ctx_exclusive_inner(c)? },
        2 => reclaim_batch_inner(c)?,
        3 => {
            let _ = reclaim_locked_inner(c, ptr::null_mut())?;
        }
        4 => o0 = u64::from(unsafe { sift_fsm_recycle_empty_slabs(c, a0 as u32) }),
        5 => o0 = u64::from(coalesce_lists_inner(c, a0 as c_int)?),
        6 => {
            let mut e = SiftFsmExtent {
                start: 0,
                nblocks: 0,
                fence: 0,
            };
            o0 = u64::from(unsafe { pop_class_inner(c, a0 as c_int, &mut e)? });
            o1 = u64::from(e.start);
        }
        7 => o0 = u64::from(push_free_run_step_inner(c, a0 as u32, a1 as u32)?),
        8 => {
            unsafe { ctx_exclusive_inner(c)? };
            let start = unsafe { sift_fsm_high_water(c) };
            high_water_check_inner(start, a0 as u32)?;
            let mut x = PgXlog::start(c.rel, c.buf0)?;
            unsafe { set_high_water_inner(c, &mut x.raw, start + a0 as u32)? };
            x.finish()?;
            o0 = u64::from(start);
        }
        9 => grow_meta_inner(c)?,
        10 => o0 = reclaim_struct_batch_inner(c, a0 as u32)?,
        13 => slab_drain_pool_inner(c)?,
        14 => o0 = u64::from(slab_meta_take_inner(c)?),
        15 => claim_slab_inner(c)?,
        _ => {}
    }
    Ok((o0, o1))
}

pub(crate) fn push_free_run_inner(c: *mut CFsmCtx, start: u32, n: u32) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_rs_fsm_push_free_run(c.cast(), start, n, eb) })
}

/// Direct C-ABI export replacing `sift_fsm_push_free_run`.
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_push_free_run(c: *mut CFsmCtx, start: u32, n: u32) {
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || push_free_run_inner(c, start, n));
}

pub(crate) struct CtxGuard(pub(crate) CFsmCtx);

impl Drop for CtxGuard {
    fn drop(&mut self) {
        if self.0.buf0 != INVALID_BUFFER {
            // SAFETY: releases block 0 buffer held by `FsmCtx`.
            unsafe { sift_f2_pg_buf_unlock_release(self.0.buf0) };
        }
    }
}

pub(crate) fn alloc_inner(rel: *mut c_void, nblocks: u32) -> Result<CSiftExtent, SiftError> {
    let mut cg = CtxGuard(unsafe { ctx_open_shared_inner(rel)? });
    let mut out = CSiftExtent {
        start: 0,
        nblocks: 0,
    };
    host_try(|eb| unsafe {
        sift_rs_fsm_alloc_locked((&raw mut cg.0).cast(), nblocks, &mut out, eb)
    })?;
    Ok(out)
}

/// Direct C-ABI export replacing `sift_fsm_alloc`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_alloc(rel: *mut c_void, nblocks: u32) -> CSiftExtent {
    pg_call_res(rel, || alloc_inner(rel, nblocks))
}

pub(crate) unsafe fn alloc_reused_locked_inner(
    c: *mut CFsmCtx,
    want_blocks: u32,
    out: *mut CSiftExtent,
) -> Result<bool, SiftError> {
    let mut found = false;
    host_try(|eb| unsafe {
        sift_rs_fsm_alloc_reused_locked(c.cast(), want_blocks, &mut found, out, eb)
    })?;
    Ok(found)
}

/// Direct C-ABI export replacing `sift_fsm_alloc_reused_locked`.
///
/// # Safety
/// `c` and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_alloc_reused_locked(
    c: *mut CFsmCtx,
    want_blocks: u32,
    out: *mut CSiftExtent,
) -> bool {
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || unsafe {
        alloc_reused_locked_inner(c, want_blocks, out)
    })
}

pub(crate) fn alloc_below_inner(
    rel: *mut c_void,
    npages: u64,
    max_blk: u32,
    one_run: bool,
    out: *mut CSiftExtent,
    max: c_int,
) -> Result<c_int, SiftError> {
    let mut cg = CtxGuard(CFsmCtx {
        rel,
        keep_empty: true,
        ..CFsmCtx::default()
    });
    unsafe { ctx_lock_inner(&mut cg.0)? };
    let mut n: i32 = 0;
    host_try(|eb| unsafe {
        sift_rs_fsm_alloc_below_locked(
            (&raw mut cg.0).cast(),
            npages,
            max_blk,
            one_run,
            out,
            max,
            &mut n,
            eb,
        )
    })?;
    Ok(n)
}

/// Direct C-ABI export replacing `sift_fsm_alloc_below`.
///
/// # Safety
/// `rel` and `out[0..max]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_alloc_below(
    rel: *mut c_void,
    npages: u64,
    max_blk: u32,
    one_run: bool,
    out: *mut CSiftExtent,
    max: c_int,
) -> c_int {
    pg_call_res(rel, || {
        alloc_below_inner(rel, npages, max_blk, one_run, out, max)
    })
}

/// Direct C-ABI export replacing `sift_fsm_alloc_stream_into`.
///
/// # Safety
/// `rel`, `out[0..max]`, and `next` must be valid.
pub(crate) unsafe fn alloc_stream_into_inner(
    rel: *mut c_void,
    nblocks: u64,
    chunk: u32,
    out: *mut CSiftExtent,
    max: c_int,
    next: *mut c_int,
) -> Result<(), SiftError> {
    let cur = unsafe { ptr::read_volatile(next) };
    if nblocks > (max - cur).max(0) as u64 * u64::from(chunk) {
        return Err(SiftError::limit(
            format!("sift: a stream of {nblocks} blocks in at most {max} extents"),
            "Write the stream in several parts.",
        ));
    }
    let mut cg = CtxGuard(unsafe { ctx_open_shared_inner(rel)? });
    let mut idx = cur;
    let res = host_try(|eb| unsafe {
        sift_rs_fsm_alloc_stream_locked(
            (&raw mut cg.0).cast(),
            nblocks,
            chunk,
            out,
            max,
            &mut idx,
            eb,
        )
    });
    unsafe { ptr::write_volatile(next, idx) };
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_alloc_stream_into(
    rel: *mut c_void,
    nblocks: u64,
    chunk: u32,
    out: *mut CSiftExtent,
    max: c_int,
    next: *mut c_int,
) {
    pg_call_res(rel, || unsafe {
        alloc_stream_into_inner(rel, nblocks, chunk, out, max, next)
    });
}

/// Direct C-ABI export replacing `sift_fsm_alloc_stream`.
///
/// # Safety
/// `rel` and `out[0..max]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_alloc_stream(
    rel: *mut c_void,
    nblocks: u64,
    out: *mut CSiftExtent,
    max: c_int,
) -> c_int {
    let mut n: c_int = 0;
    // SAFETY: delegates to `sift_fsm_alloc_stream_into` with `SIFT_FSM_MAX_EXTENT`.
    unsafe { sift_fsm_alloc_stream_into(rel, nblocks, SIFT_FSM_MAX_EXTENT, out, max, &mut n) };
    n
}
