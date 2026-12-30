use crate::c::sift_host_limit_get;
use crate::f2::manifest::CSiftExtent;
use crate::f2::manifest::fsm::alloc::sift_rs_fsm_release_room;
use crate::f2::manifest::fsm::core::sift_fsm_class_floor;
use crate::f2::manifest::fsm::page::{
    sift_fsm_root_seal, sift_rs_fsm_apply_promoted, sift_rs_fsm_compact_queue,
    sift_rs_fsm_fits_repack, sift_rs_fsm_release_mvcc_in,
};
use crate::f2::manifest::fsm::rehome_coalesce::{
    sift_fsm_meta_move_active, sift_rs_fsm_coalesce_window,
};
use crate::f2::manifest::fsm::repack::{
    CRsRepackEnv, sift_rs_fsm_coalesce_lists_should_repack, sift_rs_fsm_eval_quarantine_head,
    sift_rs_fsm_queue_head_has_room, sift_rs_fsm_repack_lists, sift_rs_fsm_root_is_maint_idle,
};
use crate::f2::manifest::fsm::rt::{
    ctx_exclusive_inner, ctx_lock_inner, fsm_meta_mut, fsm_v2_mut, list_page_mut,
    read_list_page_inner, read_root_inner, set_high_water_inner, sift_fsm_high_water,
    sift_fsm_init_list_page, sift_fsm_list_seal,
};
use crate::f2::manifest::fsm::rt_lists::{
    push_class_in_inner, sift_fsm_recycle_empty_slabs, sift_fsm_recycle_tail_slabs,
    slab_can_put_inner, slab_contains_in_inner, slab_mark_inner, slab_put_inner, slab_take_inner,
};
use crate::f2::manifest::fsm::rt_slab::{claim_slab_inner, grow_meta_inner};
use crate::f2::manifest::fsm::rt_struct::{payload_replayed_inner, reclaim_struct_batch_inner};
use crate::f2::manifest::fsm_quarantine::{
    CFsmQueueForest, sift_rs_fsm_quarantine_lag, sift_rs_fsm_quarantine_refresh,
    sift_rs_fsm_queue_load, sift_rs_fsm_queue_push, sift_rs_fsm_queue_select,
};
use crate::f2::manifest::pg_io::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, CFsmCtx, CSiftFsmPageHdr, CSiftXlog,
    GENERIC_XLOG_FULL_IMAGE, PgBuf, PgXlog, pg_call_res, pg_check_interrupts, rel_nblocks,
    sift_f2_pg_bridge_fence_try, sift_f2_pg_buf_page, sift_f2_pg_buf_unlock_release,
    sift_f2_pg_horizon_try, sift_f2_pg_newlog_write_try, sift_f2_pg_phase_visit,
    sift_f2_pg_rel_is_index, sift_f2_pg_struct_epoch_attach, sift_f2_pg_wal_conflict_try,
    sift_f2_pg_xlog_register_try,
};
use crate::f2::manifest::slab_reclaim_api::{
    sift_fsm_reclaim_online_slabs, sift_fsm_recycle_and_trim_slabs,
};
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_f2_fsm::wire::{
    SIFT_FSM_CLASS_QUEUE, SIFT_FSM_NCLASSES, SIFT_FSM_PAGE_CAP, SIFT_FSM_PAGE_DEFERRED,
    SIFT_FSM_QUEUE_CAP, SIFT_FSM_ROOT_SLABS, SiftFsmExtent,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
const RECLAIM_BATCH_EXTENTS: usize = 512;
use crate::f2::consts::SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES;
#[inline]
pub(crate) unsafe fn page_lsn(page: *const u8) -> u64 {
    unsafe {
        let lo = ptr::read_unaligned(page.cast::<u32>());
        let hi = ptr::read_unaligned(page.add(4).cast::<u32>());
        (u64::from(lo) << 32) | u64::from(hi)
    }
}
/* ---- Direct Rust hooks for `fsm_repack_ffi.rs` ---- */
pub(crate) unsafe fn repack_op_rs(
    ctx: *mut CFsmCtx,
    rel: *mut sift_abi::HostRel,
    op: i32,
    a0: u64,
    a1: u64,
) -> Result<u64, SiftError> {
    unsafe {
        let c = ctx;
        match op {
            0 => Ok(u64::from(sift_fsm_high_water(c))),
            1 => {
                let mut out = 0u64;
                { sift_f2_pg_bridge_fence_try(rel, a0 as u32, (a0 >> 32) as u32, a1, &mut out) }?;
                Ok(out)
            }
            2 => {
                { sift_f2_pg_wal_conflict_try(rel, a0) }?;
                Ok(0)
            }
            _ => {
                sift_fsm_recycle_tail_slabs(c);
                Ok(0)
            }
        }
    }
}

pub(crate) unsafe fn repack_commit_rs(
    ctx: *mut CFsmCtx,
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
    unsafe {
        let c = &mut *ctx;
        let rel = c.rel;
        if ntake_chain > 0 {
            slab_mark_inner(rel, take_chain, ntake_chain as c_int, false)?;
        }
        if nnew > 0 {
            { sift_f2_pg_newlog_write_try(rel, new_blks, new_imgs, nnew as c_int) }?;
        }
        let mut x = PgXlog::start(rel, c.buf0)?;
        if set_hw {
            let _ = x.register_borrowed(c.buf0, 0)?;
        }
        let root_buf = read_root_inner(rel, BUFFER_LOCK_EXCLUSIVE)?;
        let wroot = x.register_owned(root_buf, 0)?;
        sift_pg_base::guard::copy_opt(new_root.add(8), wroot.add(8), BLCKSZ - 8);
        if set_hw {
            set_high_water_inner(c, &mut x.raw, cut)?;
        }
        x.finish()?;
        if nput_chain > 0 {
            slab_mark_inner(rel, put_chain, nput_chain as c_int, true)?;
        }
        Ok(())
    }
}
pub(crate) fn ctx_horizon_inner(c: &mut CFsmCtx) -> Result<(), SiftError> {
    unsafe {
        {
            let _ = sift_f2_pg_struct_epoch_attach();
        }
        let queued = {
            let root = read_root_inner(c.rel, BUFFER_LOCK_SHARE)?;
            fsm_meta_mut(root.page).quarantine_head != INVALID_BLOCK_NUMBER
        };
        if queued {
            let (horizon, vacuum_reading, standby_lag) = sift_f2_pg_horizon_try(c.rel)?;
            c.horizon = horizon;
            c.vacuum_reading = vacuum_reading;
            c.standby_lag = standby_lag;
        } else {
            c.horizon = 0;
            c.vacuum_reading = false;
            c.standby_lag = 0;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_fsm_ctx_horizon(c: *mut CFsmCtx) {
    unsafe {
        let rel = (*c).rel;
        pg_call_res(rel, || ctx_horizon_inner(&mut *c));
    }
}
pub(crate) fn repack_lists_inner(
    c: &mut CFsmCtx,
    new_hw: *mut u32,
    mode: u8,
) -> Result<u64, SiftError> {
    unsafe {
        let rel = c.rel;
        let replayed = (c.exclusive && c.standby_horizon == 0) || {
            payload_replayed_inner(rel, sift_f2_pg_buf_page(c.buf0), 0)
        };
        let is_index = sift_f2_pg_rel_is_index(rel);
        let env = CRsRepackEnv {
            replayed,
            exclusive: c.exclusive,
            vacuum_reading: c.vacuum_reading,
            trim_inner_slabs: c.trim_inner_slabs,
            is_index,
            is_relation: !is_index,
            meta_move_active: sift_fsm_meta_move_active(rel),
            _pad: 0,
            max_root_slabs: (sift_host_limit_get(
                c"fsm_root_slabs".as_ptr(),
                SIFT_FSM_ROOT_SLABS as i64,
            )) as u32,
            nblocks: rel_nblocks(rel)?,
            horizon: c.horizon,
            standby_horizon: c.standby_horizon,
            standby_lag: c.standby_lag,
        };
        let mut freed = 0u64;
        (sift_rs_fsm_repack_lists(
            core::ptr::from_mut(c).cast(),
            rel,
            &env,
            new_hw,
            mode,
            &mut freed,
        ))?;
        Ok(freed)
    }
}
pub(crate) fn coalesce_lists_inner(c: &mut CFsmCtx, target: c_int) -> Result<bool, SiftError> {
    unsafe {
        if c.in_reclaim || c.coalesced {
            return Ok(false);
        }
        c.coalesced = true;
        ctx_exclusive_inner(c)?;
        let mut small = false;
        {
            let root_buf = read_root_inner(c.rel, BUFFER_LOCK_SHARE)?;
            let qblocks = fsm_meta_mut(root_buf.page).quarantine_blocks;
            let mut lag = 0u64;
            (sift_rs_fsm_quarantine_lag(c.rel, qblocks, c.standby_lag, &mut lag))?;
            (sift_rs_fsm_coalesce_lists_should_repack(
                root_buf.page.cast_const(),
                c.exclusive,
                c.standby_horizon,
                c.horizon,
                lag,
                c.vacuum_reading,
                &mut small,
            ))?;
        }
        c.in_reclaim = true;
        let changed = if small {
            let _ = repack_lists_inner(c, ptr::null_mut(), 1)?;
            true
        } else {
            let mut ch = false;
            (sift_rs_fsm_coalesce_window(core::ptr::from_mut(c).cast(), target, &mut ch))?;
            ch
        };
        c.in_reclaim = false;
        Ok(changed)
    }
}
fn release_class(
    rel: *mut sift_abi::HostRel,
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
    x: &mut CSiftXlog,
    root: *mut u8,
    q: *mut CSiftFsmPageHdr,
    eligible: &[bool],
    first: usize,
    limit: usize,
) -> Result<usize, SiftError> {
    unsafe {
        let mut pieces = [SiftFsmExtent {
            start: 0,
            nblocks: 0,
            fence: 0,
        }; SIFT_FSM_PAGE_CAP];
        let mut slots = [0i32; SIFT_FSM_PAGE_CAP];
        let nentries = ((*q).nentries) as usize;
        let ext_base = q.add(1).cast::<SiftFsmExtent>();
        let cls = release_class(c.rel, root, x, &*ext_base.add(first))?;
        let mut n = 0usize;
        for i in first..nentries {
            if n >= limit {
                break;
            }
            let mut piece = *ext_base.add(i);
            if piece.nblocks == 0 || !eligible[i] || release_class(c.rel, root, x, &piece)? != cls {
                continue;
            }
            piece.fence = 0;
            if cls == SIFT_FSM_NCLASSES as c_int {
                let mut k = 0u32;
                for j in 0..piece.nblocks {
                    if !slab_can_put_inner(c.rel, root, x, piece.start + j)? {
                        break;
                    }
                    slab_put_inner(c.rel, x, root, piece.start + j)?;
                    k = j + 1;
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
            n = (push_class_in_inner(c, x, root, cls, pieces.as_ptr(), n as c_int)?) as usize;
        }
        sift_rs_fsm_apply_promoted(
            fsm_meta_mut(root),
            fsm_v2_mut(root),
            ext_base,
            nentries as u32,
            opt_slice(slots.as_ptr(), (n as i32).max(0) as usize),
            opt_slice(pieces.as_ptr(), (n as i32).max(0) as usize),
            n as i32,
        );
        Ok(n)
    }
}
fn reclaim_head_inner(
    c: &mut CFsmCtx,
    head: u32,
    lag: u64,
    promoted: &mut usize,
) -> Result<bool, SiftError> {
    unsafe {
        sift_f2_pg_phase_visit(3);
        let before = *promoted;
        let mut copy = [0u8; BLCKSZ];
        {
            let hbuf =
                read_list_page_inner(c.rel, head, SIFT_FSM_CLASS_QUEUE, BUFFER_LOCK_EXCLUSIVE)?;
            copy.copy_from_slice(hbuf.bytes());
        }
        let mut eligible = [false; SIFT_FSM_QUEUE_CAP];
        let mut conflict = 0u64;
        (sift_rs_fsm_eval_quarantine_head(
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
        ))?;
        loop {
            pg_check_interrupts()?;
            let mut x = PgXlog::start(c.rel, c.buf0)?;
            let root_buf = read_root_inner(c.rel, BUFFER_LOCK_EXCLUSIVE)?;
            let root = x.register_owned(root_buf, 0)?;
            let hbuf =
                read_list_page_inner(c.rel, head, SIFT_FSM_CLASS_QUEUE, BUFFER_LOCK_EXCLUSIVE)?;
            let page = x.register_owned(hbuf, 0)?;
            let q = list_page_mut(page);
            let nentries = q.nentries as usize;
            let first = eligible[..nentries]
                .iter()
                .position(|&e| e)
                .unwrap_or(nentries);
            if first == nentries || *promoted == RECLAIM_BATCH_EXTENTS {
                if nentries == 0 {
                    let m = fsm_meta_mut(root);
                    m.quarantine_head = q.next_blk;
                    if m.quarantine_tail == head {
                        m.quarantine_tail = INVALID_BLOCK_NUMBER;
                    }
                    slab_put_inner(c.rel, &mut x.raw, root, head)?;
                    sift_fsm_root_seal(root);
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
            if *promoted == before && !c.exclusive {
                sift_f2_pg_wal_conflict_try(c.rel, conflict)?;
            }
            *promoted += n;
            sift_f2_pg_phase_visit(1);
            let mut more = false;
            (sift_rs_fsm_compact_queue(
                page,
                eligible.as_mut_ptr(),
                SIFT_FSM_QUEUE_CAP,
                &mut more,
            ))?;
            if fsm_v2_mut(root).quarantine_min_count == 0 {
                (sift_rs_fsm_quarantine_refresh(
                    c.rel,
                    root,
                    (q as *const CSiftFsmPageHdr).cast(),
                ))?;
            }
            sift_fsm_root_seal(root);
            x.finish()?;
            if !more {
                return Ok(*promoted > before);
            }
        }
    }
}
pub(crate) fn reclaim_batch_inner(c: &mut CFsmCtx) -> Result<(), SiftError> {
    reclaim_batch_impl(c, true)
}
fn reclaim_batch_impl(c: &mut CFsmCtx, recycle_empty: bool) -> Result<(), SiftError> {
    unsafe {
        sift_f2_pg_phase_visit(4);
        if c.in_reclaim || c.reclaimed_batch {
            return Ok(());
        }
        c.in_reclaim = true;
        ctx_exclusive_inner(c)?;
        c.reclaimed_batch = true;
        let mut promoted = 0usize;
        while RECLAIM_BATCH_EXTENTS > promoted {
            let root_buf = read_root_inner(c.rel, BUFFER_LOCK_EXCLUSIVE)?;
            let (m, v2) = (*fsm_meta_mut(root_buf.page), *fsm_v2_mut(root_buf.page));
            let (head, mut lag) = (m.quarantine_head, 0u64);
            (sift_rs_fsm_quarantine_lag(c.rel, m.quarantine_blocks, c.standby_lag, &mut lag))?;
            // An empty quarantine head page (prepended by prepare_release_inner
            // before its release commits, or left behind after a swap/drain)
            // has quarantine_extents == 0 and quarantine_min_count == 0 with
            // quarantine_min_safexid == INVALID_FULL_XID (0); do not treat 0 as
            // a matured entry and pass it to sift_rs_fsm_queue_select.
            if head == INVALID_BLOCK_NUMBER
                || (v2.quarantine_min_count == 0 && m.quarantine_extents == 0)
                || !sift_f2_fsm::ops::fsm_xid_matured(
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
                let hb =
                    read_list_page_inner(c.rel, head, SIFT_FSM_CLASS_QUEUE, BUFFER_LOCK_SHARE)?;
                page_lsn(hb.page)
            };
            if !payload_replayed_inner(c.rel, sift_f2_pg_buf_page(c.buf0), head_lsn) {
                break;
            }
            let fits = promoted == 0 && sift_rs_fsm_fits_repack(&m);
            drop(root_buf);
            let indexed = if fits {
                false
            } else {
                let mut ok = false;
                (sift_rs_fsm_queue_select(c.rel, head, v2.quarantine_min_safexid, &mut ok))?;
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
        if recycle_empty && !c.keep_empty {
            {
                let _ = sift_fsm_recycle_empty_slabs(c, RECLAIM_BATCH_EXTENTS as u32);
            }
        }
        c.in_reclaim = false;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_fsm_reclaim_batch(c: *mut CFsmCtx) {
    unsafe {
        let rel = (*c).rel;
        pg_call_res(rel, || reclaim_batch_inner(&mut *c));
    }
}
pub(crate) fn reclaim_maintenance_inner(rel: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    unsafe {
        let (idle, needs_struct_or_recycle, q_blocks, q_extents, q_min_count, q_min_safexid) = {
            let root_buf = read_root_inner(rel, BUFFER_LOCK_SHARE)?;
            let mut is_idle = false;
            (sift_rs_fsm_root_is_maint_idle(root_buf.page.cast_const(), &mut is_idle))?;
            if is_idle {
                (true, false, 0, 0, 0, 0)
            } else {
                let page_arr: &[u8; BLCKSZ] = &*root_buf.page.cast_const().cast::<[u8; BLCKSZ]>();
                let needs = sift_f2_fsm::slab_ops::root_needs_struct_or_recycle(page_arr)?;
                let (m, v2) = (*fsm_meta_mut(root_buf.page), *fsm_v2_mut(root_buf.page));
                (
                    false,
                    needs,
                    m.quarantine_blocks,
                    m.quarantine_extents,
                    v2.quarantine_min_count,
                    v2.quarantine_min_safexid,
                )
            }
        };
        if idle {
            return Ok(());
        }
        let mut c = CFsmCtx {
            rel,
            ..CFsmCtx::default()
        };
        if !needs_struct_or_recycle {
            ctx_horizon_inner(&mut c)?;
            let mut lag = 0u64;
            (sift_rs_fsm_quarantine_lag(rel, q_blocks, c.standby_lag, &mut lag))?;
            if (q_min_count == 0 && q_extents == 0)
                || !sift_f2_fsm::ops::fsm_xid_matured(
                    q_min_safexid,
                    c.exclusive,
                    c.standby_horizon,
                    c.vacuum_reading,
                    c.horizon,
                    lag,
                )
            {
                return Ok(());
            }
        }
        ctx_lock_inner(&mut c)?;
        let res = (|| {
            let _ = reclaim_struct_batch_inner(&mut c, SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES as u32)?;
            reclaim_batch_impl(&mut c, false)?;
            if !c.keep_empty {
                {
                    let _ = sift_fsm_reclaim_online_slabs(
                        (&raw mut c).cast(),
                        RECLAIM_BATCH_EXTENTS as u32,
                    );
                }
            }
            Ok(())
        })();
        sift_f2_pg_buf_unlock_release(c.buf0);
        res
    }
}
pub fn sift_fsm_reclaim_maintenance(rel: *mut sift_abi::HostRel) {
    pg_call_res(rel, || reclaim_maintenance_inner(rel));
}
pub(crate) fn reclaim_locked_inner(c: &mut CFsmCtx, new_hw: *mut u32) -> Result<u64, SiftError> {
    unsafe {
        let outer = !c.in_reclaim;
        ctx_exclusive_inner(c)?;
        c.in_reclaim = true;
        let mut freed = if outer {
            reclaim_struct_batch_inner(c, u32::MAX)?
        } else {
            0
        };
        if !new_hw.is_null() {
            sift_fsm_recycle_tail_slabs(c);
        }
        freed += repack_lists_inner(c, new_hw, 0)?;
        if outer && new_hw.is_null() && !c.keep_empty {
            let _ = sift_fsm_recycle_and_trim_slabs(core::ptr::from_mut(c).cast(), u32::MAX);
        }
        c.in_reclaim = !outer;
        Ok(freed)
    }
}
fn queue_head_record_inner(c: &mut CFsmCtx) -> Result<bool, SiftError> {
    unsafe {
        sift_f2_pg_phase_visit(5);
        let mut x = PgXlog::start(c.rel, INVALID_BUFFER)?;
        let root_buf = read_root_inner(c.rel, BUFFER_LOCK_EXCLUSIVE)?;
        let root = x.register_owned(root_buf, 0)?;
        let blk = slab_take_inner(c.rel, &mut x.raw, root)?;
        if blk == INVALID_BLOCK_NUMBER {
            x.abort();
            return Ok(false);
        }
        let m = fsm_meta_mut(root);
        let mut forest = <CFsmQueueForest as sift_pg_base::zero::FromZeros>::new_zeroed();
        (sift_rs_fsm_queue_load(c.rel, m.quarantine_head, &mut forest))?;
        let nbuf = PgBuf::new_blk(c.rel, blk)?;
        let page = x.register_owned(nbuf, GENERIC_XLOG_FULL_IMAGE)?;
        sift_fsm_init_list_page(
            page,
            SIFT_FSM_CLASS_QUEUE,
            SIFT_FSM_PAGE_DEFERRED,
            m.quarantine_head,
        );
        (sift_rs_fsm_queue_push(&mut forest, blk, page.add(SIFT_PAGE_DATA_OFFSET)))?;
        if m.quarantine_head == INVALID_BLOCK_NUMBER {
            m.quarantine_tail = blk;
        }
        m.quarantine_head = blk;
        sift_fsm_list_seal(page);
        sift_fsm_root_seal(root);
        x.finish()?;
        Ok(true)
    }
}
pub(crate) fn queue_new_head_inner(c: &mut CFsmCtx) -> Result<(), SiftError> {
    pg_check_interrupts()?;
    if !queue_head_record_inner(c)? {
        grow_meta_inner(c)?;
        if !queue_head_record_inner(c)? {
            return Err(SiftError::corrupt_index(
                "The allocator could not prepend a quarantine page after growing its reserve."
                    .to_owned(),
            ));
        }
    }
    Ok(())
}
pub(crate) fn release_room_inner(rel: *mut sift_abi::HostRel, n: c_int) -> Result<bool, SiftError> {
    let mut room = false;
    unsafe { sift_rs_fsm_release_room(rel, n, &mut room) }?;
    Ok(room)
}
pub(crate) fn release_mvcc_in_inner(
    rel: *mut sift_abi::HostRel,
    x: *mut CSiftXlog,
    root: *mut u8,
    ext: &[CSiftExtent],
    safexid: u64,
) -> Result<(), SiftError> {
    unsafe {
        let m = fsm_meta_mut(root);
        let head = m.quarantine_head;
        if head == INVALID_BLOCK_NUMBER {
            if m.quarantine_tail != INVALID_BLOCK_NUMBER {
                return Err(SiftError::corrupt_index(
                    "The quarantine has a tail without a head.",
                ));
            }
            return Err(SiftError::corrupt_index(format!(
                "The queue of released extents has no room for {}: no room was made for them.",
                ext.len()
            )));
        }
        let hbuf = read_list_page_inner(rel, head, SIFT_FSM_CLASS_QUEUE, BUFFER_LOCK_EXCLUSIVE)?;
        let mut room = false;
        (sift_rs_fsm_queue_head_has_room(hbuf.page.cast_const(), ext.len() as i32, &mut room))?;
        if !room {
            return Err(SiftError::corrupt_index(format!(
                "The queue of released extents has no room for {}: no room was made for them.",
                ext.len()
            )));
        }
        let (mut page, raw_hbuf) = (ptr::null_mut(), hbuf.buf);
        let r = sift_f2_pg_xlog_register_try(x, raw_hbuf, 0, &mut page);
        if r.is_ok() {
            let _ = hbuf.into_raw();
        }
        r?;
        sift_f2_pg_phase_visit(1);
        sift_rs_fsm_release_mvcc_in(root, page, ext.as_ptr(), ext.len() as i32, safexid)
    }
}
