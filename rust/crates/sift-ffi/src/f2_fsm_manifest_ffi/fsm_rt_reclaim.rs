//! Rust runtime orchestration for Format 2 FSM quarantine reclaim & list repack
//! (`core/f2/fsm/reclaim.c`), replacing `src/host_pg/core_f2_fsm_reclaim_pg.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::HostRel;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_f2_fsm::wire::{
    SIFT_FSM_CLASS_QUEUE, SIFT_FSM_NCLASSES, SIFT_FSM_PAGE_CAP, SIFT_FSM_PAGE_DEFERRED,
    SIFT_FSM_QUEUE_CAP, SIFT_FSM_ROOT_SLABS, SiftFsmExtent,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;

use crate::c_host::sift_host_limit_get;
use crate::f2_fsm_manifest_ffi::CSiftExtent;
use crate::f2_fsm_manifest_ffi::fsm_alloc_ffi::sift_rs_fsm_release_room;
use crate::f2_fsm_manifest_ffi::fsm_core::sift_fsm_class_floor;
use crate::f2_fsm_manifest_ffi::fsm_ops_ext::{
    sift_fsm_root_seal, sift_rs_fsm_apply_promoted, sift_rs_fsm_compact_queue,
    sift_rs_fsm_fits_repack, sift_rs_fsm_release_mvcc_in, sift_rs_fsm_xid_matured,
};
use crate::f2_fsm_manifest_ffi::fsm_repack_ffi::{
    CRsRepackEnv, sift_rs_fsm_coalesce_lists_should_repack, sift_rs_fsm_eval_quarantine_head,
    sift_rs_fsm_queue_head_has_room, sift_rs_fsm_repack_lists, sift_rs_fsm_root_is_maint_idle,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_core::{
    ctx_exclusive_inner, ctx_lock_inner, fsm_meta_mut, fsm_v2_mut, list_page_mut,
    read_list_page_inner, read_root_inner, set_high_water_inner, sift_fsm_high_water,
    sift_fsm_init_list_page, sift_fsm_list_seal,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_lists::{
    push_class_in_inner, sift_fsm_recycle_empty_slabs, sift_fsm_recycle_tail_slabs,
    slab_can_put_inner, slab_contains_in_inner, slab_mark_inner, slab_put_inner, slab_take_inner,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_slab::{claim_slab_inner, grow_meta_inner};
use crate::f2_fsm_manifest_ffi::fsm_rt_struct::{
    payload_replayed_inner, reclaim_struct_batch_inner,
};
use crate::f2_fsm_manifest_ffi::pg_io::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, CFsmCtx, CReclaimArg, CSiftFsmPageHdr, CSiftXlog,
    GENERIC_XLOG_FULL_IMAGE, PgBuf, PgXlog, pg_call_res, pg_check_interrupts, rel_nblocks,
    sift_f2_pg_bridge_fence_try, sift_f2_pg_buf_page, sift_f2_pg_buf_unlock_release,
    sift_f2_pg_horizon_try, sift_f2_pg_newlog_write_try, sift_f2_pg_phase_visit,
    sift_f2_pg_rel_is_index, sift_f2_pg_struct_epoch_attach, sift_f2_pg_wal_conflict_try,
    sift_f2_pg_xlog_register_try,
};
use crate::f2_fsm_manifest_ffi::slab_reclaim_api::{
    sift_fsm_reclaim_online_slabs, sift_fsm_recycle_and_trim_slabs,
};
use crate::guard::host_try;
use crate::r3_f2_fm_ffi::fsm_quarantine::{
    CFsmQueueForest, sift_rs_fsm_quarantine_lag, sift_rs_fsm_quarantine_refresh,
    sift_rs_fsm_queue_load, sift_rs_fsm_queue_push, sift_rs_fsm_queue_select,
};
use crate::r3_f2_fm_ffi::fsm_rehome_coalesce::{
    sift_fsm_meta_move_active, sift_rs_fsm_coalesce_window,
};

const RECLAIM_BATCH_EXTENTS: usize = 512;
const SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES: u32 = 64;

#[inline]
unsafe fn page_lsn(page: *const u8) -> u64 {
    let lo = unsafe { ptr::read_unaligned(page.cast::<u32>()) };
    let hi = unsafe { ptr::read_unaligned(page.add(4).cast::<u32>()) };
    (u64::from(lo) << 32) | u64::from(hi)
}

/* ---- Direct Rust hooks for `fsm_repack_ffi.rs` ---- */

pub(crate) unsafe fn repack_op_rs(
    ctx: *mut c_void,
    rel: *mut c_void,
    op: i32,
    a0: u64,
    a1: u64,
) -> Result<u64, SiftError> {
    let c = ctx.cast::<CFsmCtx>();
    match op {
        0 => Ok(u64::from(unsafe { sift_fsm_high_water(c) })),
        1 => {
            let mut out = 0u64;
            host_try(|eb| unsafe {
                sift_f2_pg_bridge_fence_try(rel, a0 as u32, (a0 >> 32) as u32, a1, &mut out, eb)
            })?;
            Ok(out)
        }
        2 => {
            host_try(|eb| unsafe { sift_f2_pg_wal_conflict_try(rel, a0, eb) })?;
            Ok(0)
        }
        _ => {
            unsafe { sift_fsm_recycle_tail_slabs(c) };
            Ok(0)
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn repack_commit_rs(
    ctx: *mut c_void,
    take_chain: *const u32,
    ntake_chain: u32,
    new_blks: *const u32,
    new_imgs: *const u8,
    nnew: u32,
    new_root: *const u8,
    set_hw: bool,
    cut: u32,
    put_chain: *const u32,
    nput_chain: u32,
) -> Result<(), SiftError> {
    let c = unsafe { &mut *ctx.cast::<CFsmCtx>() };
    let rel = c.rel;
    if ntake_chain > 0 {
        unsafe { slab_mark_inner(rel, take_chain, ntake_chain as c_int, false)? };
    }
    if nnew > 0 {
        host_try(|eb| unsafe {
            sift_f2_pg_newlog_write_try(rel, new_blks, new_imgs, nnew as c_int, eb)
        })?;
    }
    let mut x = PgXlog::start(rel, c.buf0)?;
    if set_hw {
        let _ = x.register_borrowed(c.buf0, 0)?;
    }
    let root_buf = read_root_inner(rel, BUFFER_LOCK_EXCLUSIVE)?;
    let wroot = x.register_owned(root_buf, 0)?;
    // SAFETY: copies packed root payload past 8-byte `pd_lsn` header.
    unsafe { ptr::copy_nonoverlapping(new_root.add(8), wroot.add(8), BLCKSZ - 8) };
    if set_hw {
        unsafe { set_high_water_inner(c, &mut x.raw, cut)? };
    }
    x.finish()?;
    if nput_chain > 0 {
        unsafe { slab_mark_inner(rel, put_chain, nput_chain as c_int, true)? };
    }
    Ok(())
}

pub(crate) fn ctx_horizon_inner(c: &mut CFsmCtx) -> Result<(), SiftError> {
    unsafe {
        let _ = sift_f2_pg_struct_epoch_attach();
    }
    let queued = {
        let root = read_root_inner(c.rel, BUFFER_LOCK_SHARE)?;
        unsafe { fsm_meta_mut(root.page).quarantine_head != INVALID_BLOCK_NUMBER }
    };
    if queued {
        host_try(|eb| unsafe {
            sift_f2_pg_horizon_try(
                c.rel,
                &mut c.horizon,
                &mut c.vacuum_reading,
                &mut c.standby_lag,
                eb,
            )
        })?;
    } else {
        c.horizon = 0;
        c.vacuum_reading = false;
        c.standby_lag = 0;
    }
    Ok(())
}

/// Direct C-ABI export replacing `sift_fsm_ctx_horizon`.
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_ctx_horizon(c: *mut CFsmCtx) {
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || ctx_horizon_inner(unsafe { &mut *c }));
}

pub(crate) fn repack_lists_inner(
    c: &mut CFsmCtx,
    new_hw: *mut u32,
    mode: u8,
) -> Result<u64, SiftError> {
    let rel = c.rel;
    let replayed = (c.exclusive && c.standby_horizon == 0)
        || unsafe { payload_replayed_inner(rel, sift_f2_pg_buf_page(c.buf0), 0) };
    let is_index = unsafe { sift_f2_pg_rel_is_index(rel) };
    let env = CRsRepackEnv {
        replayed,
        exclusive: c.exclusive,
        vacuum_reading: c.vacuum_reading,
        trim_inner_slabs: c.trim_inner_slabs,
        is_index,
        is_relation: !is_index,
        meta_move_active: unsafe { sift_fsm_meta_move_active(rel) },
        _pad: 0,
        max_root_slabs: unsafe {
            sift_host_limit_get(c"fsm_root_slabs".as_ptr(), SIFT_FSM_ROOT_SLABS as i64)
        } as u32,
        nblocks: rel_nblocks(rel)?,
        horizon: c.horizon,
        standby_horizon: c.standby_horizon,
        standby_lag: c.standby_lag,
    };
    let mut freed = 0u64;
    host_try(|eb| unsafe {
        sift_rs_fsm_repack_lists(
            (c as *mut CFsmCtx).cast(),
            rel,
            &env,
            new_hw,
            mode,
            &mut freed,
            eb,
        )
    })?;
    Ok(freed)
}

pub(crate) fn coalesce_lists_inner(c: &mut CFsmCtx, target: c_int) -> Result<bool, SiftError> {
    if c.in_reclaim || c.coalesced {
        return Ok(false);
    }
    c.coalesced = true;
    unsafe { ctx_exclusive_inner(c)? };
    let mut small = false;
    {
        let root_buf = read_root_inner(c.rel, BUFFER_LOCK_SHARE)?;
        let qblocks = unsafe { fsm_meta_mut(root_buf.page).quarantine_blocks };
        let mut lag = 0u64;
        host_try(|eb| unsafe {
            sift_rs_fsm_quarantine_lag(c.rel, qblocks, c.standby_lag, &mut lag, eb)
        })?;
        host_try(|eb| unsafe {
            sift_rs_fsm_coalesce_lists_should_repack(
                root_buf.page.cast_const(),
                c.exclusive,
                c.standby_horizon,
                c.horizon,
                lag,
                c.vacuum_reading,
                &mut small,
                eb,
            )
        })?;
    }
    c.in_reclaim = true;
    let changed = if small {
        let _ = repack_lists_inner(c, ptr::null_mut(), 1)?;
        true
    } else {
        let mut ch = false;
        host_try(|eb| unsafe {
            sift_rs_fsm_coalesce_window((c as *mut CFsmCtx).cast(), target, &mut ch, eb)
        })?;
        ch
    };
    c.in_reclaim = false;
    Ok(changed)
}

/// Direct C-ABI export replacing `sift_fsm_preview_cut`.
///
/// # Safety
/// `c` and `arg` (`*mut CReclaimArg`) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_preview_cut(c: *mut CFsmCtx, arg: *mut c_void) {
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || {
        let a = unsafe { &mut *arg.cast::<CReclaimArg>() };
        a.freed = repack_lists_inner(unsafe { &mut *c }, a.new_hw, 2)?;
        Ok(())
    });
}

fn release_class(
    rel: *mut c_void,
    root: *mut u8,
    x: *mut CSiftXlog,
    e: &SiftFsmExtent,
) -> Result<c_int, SiftError> {
    Ok(
        if unsafe { slab_contains_in_inner(rel, root, x, e.start)? } {
            SIFT_FSM_NCLASSES as c_int
        } else {
            sift_fsm_class_floor(u64::from(e.nblocks))
        },
    )
}

fn promote_entries(
    c: &mut CFsmCtx,
    x: *mut CSiftXlog,
    root: *mut u8,
    q: *mut CSiftFsmPageHdr,
    eligible: &[bool],
    first: usize,
    limit: usize,
) -> Result<usize, SiftError> {
    let mut pieces = [SiftFsmExtent {
        start: 0,
        nblocks: 0,
        fence: 0,
    }; SIFT_FSM_PAGE_CAP];
    let mut slots = [0i32; SIFT_FSM_PAGE_CAP];
    let nentries = unsafe { (*q).nentries } as usize;
    let ext_base = unsafe { q.cast::<u8>().add(24).cast::<SiftFsmExtent>() };
    let cls = release_class(c.rel, root, x, unsafe { &*ext_base.add(first) })?;
    let mut n = 0usize;
    for i in first..nentries {
        if n >= limit {
            break;
        }
        let mut piece = unsafe { *ext_base.add(i) };
        if piece.nblocks == 0 || !eligible[i] || release_class(c.rel, root, x, &piece)? != cls {
            continue;
        }
        piece.fence = 0;
        if cls == SIFT_FSM_NCLASSES as c_int {
            let mut k = 0u32;
            while k < piece.nblocks
                && unsafe { slab_can_put_inner(c.rel, root, x, piece.start + k)? }
            {
                unsafe { slab_put_inner(c.rel, x, root, piece.start + k)? };
                k += 1;
            }
            if k == 0 {
                break;
            }
            piece.nblocks = k;
        } else {
            piece.nblocks = 1u32 << cls;
        }
        slots[n] = i as i32;
        pieces[n] = piece;
        n += 1;
    }
    if cls != SIFT_FSM_NCLASSES as c_int {
        n = unsafe { push_class_in_inner(c, x, root, cls, pieces.as_ptr(), n as c_int)? } as usize;
    }
    unsafe {
        sift_rs_fsm_apply_promoted(
            fsm_meta_mut(root),
            fsm_v2_mut(root),
            ext_base,
            nentries as u32,
            slots.as_ptr(),
            pieces.as_ptr(),
            n as i32,
        );
    }
    Ok(n)
}

fn reclaim_head_inner(
    c: &mut CFsmCtx,
    head: u32,
    lag: u64,
    promoted: &mut usize,
) -> Result<bool, SiftError> {
    unsafe { sift_f2_pg_phase_visit(3) };
    let before = *promoted;
    let mut copy = [0u8; BLCKSZ];
    {
        let hbuf = read_list_page_inner(c.rel, head, SIFT_FSM_CLASS_QUEUE, BUFFER_LOCK_EXCLUSIVE)?;
        unsafe { ptr::copy_nonoverlapping(hbuf.page, copy.as_mut_ptr(), BLCKSZ) };
    }
    let mut eligible = [false; SIFT_FSM_QUEUE_CAP];
    let mut conflict = 0u64;
    host_try(|eb| unsafe {
        sift_rs_fsm_eval_quarantine_head(
            c.rel,
            copy.as_ptr(),
            c.exclusive,
            c.standby_horizon,
            c.horizon,
            lag,
            c.vacuum_reading,
            eligible.as_mut_ptr(),
            eligible.len(),
            &mut conflict,
            eb,
        )
    })?;
    loop {
        pg_check_interrupts()?;
        let mut x = PgXlog::start(c.rel, c.buf0)?;
        let root_buf = read_root_inner(c.rel, BUFFER_LOCK_EXCLUSIVE)?;
        let root = x.register_owned(root_buf, 0)?;
        let hbuf = read_list_page_inner(c.rel, head, SIFT_FSM_CLASS_QUEUE, BUFFER_LOCK_EXCLUSIVE)?;
        let page = x.register_owned(hbuf, 0)?;
        let q = unsafe { list_page_mut(page) };
        let nentries = q.nentries as usize;
        let mut first = 0usize;
        while first < nentries && !eligible[first] {
            first += 1;
        }
        if first == nentries || *promoted == RECLAIM_BATCH_EXTENTS {
            if nentries == 0 {
                let m = unsafe { fsm_meta_mut(root) };
                m.quarantine_head = q.next_blk;
                if m.quarantine_tail == head {
                    m.quarantine_tail = INVALID_BLOCK_NUMBER;
                }
                unsafe {
                    slab_put_inner(c.rel, &mut x.raw, root, head)?;
                    sift_fsm_root_seal(root);
                }
                x.finish()?;
            } else {
                x.abort();
            }
            return Ok(*promoted > before);
        }
        let n = promote_entries(
            c,
            &mut x.raw,
            root,
            q,
            &eligible,
            first,
            RECLAIM_BATCH_EXTENTS - *promoted,
        )?;
        if n == 0 {
            x.abort();
            claim_slab_inner(c)?;
            continue;
        }
        if *promoted == before {
            host_try(|eb| unsafe { sift_f2_pg_wal_conflict_try(c.rel, conflict, eb) })?;
        }
        *promoted += n;
        unsafe { sift_f2_pg_phase_visit(1) };
        let mut more = false;
        host_try(|eb| unsafe {
            sift_rs_fsm_compact_queue(
                page,
                eligible.as_mut_ptr(),
                SIFT_FSM_QUEUE_CAP,
                &mut more,
                eb,
            )
        })?;
        if unsafe { fsm_v2_mut(root).quarantine_min_count } == 0 {
            host_try(|eb| unsafe {
                sift_rs_fsm_quarantine_refresh(
                    c.rel,
                    root,
                    (q as *const CSiftFsmPageHdr).cast(),
                    eb,
                )
            })?;
        }
        unsafe { sift_fsm_root_seal(root) };
        x.finish()?;
        if !more {
            return Ok(*promoted > before);
        }
    }
}

pub(crate) fn reclaim_batch_inner(c: &mut CFsmCtx) -> Result<(), SiftError> {
    unsafe { sift_f2_pg_phase_visit(4) };
    if c.in_reclaim || c.reclaimed_batch {
        return Ok(());
    }
    c.in_reclaim = true;
    unsafe { ctx_exclusive_inner(c)? };
    c.reclaimed_batch = true;
    let mut promoted = 0usize;
    while promoted < RECLAIM_BATCH_EXTENTS {
        let root_buf = read_root_inner(c.rel, BUFFER_LOCK_EXCLUSIVE)?;
        let m = unsafe { *fsm_meta_mut(root_buf.page) };
        let v2 = unsafe { *fsm_v2_mut(root_buf.page) };
        let head = m.quarantine_head;
        let mut lag = 0u64;
        host_try(|eb| unsafe {
            sift_rs_fsm_quarantine_lag(c.rel, m.quarantine_blocks, c.standby_lag, &mut lag, eb)
        })?;
        if head == INVALID_BLOCK_NUMBER
            || !sift_rs_fsm_xid_matured(
                v2.quarantine_min_safexid,
                c.exclusive,
                c.standby_horizon,
                c.vacuum_reading,
                c.horizon,
                lag,
            )
        {
            break;
        }
        let head_lsn = {
            let hb = read_list_page_inner(c.rel, head, SIFT_FSM_CLASS_QUEUE, BUFFER_LOCK_SHARE)?;
            unsafe { page_lsn(hb.page) }
        };
        if !unsafe { payload_replayed_inner(c.rel, sift_f2_pg_buf_page(c.buf0), head_lsn) } {
            break;
        }
        let fits = promoted == 0 && unsafe { sift_rs_fsm_fits_repack(&m) };
        drop(root_buf);
        let indexed = if fits {
            false
        } else {
            let mut ok = false;
            host_try(|eb| unsafe {
                sift_rs_fsm_queue_select(c.rel, head, v2.quarantine_min_safexid, &mut ok, eb)
            })?;
            ok
        };
        if indexed {
            if !reclaim_head_inner(c, head, lag, &mut promoted)? {
                break;
            }
            continue;
        }
        let _ = repack_lists_inner(c, ptr::null_mut(), 0)?;
        break;
    }
    if !c.keep_empty {
        unsafe {
            let _ = sift_fsm_recycle_empty_slabs(c, RECLAIM_BATCH_EXTENTS as u32);
        }
    }
    c.in_reclaim = false;
    Ok(())
}

/// Direct C-ABI export replacing `sift_fsm_reclaim_batch`.
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_reclaim_batch(c: *mut CFsmCtx) {
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || reclaim_batch_inner(unsafe { &mut *c }));
}

pub(crate) fn reclaim_maintenance_inner(rel: *mut c_void) -> Result<(), SiftError> {
    let idle = {
        let root_buf = read_root_inner(rel, BUFFER_LOCK_SHARE)?;
        let mut is_idle = false;
        host_try(|eb| unsafe {
            sift_rs_fsm_root_is_maint_idle(root_buf.page.cast_const(), &mut is_idle, eb)
        })?;
        is_idle
    };
    if idle {
        return Ok(());
    }
    let mut c = CFsmCtx {
        rel,
        ..CFsmCtx::default()
    };
    unsafe { ctx_lock_inner(&mut c)? };
    let res = (|| {
        let _ = reclaim_struct_batch_inner(&mut c, SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES)?;
        reclaim_batch_inner(&mut c)?;
        if !c.keep_empty {
            unsafe {
                let _ = sift_fsm_reclaim_online_slabs(
                    (&raw mut c).cast(),
                    RECLAIM_BATCH_EXTENTS as u32,
                );
            }
        }
        Ok(())
    })();
    unsafe { sift_f2_pg_buf_unlock_release(c.buf0) };
    res
}

/// Direct C-ABI export replacing `sift_fsm_reclaim_maintenance`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_reclaim_maintenance(rel: *mut c_void) {
    pg_call_res(rel, || reclaim_maintenance_inner(rel));
}

