use crate::f2::consts::SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES;
use crate::f2::manifest::CSiftExtent;
use crate::f2::manifest::common::SIFT_COMPAT_PACK_OWNERS;
use crate::f2::manifest::fsm::alloc::sift_rs_fsm_struct_release_room;
use crate::f2::manifest::fsm::core::sift_fsm_quarantine_note;
use crate::f2::manifest::fsm::ops::{
    CRsEmptyVictim, CRsHostMovePlan, CRsStructDrainEval, CRsSuffixVictim,
    SiftRsFsmEvalStructHeadDrainArgs, sift_rs_fsm_append_queue_entries,
    sift_rs_fsm_eval_struct_head_drain, sift_rs_fsm_validate_struct_entries,
};
use crate::f2::manifest::fsm::page::sift_fsm_root_seal;
use crate::f2::manifest::fsm::release_guard::{CFsmExtVec, sift_rs_fsm_release_guard};
use crate::f2::manifest::fsm::rt::{
    ctx_exclusive_inner, fsm_meta_mut, fsm_v2_mut, list_page_mut, push_free_run_inner,
    read_list_page_inner, read_root_inner, set_chain_flag_inner, set_high_water_inner,
    sift_fsm_high_water, sift_fsm_init_list_page, sift_fsm_list_seal,
};
use crate::f2::manifest::fsm::rt_chain::{chain_read_buf_inner, spill_root_slab_inner};
use crate::f2::manifest::fsm::rt_lists::{
    push_class_in_inner, slab_can_put_inner, slab_contains_in_inner, slab_put_inner,
    slab_take_inner,
};
use crate::f2::manifest::fsm::rt_reclaim::release_mvcc_in_inner;
use crate::f2::manifest::fsm::rt_slab::{claim_slab_inner, grow_meta_inner};
use crate::f2::manifest::fsm::slab_sweep::{
    CRsEmptyDropOut, CRsSuffixTrimOut, SiftRsFsmApplyHostMoveArgs, SiftRsFsmStampDetachedPageArgs,
    sift_rs_fsm_advance_struct_head, sift_rs_fsm_apply_empty_victim, sift_rs_fsm_apply_host_move,
    sift_rs_fsm_apply_suffix_victim, sift_rs_fsm_stamp_detached_page,
    sift_rs_fsm_validate_host_move,
};
use crate::f2::manifest::fsm_quarantine::{
    CFsmQueueForest, sift_rs_fsm_queue_load, sift_rs_fsm_queue_push,
};
use crate::f2::manifest::pg_io::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, CFsmCtx, CReleaseBatch, CSiftFsmPageHdr, CSiftRetire,
    CSiftXlog, GENERIC_XLOG_FULL_IMAGE, PgBuf, PgXlog, SIFT_FSM_BLKNO, pg_check_interrupts,
    sift_f2_pg_buf_blkno, sift_f2_pg_buf_page, sift_f2_pg_f24_write_allowed,
    sift_f2_pg_format_version, sift_f2_pg_meta_memo_inval, sift_f2_pg_phase_visit,
    sift_f2_pg_point_try, sift_f2_pg_rel_is_new_file, sift_f2_pg_rel_needs_wal,
    sift_f2_pg_standby_replay_floor, sift_f2_pg_struct_epoch_advance,
    sift_f2_pg_struct_epoch_bump_stat, sift_f2_pg_struct_epoch_floor,
    sift_f2_pg_struct_reuse_log_try, sift_f2_pg_xlog_register_try,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_f2_fsm::wire::{
    SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_PAGE_DEFERRED,
    SIFT_FSM_PAGE_STRUCT_BATCH, SIFT_FSM_ROOT_SLABS, SIFT_FSM_ROOT_SLABS_V3,
    SIFT_FSM_STRUCT_FENCE_OFF, SIFT_FSM_VERSION, SiftFsmExtent, SiftFsmStructFence,
};
use sift_f2_manifest::meta::meta_seal_buf;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
const SIFT_F24_FSM_STRUCT_HEAD: u64 = 1 << 51;
use crate::f2::manifest::fsm::rt_slab::{fsm_struct_mut, root_slabs_hdr};
#[inline]
pub(crate) unsafe fn fsm_fence_mut<'a>(root: *mut u8) -> &'a mut SiftFsmStructFence {
    unsafe {
        &mut *root
            .add(SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF)
            .cast::<SiftFsmStructFence>()
    }
}
pub(crate) use crate::f2::manifest::fsm::rt_reclaim::page_lsn;
#[inline]
pub(crate) unsafe fn root_has_replay_fence(root: *const u8) -> bool {
    let pd_upper = unsafe { ptr::read_unaligned(root.add(14).cast::<u16>()) } as usize;
    pd_upper == SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF
}
/* ---- Structural Queue (formerly core/f2/fsm/struct_queue.c) ---- */
pub(crate) unsafe fn payload_replayed_inner(
    rel: *mut sift_abi::HostRel,
    meta: *const u8,
    qpage_lsn: u64,
) -> bool {
    unsafe {
        let lsn = if qpage_lsn == 0 {
            page_lsn(meta)
        } else {
            qpage_lsn
        };
        let cm = &*meta
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftColMetaPageData>();
        (cm.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) == 0
            || !sift_f2_pg_rel_needs_wal(rel)
            || sift_f2_pg_rel_is_new_file(rel)
            || lsn <= sift_f2_pg_standby_replay_floor()
    }
}
pub(crate) unsafe fn xlog_root_inner(
    rel: *mut sift_abi::HostRel,
    x: *mut CSiftXlog,
) -> Result<*mut u8, SiftError> {
    unsafe {
        let xr = &*x;
        for i in 0..xr.n.max(0) as usize {
            if sift_f2_pg_buf_blkno(xr.buf[i]) == SIFT_FSM_BLKNO {
                return Ok(xr.page[i].cast());
            }
        }
        let buf = read_root_inner(rel, BUFFER_LOCK_EXCLUSIVE)?;
        let (mut page, raw_buf) = (ptr::null_mut(), buf.buf);
        let r = sift_f2_pg_xlog_register_try(x, raw_buf, 0, &mut page);
        if r.is_ok() {
            let _ = buf.into_raw();
        }
        r?;
        Ok(page)
    }
}
pub(crate) unsafe fn walk_struct_queue_inner(
    rel: *mut sift_abi::HostRel,
    root: *mut u8,
    out: *mut CFsmExtVec,
    pages: &mut CFsmExtVec,
) -> Result<(), SiftError> {
    if unsafe { fsm_meta_mut(root).version } != SIFT_FSM_VERSION {
        return Ok(());
    }
    let (first, q) = unsafe { ((*out).n, *fsm_struct_mut(root)) };
    let tail = crate::manifest::fsm::rt_lists::walk_list_inner(
        rel,
        q.head,
        SIFT_FSM_CLASS_STRUCT_Q,
        out,
        pages,
    )?;
    let got = (unsafe { (*out).n } - first) as u64;
    let bad_fence =
        unsafe { root_has_replay_fence(root) && fsm_fence_mut(root).epoch > q.struct_epoch };
    if tail != q.tail
        || got != u64::from(q.extents)
        || u64::from(q.extents) != q.blocks
        || q.reserved != 0
        || bad_fence
    {
        return Err(SiftError::corrupt_index(
            "The structural queue disagrees with the allocator root.",
        ));
    }
    unsafe {
        sift_rs_fsm_validate_struct_entries(
            opt_slice((*out).v.add(first), (*out).n - first),
            q.struct_epoch,
        )
    }
}
pub(crate) fn struct_release_room_inner(
    rel: *mut sift_abi::HostRel,
    n: c_int,
    check_pressure: bool,
) -> Result<bool, SiftError> {
    let mut room = false;
    unsafe { sift_rs_fsm_struct_release_room(rel, n, check_pressure, &mut room) }?;
    Ok(room)
}
use crate::f2::manifest::fsm::rt_slab::stats_fast_inner;
pub(crate) fn prepare_struct_tail_inner(c: &mut CFsmCtx, n: c_int) -> Result<(), SiftError> {
    unsafe {
        if struct_release_room_inner(c.rel, n, false)? {
            return Ok(());
        }
        if stats_fast_inner(c.rel)?.meta_free == 0 {
            grow_meta_inner(c)?;
        }
        let mut x = PgXlog::start(c.rel, c.buf0)?;
        let root = xlog_root_inner(c.rel, &mut x.raw)?;
        let q = fsm_struct_mut(root);
        let blk = slab_take_inner(c.rel, &mut x.raw, root)?;
        if blk == INVALID_BLOCK_NUMBER {
            return Err(SiftError::invariant(
                "the allocator reserves a page for the structural queue",
            ));
        }
        if q.tail == INVALID_BLOCK_NUMBER {
            q.head = blk;
        } else {
            let tbuf = read_list_page_inner(
                c.rel,
                q.tail,
                SIFT_FSM_CLASS_STRUCT_Q,
                BUFFER_LOCK_EXCLUSIVE,
            )?;
            let tail = x.register_owned(tbuf, 0)?;
            list_page_mut(tail).next_blk = blk;
            sift_fsm_list_seal(tail);
        }
        q.tail = blk;
        let nbuf = PgBuf::new_blk(c.rel, blk)?;
        let page = x.register_owned(nbuf, GENERIC_XLOG_FULL_IMAGE)?;
        sift_fsm_init_list_page(
            page,
            SIFT_FSM_CLASS_STRUCT_Q,
            SIFT_FSM_PAGE_DEFERRED,
            INVALID_BLOCK_NUMBER,
        );
        sift_fsm_list_seal(page);
        sift_fsm_root_seal(root);
        x.finish()
    }
}
fn append_entries_inner(
    page: *mut u8,
    ext: *const CSiftExtent,
    n: c_int,
    fence: u64,
) -> Result<(), SiftError> {
    let mut is_queue = false;
    unsafe {
        sift_rs_fsm_append_queue_entries(
            page,
            ext,
            n,
            fence,
            sift_f2_pg_f24_write_allowed(),
            sift_f2_pg_format_version() as u16,
            &mut is_queue,
        )
    }?;
    if is_queue {
        sift_f2_pg_phase_visit(1);
    }
    Ok(())
}
pub(crate) fn stage_batch_inner(
    rel: *mut sift_abi::HostRel,
    b: *mut CReleaseBatch,
    blk: u32,
) -> Result<(), SiftError> {
    unsafe {
        sift_f2_pg_phase_visit(6);
        let batch = &mut *b;
        let mut flags = SIFT_FSM_PAGE_DEFERRED;
        if batch.cls == SIFT_FSM_CLASS_STRUCT_Q {
            flags |= SIFT_FSM_PAGE_STRUCT_BATCH;
        }
        {
            let root = read_root_inner(rel, BUFFER_LOCK_SHARE)?;
            sift_rs_fsm_release_guard(rel, root.page, batch.ext, batch.used)?;
        }
        let mut x = PgXlog::start(rel, INVALID_BUFFER)?;
        let nbuf = PgBuf::new_blk(rel, blk)?;
        let page = x.register_owned(nbuf, GENERIC_XLOG_FULL_IMAGE)?;
        sift_fsm_init_list_page(page, batch.cls, flags, batch.head);
        append_entries_inner(page, batch.ext, batch.used, 0)?;
        x.finish()?;
        if batch.head == INVALID_BLOCK_NUMBER {
            batch.tail = blk;
        }
        batch.head = blk;
        batch.used = 0;
        Ok(())
    }
}
fn fence_batch_inner(
    rel: *mut sift_abi::HostRel,
    b: &CReleaseBatch,
    fence: u64,
    head: &mut u32,
    tail: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        sift_f2_pg_phase_visit(7);
        let mut blk = b.head;
        let is_queue = b.cls == SIFT_FSM_CLASS_QUEUE;
        let mut forest = <CFsmQueueForest as FromZeros>::new_zeroed();
        if is_queue {
            (sift_rs_fsm_queue_load(rel, *head, &mut forest))?;
        }
        let mut left = b.count;
        while left > 0 {
            let mut x = PgXlog::start(rel, INVALID_BUFFER)?;
            let lbuf = read_list_page_inner(rel, blk, b.cls, BUFFER_LOCK_EXCLUSIVE)?;
            let page = x.register_owned(lbuf, 0)?;
            let (mut n, mut old_next) = (0u32, INVALID_BLOCK_NUMBER);
            (sift_rs_fsm_stamp_detached_page(SiftRsFsmStampDetachedPageArgs {
                page,
                blk,
                cls: b.cls,
                left,
                batch_tail: b.tail,
                fence,
                is_queue,
                new_queue_next: *head,
                out_n: &mut n,
                out_old_next: &mut old_next,
            }))?;
            left -= n as i32;
            if is_queue {
                (sift_rs_fsm_queue_push(&mut forest, blk, page.add(SIFT_PAGE_DATA_OFFSET)))?;
                if *head == INVALID_BLOCK_NUMBER {
                    *tail = blk;
                }
                *head = blk;
                sift_fsm_list_seal(page);
            }
            blk = old_next;
            x.finish()?;
        }
        Ok(())
    }
}
fn xlog_register_list_page(
    rel: *mut sift_abi::HostRel,
    x: *mut CSiftXlog,
    blk: u32,
    cls: u16,
) -> Result<*mut u8, SiftError> {
    let buf = read_list_page_inner(rel, blk, cls, BUFFER_LOCK_EXCLUSIVE)?;
    let (mut page, raw) = (ptr::null_mut(), buf.buf);
    let r = unsafe { sift_f2_pg_xlog_register_try(x, raw, 0, &mut page) };
    if r.is_ok() {
        let _ = buf.into_raw();
    }
    r?;
    Ok(page)
}
fn link_batch_inner(
    rel: *mut sift_abi::HostRel,
    x: *mut CSiftXlog,
    head: &mut u32,
    tail: &mut u32,
    b: &CReleaseBatch,
    fence: u64,
) -> Result<(), SiftError> {
    fence_batch_inner(rel, b, fence, head, tail)?;
    if b.cls == SIFT_FSM_CLASS_QUEUE {
        return Ok(());
    }
    if *tail == INVALID_BLOCK_NUMBER {
        *head = b.head;
    } else {
        let old = xlog_register_list_page(rel, x, *tail, b.cls)?;
        unsafe {
            list_page_mut(old).next_blk = b.head;
            sift_fsm_list_seal(old);
        }
    }
    *tail = b.tail;
    Ok(())
}
pub(crate) fn attach_batches_inner(
    rel: *mut sift_abi::HostRel,
    x: &mut CSiftXlog,
    release: *const CSiftRetire,
    safexid: u64,
) -> Result<(), SiftError> {
    unsafe {
        sift_f2_pg_phase_visit(8);
        let root = xlog_root_inner(rel, x)?;
        let r = &*release;
        let (s, p) = (&r.structural, &r.payload);
        if s.used > 0 {
            sift_rs_fsm_release_guard(rel, root, s.ext, s.used)?;
        }
        if p.used > 0 {
            sift_rs_fsm_release_guard(rel, root, p.ext, p.used)?;
        }
        if s.count > 0 {
            let q = fsm_struct_mut(root);
            let epoch = sift_f2_pg_struct_epoch_advance(q.struct_epoch);
            q.struct_epoch = epoch;
            if s.used > 0 {
                let tail = xlog_register_list_page(rel, x, q.tail, s.cls)?;
                append_entries_inner(tail, s.ext, s.used, epoch)?;
            } else {
                let (mut h, mut t) = (q.head, q.tail);
                link_batch_inner(rel, x, &mut h, &mut t, s, epoch)?;
                q.head = h;
                q.tail = t;
            }
            q.extents += s.count as u32;
            q.blocks += s.blocks;
        }
        if p.used > 0 {
            let slice = core::slice::from_raw_parts(p.ext, p.used as usize);
            release_mvcc_in_inner(rel, x, root, slice, safexid)?;
        } else if p.count > 0 {
            let m = fsm_meta_mut(root);
            let (mut h, mut t) = (m.quarantine_head, m.quarantine_tail);
            link_batch_inner(rel, x, &mut h, &mut t, p, safexid)?;
            m.quarantine_head = h;
            m.quarantine_tail = t;
            m.quarantine_extents += p.count as u32;
            m.quarantine_blocks += p.blocks;
            if m.version == SIFT_FSM_VERSION {
                let v2 = fsm_v2_mut(root);
                for _ in 0..p.count {
                    sift_fsm_quarantine_note(v2, safexid);
                }
            }
        }
        sift_fsm_root_seal(root);
        Ok(())
    }
}
fn prepare_replay_fence_inner(c: &mut CFsmCtx, set_head_cap: bool) -> Result<bool, SiftError> {
    unsafe {
        let mut x = PgXlog::start(c.rel, c.buf0)?;
        if set_head_cap {
            let p0 = x.register_borrowed(c.buf0, 0)?;
            {
                let m = &mut *p0.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>();
                if m.common.format_minor < SIFT_F2_FMT_2_4 {
                    m.common.format_minor = SIFT_F2_FMT_2_4;
                }
                m.common.compat_flags |= SIFT_F24_FSM_STRUCT_HEAD;
                let sz = m.common.struct_size as usize;
                meta_seal_buf(&mut *p0.cast::<[u8; BLCKSZ]>(), sz);
            }
            x.finish()?;
            sift_f2_pg_meta_memo_inval(c.rel);
            return Ok(true);
        }
        let root = xlog_root_inner(c.rel, &mut x.raw)?;
        let no_work = fsm_meta_mut(root).version != SIFT_FSM_VERSION
            || fsm_struct_mut(root).blocks == 0
            || (*root_slabs_hdr(root)).nslabs <= SIFT_FSM_ROOT_SLABS as u32;
        if no_work {
            x.abort();
            return Ok(true);
        }
        if !(spill_root_slab_inner(c, &mut x.raw, root, SIFT_FSM_ROOT_SLABS as u32)?) {
            x.abort();
            return Ok(false);
        }
        sift_fsm_root_seal(root);
        x.finish()?;
        Ok(true)
    }
}
fn reclaim_struct_head(
    c: &mut CFsmCtx,
    limit: u32,
    oldest: u64,
    replayed: u64,
    root_lsn: &mut u64,
    drain: bool,
    need_cap: &mut bool,
) -> Result<u32, SiftError> {
    unsafe {
        let rel = c.rel;
        let mut x = PgXlog::start(rel, c.buf0)?;
        let root = xlog_root_inner(rel, &mut x.raw)?;
        if fsm_meta_mut(root).version != SIFT_FSM_VERSION {
            x.abort();
            return Ok(0);
        }
        let q = fsm_struct_mut(root);
        if q.head == INVALID_BLOCK_NUMBER {
            x.abort();
            return Ok(0);
        }
        if *root_lsn == 0 {
            *root_lsn = page_lsn(root);
        }
        let head = q.head;
        let hbuf = read_list_page_inner(rel, head, SIFT_FSM_CLASS_STRUCT_Q, BUFFER_LOCK_EXCLUSIVE)?;
        let page = x.register_owned(hbuf, 0)?;
        let meta = &*sift_f2_pg_buf_page(c.buf0)
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftColMetaPageData>();
        let f24_ok = sift_f2_pg_f24_write_allowed()
            && sift_f2_pg_format_version() >= i32::from(SIFT_F2_FMT_2_4)
            && meta.common.format_minor >= SIFT_F2_FMT_2_4;
        let allow_head = f24_ok && (meta.common.compat_flags & SIFT_F24_FSM_STRUCT_HEAD) != 0;
        let mut ev = CRsStructDrainEval::default();
        sift_rs_fsm_eval_struct_head_drain(SiftRsFsmEvalStructHeadDrainArgs {
            root_page: root.cast_const(),
            head_page: page.cast_const(),
            head_blk: head,
            limit,
            oldest_reader_epoch: oldest,
            replayed_lsn: replayed,
            root_lsn: *root_lsn,
            page_lsn: page_lsn(page),
            drain_tail: drain,
            f24_ext_write_allowed: sift_f2_pg_f24_write_allowed(),
            format_version: sift_f2_pg_format_version() as u16,
            meta_format_minor: meta.common.format_minor,
            meta_compat_flags: meta.common.compat_flags,
            out: &mut ev,
        })?;
        if ev.kind == 1 || ev.kind == 2 {
            sift_f2_pg_struct_epoch_bump_stat(c_int::from(ev.kind));
        }
        if ev.kind == 3 {
            x.abort();
            *need_cap = true;
            return Ok(0);
        }
        let mut fenced = false;
        if ev.freshly_fenced && ev.has_fence {
            let new_upper = (SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF) as u16;
            ptr::write_unaligned(root.add(14).cast::<u16>(), new_upper);
            *fsm_fence_mut(root) = SiftFsmStructFence {
                epoch: ev.fence_epoch,
                lsn: ev.fence_lsn,
            };
            fenced = true;
        }
        let through = if ev.kind == 4 { ev.through } else { 0 };
        let p = list_page_mut(page);
        let old_head = p.pad;
        let live_ptr = (p as *const CSiftFsmPageHdr)
            .byte_add(24)
            .cast::<SiftFsmExtent>()
            .add(old_head as usize);
        let mut n = 0u32;
        if through != 0 && p.nentries > 0 && (*live_ptr).fence <= through {
            let first_blk = (*live_ptr).start;
            let in_slab = slab_contains_in_inner(rel, root, &mut x.raw, first_blk)?;
            let mut data = [SiftFsmExtent {
                start: 0,
                nblocks: 0,
                fence: 0,
            }; SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES];
            let max_n = p
                .nentries
                .min(limit)
                .min(SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES as u32);
            while n < max_n && (*live_ptr.add(n as usize)).fence <= through {
                let blk = (*live_ptr.add(n as usize)).start;
                if slab_contains_in_inner(rel, root, &mut x.raw, blk)? != in_slab {
                    break;
                }
                if in_slab {
                    if !slab_can_put_inner(rel, root, &mut x.raw, blk)? {
                        break;
                    }
                    slab_put_inner(rel, &mut x.raw, root, blk)?;
                } else {
                    data[n as usize] = SiftFsmExtent {
                        start: blk,
                        nblocks: 1,
                        fence: 0,
                    };
                }
                n += 1;
            }
            if !in_slab {
                n = push_class_in_inner(c, &mut x.raw, root, 0, data.as_ptr(), n as i32)? as u32;
            }
        }
        let unlink = n < limit
            && n == p.nentries
            && (drain || q.tail != head)
            && slab_can_put_inner(rel, root, &mut x.raw, head)?;
        if n == 0 && !unlink && !fenced {
            x.abort();
            return Ok(0);
        }
        if unlink {
            q.head = p.next_blk;
            if q.head == INVALID_BLOCK_NUMBER {
                q.tail = INVALID_BLOCK_NUMBER;
            }
            slab_put_inner(rel, &mut x.raw, root, head)?;
        }
        if n > 0 {
            sift_f2_pg_struct_reuse_log_try(rel, live_ptr, n)?;
        }
        sift_rs_fsm_advance_struct_head(page, n, allow_head)?;
        q.blocks -= u64::from(n);
        q.extents -= n;
        sift_fsm_root_seal(root);
        x.finish()?;
        Ok(n + u32::from(unlink))
    }
}
pub(crate) fn reclaim_struct_batch_inner(
    c: &mut CFsmCtx,
    max_pages: u32,
) -> Result<u64, SiftError> {
    unsafe {
        let rel = c.rel;
        let floor = sift_f2_pg_struct_epoch_floor(rel);
        if floor == 0 {
            return Ok(0);
        }
        let replayed = if sift_f2_pg_rel_needs_wal(rel) && !sift_f2_pg_rel_is_new_file(rel) {
            sift_f2_pg_standby_replay_floor()
        } else {
            u64::MAX
        };
        if replayed != u64::MAX
            && SIFT_FSM_ROOT_SLABS < SIFT_FSM_ROOT_SLABS_V3
            && !prepare_replay_fence_inner(c, false)?
        {
            ctx_exclusive_inner(c)?;
            claim_slab_inner(c)?;
            if !prepare_replay_fence_inner(c, false)? {
                return Err(SiftError::invariant(
                    "claiming a slab makes room for the structural replay fence",
                ));
            }
        }
        let (mut freed, mut root_lsn) = (0u64, 0u64);
        while freed < u64::from(max_pages) {
            let mut need_cap = false;
            let n = reclaim_struct_head(
                c,
                (u64::from(max_pages) - freed) as u32,
                floor,
                replayed,
                &mut root_lsn,
                max_pages == u32::MAX,
                &mut need_cap,
            )?;
            if need_cap {
                ctx_exclusive_inner(c)?;
                let _ = prepare_replay_fence_inner(c, true)?;
                continue;
            }
            if n == 0 {
                break;
            }
            freed += u64::from(n);
        }
        Ok(freed)
    }
}
/* ---- Direct Rust hooks for `slab_reclaim_api.rs` (formerly in core_f2_fsm_ext_pg.c) ---- */
pub(crate) unsafe fn exec_empty_victim_rs(
    ctx: *mut c_void,
    v: &CRsEmptyVictim,
    truncating: bool,
) -> Result<u32, SiftError> {
    unsafe {
        pg_check_interrupts()?;
        let c = &mut *ctx.cast::<CFsmCtx>();
        let mut x = PgXlog::start(c.rel, c.buf0)?;
        let _ = x.register_borrowed(c.buf0, 0)?;
        let root_buf = read_root_inner(c.rel, BUFFER_LOCK_EXCLUSIVE)?;
        let root = x.register_owned(root_buf, 0)?;
        let mut extra_buf: Option<PgBuf> = if v.owner_blk != SIFT_FSM_BLKNO {
            Some(chain_read_buf_inner(
                c.rel,
                v.owner_blk,
                BUFFER_LOCK_EXCLUSIVE,
            )?)
        } else {
            None
        };
        let prev_page = if v.lone_host && v.prev_blk != SIFT_FSM_BLKNO {
            let pbuf = chain_read_buf_inner(c.rel, v.prev_blk, BUFFER_LOCK_EXCLUSIVE)?;
            x.register_owned(pbuf, 0)?
        } else {
            ptr::null_mut()
        };
        let owner_page = if v.owner_blk != SIFT_FSM_BLKNO {
            if v.lone_host {
                extra_buf.as_ref().map_or(ptr::null_mut(), |b| b.page)
            } else if let Some(ebuf) = extra_buf.take() {
                x.register_owned(ebuf, 0)?
            } else {
                ptr::null_mut()
            }
        } else {
            ptr::null_mut()
        };
        let mut res = CRsEmptyDropOut::default();
        let hw = sift_fsm_high_water(c);
        (sift_rs_fsm_apply_empty_victim(root, owner_page, prev_page, v, hw, truncating, &mut res))?;
        if !res.accepted {
            x.abort();
            return Ok(u32::MAX);
        }
        if res.clear_chain_flag {
            set_chain_flag_inner(c, &mut x.raw, false)?;
        }
        if v.lone_host {
            drop(extra_buf);
        }
        if res.at_end {
            set_high_water_inner(c, &mut x.raw, res.new_hw)?;
        }
        x.finish()?;
        sift_f2_pg_point_try(c"sift-fsm-recycle-after-unlink".as_ptr())?;
        if !res.at_end {
            push_free_run_inner(c, v.start, v.nblocks)?;
        }
        Ok(res.nblocks)
    }
}
pub(crate) unsafe fn exec_host_move_rs(
    ctx: *mut c_void,
    p: &CRsHostMovePlan,
) -> Result<bool, SiftError> {
    unsafe {
        let c = &mut *ctx.cast::<CFsmCtx>();
        let mut x = PgXlog::start(c.rel, c.buf0)?;
        let _ = x.register_borrowed(c.buf0, 0)?;
        let root_buf = read_root_inner(c.rel, BUFFER_LOCK_EXCLUSIVE)?;
        let root = x.register_owned(root_buf, 0)?;
        let extra_buf = chain_read_buf_inner(c.rel, p.owner_blk, BUFFER_LOCK_EXCLUSIVE)?;
        let (mut valid, mut target_idx, mut new_blk) = (false, 0u32, INVALID_BLOCK_NUMBER);
        (sift_rs_fsm_validate_host_move(
            extra_buf.page.cast_const(),
            p,
            &mut valid,
            &mut target_idx,
            &mut new_blk,
        ))?;
        if !valid {
            x.abort();
            return Ok(false);
        }
        let prev_page = if p.prev_blk != SIFT_FSM_BLKNO {
            let pbuf = chain_read_buf_inner(c.rel, p.prev_blk, BUFFER_LOCK_EXCLUSIVE)?;
            x.register_owned(pbuf, 0)?
        } else {
            ptr::null_mut()
        };
        let nbuf = PgBuf::new_blk(c.rel, new_blk)?;
        let new_page = x.register_owned(nbuf, GENERIC_XLOG_FULL_IMAGE)?;
        let mut ok = false;
        (sift_rs_fsm_apply_host_move(SiftRsFsmApplyHostMoveArgs {
            root_page: root,
            owner_page: extra_buf.page.cast_const(),
            prev_page,
            new_page,
            plan: p,
            target_idx,
            new_blk,
            out_ok: &mut ok,
        }))?;
        if !ok {
            x.abort();
            return Ok(false);
        }
        x.finish()?;
        Ok(true)
    }
}
pub(crate) unsafe fn exec_suffix_victim_rs(
    ctx: *mut c_void,
    v: &CRsSuffixVictim,
) -> Result<u32, SiftError> {
    unsafe {
        pg_check_interrupts()?;
        let c = &mut *ctx.cast::<CFsmCtx>();
        let mut x = PgXlog::start(c.rel, c.buf0)?;
        let _ = x.register_borrowed(c.buf0, 0)?;
        let root_buf = read_root_inner(c.rel, BUFFER_LOCK_EXCLUSIVE)?;
        let root = x.register_owned(root_buf, 0)?;
        let owner_page = if v.owner_blk != SIFT_FSM_BLKNO {
            let obuf = chain_read_buf_inner(c.rel, v.owner_blk, BUFFER_LOCK_EXCLUSIVE)?;
            x.register_owned(obuf, 0)?
        } else {
            ptr::null_mut()
        };
        let mut res = CRsSuffixTrimOut::default();
        let hw = sift_fsm_high_water(c);
        (sift_rs_fsm_apply_suffix_victim(root, owner_page, v, hw, &mut res))?;
        if !res.accepted {
            x.abort();
            return Ok(0);
        }
        if res.at_end {
            set_high_water_inner(c, &mut x.raw, res.new_hw)?;
        }
        x.finish()?;
        if !res.at_end {
            push_free_run_inner(c, res.trim_start, res.trim_nblocks)?;
        }
        Ok(res.trim_nblocks)
    }
}