pub(crate) fn reclaim_locked_inner(c: &mut CFsmCtx, new_hw: *mut u32) -> Result<u64, SiftError> {
    let outer = !c.in_reclaim;
    unsafe { ctx_exclusive_inner(c)? };
    c.in_reclaim = true;
    let mut freed = if outer {
        reclaim_struct_batch_inner(c, u32::MAX)?
    } else {
        0
    };
    if !new_hw.is_null() {
        unsafe { sift_fsm_recycle_tail_slabs(c) };
    }
    freed += repack_lists_inner(c, new_hw, 0)?;
    if outer && new_hw.is_null() && !c.keep_empty {
        unsafe {
            let _ = sift_fsm_recycle_and_trim_slabs((c as *mut CFsmCtx).cast(), u32::MAX);
        }
    }
    c.in_reclaim = !outer;
    Ok(freed)
}

fn queue_head_record_inner(c: &mut CFsmCtx) -> Result<bool, SiftError> {
    unsafe { sift_f2_pg_phase_visit(5) };
    let mut x = PgXlog::start(c.rel, INVALID_BUFFER)?;
    let root_buf = read_root_inner(c.rel, BUFFER_LOCK_EXCLUSIVE)?;
    let root = x.register_owned(root_buf, 0)?;
    let blk = unsafe { slab_take_inner(c.rel, &mut x.raw, root)? };
    if blk == INVALID_BLOCK_NUMBER {
        x.abort();
        return Ok(false);
    }
    let m = unsafe { fsm_meta_mut(root) };
    let mut forest = unsafe { core::mem::zeroed::<CFsmQueueForest>() };
    host_try(|eb| unsafe { sift_rs_fsm_queue_load(c.rel, m.quarantine_head, &mut forest, eb) })?;
    let nbuf = PgBuf::new_blk(c.rel, blk)?;
    let page = x.register_owned(nbuf, GENERIC_XLOG_FULL_IMAGE)?;
    unsafe {
        sift_fsm_init_list_page(
            page,
            SIFT_FSM_CLASS_QUEUE,
            SIFT_FSM_PAGE_DEFERRED,
            m.quarantine_head,
        );
    }
    host_try(|eb| unsafe {
        sift_rs_fsm_queue_push(&mut forest, blk, page.add(SIFT_PAGE_DATA_OFFSET), eb)
    })?;
    if m.quarantine_head == INVALID_BLOCK_NUMBER {
        m.quarantine_tail = blk;
    }
    m.quarantine_head = blk;
    unsafe {
        sift_fsm_list_seal(page);
        sift_fsm_root_seal(root);
    }
    x.finish()?;
    Ok(true)
}

pub(crate) fn queue_new_head_inner(c: &mut CFsmCtx) -> Result<(), SiftError> {
    pg_check_interrupts()?;
    if !queue_head_record_inner(c)? {
        grow_meta_inner(c)?;
        if !queue_head_record_inner(c)? {
            return Err(SiftError::CorruptIndex {
                msg: "The allocator could not prepend a quarantine page after growing its reserve."
                    .to_owned(),
                detail: String::new(),
            });
        }
    }
    Ok(())
}

/// Direct C-ABI export replacing `sift_fsm_queue_new_head`.
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_queue_new_head(c: *mut CFsmCtx) {
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || queue_new_head_inner(unsafe { &mut *c }));
}

pub(crate) fn release_room_inner(rel: *mut c_void, n: c_int) -> Result<bool, SiftError> {
    let mut room = false;
    host_try(|eb| unsafe { sift_rs_fsm_release_room(rel.cast::<HostRel>(), n, &mut room, eb) })?;
    Ok(room)
}

/// Direct C-ABI export replacing `sift_fsm_release_room`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_release_room(rel: *mut c_void, n: c_int) -> bool {
    pg_call_res(rel, || release_room_inner(rel, n))
}

pub(crate) fn release_mvcc_in_inner(
    rel: *mut c_void,
    x: *mut CSiftXlog,
    root: *mut u8,
    ext: &[CSiftExtent],
    safexid: u64,
) -> Result<(), SiftError> {
    let m = unsafe { fsm_meta_mut(root) };
    let head = m.quarantine_head;
    if head == INVALID_BLOCK_NUMBER {
        if m.quarantine_tail != INVALID_BLOCK_NUMBER {
            return Err(SiftError::CorruptIndex {
                msg: "The quarantine has a tail without a head.".to_owned(),
                detail: String::new(),
            });
        }
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The queue of released extents has no room for {}: no room was made for them.",
                ext.len()
            ),
            detail: String::new(),
        });
    }
    let hbuf = read_list_page_inner(rel, head, SIFT_FSM_CLASS_QUEUE, BUFFER_LOCK_EXCLUSIVE)?;
    let mut room = false;
    host_try(|eb| unsafe {
        sift_rs_fsm_queue_head_has_room(hbuf.page.cast_const(), ext.len() as i32, &mut room, eb)
    })?;
    if !room {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The queue of released extents has no room for {}: no room was made for them.",
                ext.len()
            ),
            detail: String::new(),
        });
    }
    let mut page = ptr::null_mut();
    let raw_hbuf = hbuf.buf;
    let r = host_try(|eb| unsafe { sift_f2_pg_xlog_register_try(x, raw_hbuf, 0, &mut page, eb) });
    if r.is_ok() {
        let _ = hbuf.into_raw();
    }
    r?;
    unsafe { sift_f2_pg_phase_visit(1) };
    host_try(|eb| unsafe {
        sift_rs_fsm_release_mvcc_in(root, page, ext.as_ptr(), ext.len() as i32, safexid, eb)
    })
}
