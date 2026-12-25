//! Rust runtime orchestration for Format 2 FSM structural queue & slab_reclaim exec hooks
//! (`core/f2/fsm/struct_queue.c` + `core/f2/fsm/pg_ext.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::HostRel;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_f2_fsm::wire::{
    SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_PAGE_CAP, SIFT_FSM_PAGE_DEFERRED,
    SIFT_FSM_PAGE_STRUCT_BATCH, SIFT_FSM_POOL_SPAN, SIFT_FSM_ROOT_SLABS, SIFT_FSM_ROOT_SLABS_V3,
    SIFT_FSM_SLABS_OFF, SIFT_FSM_STRUCT_FENCE_OFF, SIFT_FSM_STRUCT_OFF, SIFT_FSM_VERSION,
    SiftFsmExtent, SiftFsmStructFence, SiftFsmStructQueue,
};
use sift_f2_manifest::meta::meta_seal_buf;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::fsm_alloc_ffi::sift_rs_fsm_struct_release_room;
use crate::f2_fsm_manifest_ffi::fsm_check::sift_rs_fsm_stats_fast;
use crate::f2_fsm_manifest_ffi::fsm_core::sift_fsm_quarantine_note;
use crate::f2_fsm_manifest_ffi::fsm_ops::{
    CRsEmptyVictim, CRsHostMovePlan, CRsStructDrainEval, CRsSuffixVictim,
    sift_rs_fsm_append_queue_entries, sift_rs_fsm_eval_struct_head_drain,
    sift_rs_fsm_validate_struct_entries,
};
use crate::f2_fsm_manifest_ffi::fsm_ops_ext::sift_fsm_root_seal;
use crate::f2_fsm_manifest_ffi::fsm_rt_chain::{chain_read_buf_inner, spill_root_slab_inner};
use crate::f2_fsm_manifest_ffi::fsm_rt_core::{
    ctx_exclusive_inner, ctx_lock_inner, fsm_meta_mut, fsm_v2_mut, list_page_mut,
    push_free_run_inner, read_list_page_inner, read_root_inner, set_chain_flag_inner,
    set_high_water_inner, sift_fsm_high_water, sift_fsm_init_list_page, sift_fsm_list_seal,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_lists::{
    push_class_in_inner, slab_can_put_inner, slab_contains_in_inner, slab_put_inner,
    slab_take_inner,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_reclaim::release_mvcc_in_inner;
use crate::f2_fsm_manifest_ffi::fsm_rt_slab::{claim_slab_inner, grow_meta_inner};
use crate::f2_fsm_manifest_ffi::fsm_slab_sweep_ffi::{
    CRsEmptyDropOut, CRsSuffixTrimOut, sift_rs_fsm_advance_struct_head,
    sift_rs_fsm_apply_empty_victim, sift_rs_fsm_apply_host_move, sift_rs_fsm_apply_suffix_victim,
    sift_rs_fsm_stamp_detached_page, sift_rs_fsm_validate_host_move,
};
use crate::f2_fsm_manifest_ffi::pg_io::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, CFsmCtx, CReleaseBatch, CSiftFsmPageHdr, CSiftRetire,
    CSiftXlog, GENERIC_XLOG_FULL_IMAGE, PgBuf, PgXlog, SIFT_FSM_BLKNO, pg_call_res,
    pg_check_interrupts, sift_f2_pg_buf_blkno, sift_f2_pg_buf_page, sift_f2_pg_buf_unlock_release,
    sift_f2_pg_f24_write_allowed, sift_f2_pg_format_version, sift_f2_pg_meta_memo_inval,
    sift_f2_pg_phase_visit, sift_f2_pg_point_try, sift_f2_pg_rel_is_new_file,
    sift_f2_pg_rel_needs_wal, sift_f2_pg_standby_replay_floor, sift_f2_pg_struct_epoch_advance,
    sift_f2_pg_struct_epoch_attach, sift_f2_pg_struct_epoch_bump_stat,
    sift_f2_pg_struct_epoch_floor, sift_f2_pg_struct_reuse_log_try, sift_f2_pg_xlog_register_try,
};
use crate::f2_fsm_manifest_ffi::{CSiftExtent, CSiftFsmSlabTableHdr, CSiftFsmStats};
use crate::guard::host_try;
use crate::r3_f2_fm_ffi::fsm_quarantine::{
    CFsmQueueForest, sift_rs_fsm_queue_load, sift_rs_fsm_queue_push,
};
use crate::r3_f2_fm_ffi::fsm_release_guard::{CExtVec, sift_rs_fsm_release_guard};

const SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES: usize = 64;
const SIFT_COMPAT_PACK_OWNERS: u64 = 1 << 23;
const SIFT_F24_FSM_STRUCT_HEAD: u64 = 1 << 51;

#[inline]
unsafe fn root_slabs_hdr(root: *mut u8) -> *mut CSiftFsmSlabTableHdr {
    unsafe { root.add(SIFT_PAGE_DATA_OFFSET + SIFT_FSM_SLABS_OFF).cast() }
}

#[inline]
unsafe fn fsm_struct_mut<'a>(root: *mut u8) -> &'a mut SiftFsmStructQueue {
    unsafe {
        &mut *root
            .add(SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_OFF)
            .cast::<SiftFsmStructQueue>()
    }
}

#[inline]
pub(crate) unsafe fn fsm_fence_mut<'a>(root: *mut u8) -> &'a mut SiftFsmStructFence {
    unsafe {
        &mut *root
            .add(SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF)
            .cast::<SiftFsmStructFence>()
    }
}

#[inline]
pub(crate) unsafe fn page_lsn(page: *const u8) -> u64 {
    let lo = unsafe { ptr::read_unaligned(page.cast::<u32>()) };
    let hi = unsafe { ptr::read_unaligned(page.add(4).cast::<u32>()) };
    (u64::from(lo) << 32) | u64::from(hi)
}

#[inline]
pub(crate) unsafe fn root_has_replay_fence(root: *const u8) -> bool {
    let pd_upper = unsafe { ptr::read_unaligned(root.add(14).cast::<u16>()) } as usize;
    pd_upper == SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF
}

/* ---- Structural Queue (formerly core/f2/fsm/struct_queue.c) ---- */

pub(crate) unsafe fn payload_replayed_inner(
    rel: *mut c_void,
    meta: *const u8,
    qpage_lsn: u64,
) -> bool {
    // SAFETY: inspects metapage compat flags and standby replay floor.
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
    rel: *mut c_void,
    x: *mut CSiftXlog,
) -> Result<*mut u8, SiftError> {
    // SAFETY: checks if `SIFT_FSM_BLKNO` is already registered in `x`.
    let xr = unsafe { &*x };
    for i in 0..xr.n.max(0) as usize {
        if unsafe { sift_f2_pg_buf_blkno(xr.buf[i]) } == SIFT_FSM_BLKNO {
            return Ok(xr.page[i]);
        }
    }
    let buf = read_root_inner(rel, BUFFER_LOCK_EXCLUSIVE)?;
    let mut page = ptr::null_mut();
    let raw_buf = buf.buf;
    let r = host_try(|eb| unsafe { sift_f2_pg_xlog_register_try(x, raw_buf, 0, &mut page, eb) });
    if r.is_ok() {
        let _ = buf.into_raw();
    }
    r?;
    Ok(page)
}

pub(crate) unsafe fn walk_struct_queue_inner(
    rel: *mut c_void,
    root: *mut u8,
    out: *mut CExtVec,
    pages: *mut CExtVec,
) -> Result<(), SiftError> {
    if unsafe { fsm_meta_mut(root).version } != SIFT_FSM_VERSION {
        return Ok(());
    }
    let first = unsafe { (*out).n };
    let q = unsafe { *fsm_struct_mut(root) };
    let tail =
        super::fsm_rt_lists::walk_list_inner(rel, q.head, SIFT_FSM_CLASS_STRUCT_Q, out, pages)?;
    let got = (unsafe { (*out).n } - first) as u64;
    let bad_fence =
        unsafe { root_has_replay_fence(root) && fsm_fence_mut(root).epoch > q.struct_epoch };
    if tail != q.tail
        || got != u64::from(q.extents)
        || u64::from(q.extents) != q.blocks
        || q.reserved != 0
        || bad_fence
    {
        return Err(SiftError::CorruptIndex {
            msg: "The structural queue disagrees with the allocator root.".to_owned(),
            detail: String::new(),
        });
    }
    host_try(|eb| unsafe {
        sift_rs_fsm_validate_struct_entries(
            (*out).v.add(first),
            (*out).n - first,
            q.struct_epoch,
            eb,
        )
    })
}

/// Direct C-ABI export replacing `sift_fsm_walk_struct_queue`.
///
/// # Safety
/// `rel`, `root`, `out`, and `pages` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_walk_struct_queue(
    rel: *mut c_void,
    root: *mut u8,
    out: *mut CExtVec,
    pages: *mut CExtVec,
) {
    pg_call_res(rel, || unsafe {
        walk_struct_queue_inner(rel, root, out, pages)
    });
}

pub(crate) fn struct_release_room_inner(
    rel: *mut c_void,
    n: c_int,
    check_pressure: bool,
) -> Result<bool, SiftError> {
    let mut room = false;
    host_try(|eb| unsafe {
        sift_rs_fsm_struct_release_room(rel.cast::<HostRel>(), n, check_pressure, &mut room, eb)
    })?;
    Ok(room)
}

/// Direct C-ABI export replacing `sift_fsm_struct_release_room`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_struct_release_room(rel: *mut c_void, n: c_int) -> bool {
    pg_call_res(rel, || struct_release_room_inner(rel, n, false))
}

fn stats_fast_inner(rel: *mut c_void) -> Result<CSiftFsmStats, SiftError> {
    let mut st = CSiftFsmStats::default();
    host_try(|eb| unsafe { sift_rs_fsm_stats_fast(rel.cast::<HostRel>(), &mut st, eb) })?;
    Ok(st)
}

pub(crate) fn prepare_struct_tail_inner(c: &mut CFsmCtx, n: c_int) -> Result<(), SiftError> {
    if struct_release_room_inner(c.rel, n, false)? {
        return Ok(());
    }
    if stats_fast_inner(c.rel)?.meta_free == 0 {
        grow_meta_inner(c)?;
    }
    let mut x = PgXlog::start(c.rel, c.buf0)?;
    let root = unsafe { xlog_root_inner(c.rel, &mut x.raw)? };
    let q = unsafe { fsm_struct_mut(root) };
    let blk = unsafe { slab_take_inner(c.rel, &mut x.raw, root)? };
    if blk == INVALID_BLOCK_NUMBER {
        return Err(SiftError::Invariant {
            msg: "the allocator reserves a page for the structural queue".to_owned(),
        });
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
        unsafe {
            list_page_mut(tail).next_blk = blk;
            sift_fsm_list_seal(tail);
        }
    }
    q.tail = blk;
    let nbuf = PgBuf::new_blk(c.rel, blk)?;
    let page = x.register_owned(nbuf, GENERIC_XLOG_FULL_IMAGE)?;
    unsafe {
        sift_fsm_init_list_page(
            page,
            SIFT_FSM_CLASS_STRUCT_Q,
            SIFT_FSM_PAGE_DEFERRED,
            INVALID_BLOCK_NUMBER,
        );
        sift_fsm_list_seal(page);
        sift_fsm_root_seal(root);
    }
    x.finish()
}

/// Direct C-ABI export replacing `sift_fsm_prepare_struct_release`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_prepare_struct_release(rel: *mut c_void, n: c_int) -> bool {
    pg_call_res(rel, || {
        if n == 0 || !unsafe { sift_f2_pg_struct_epoch_attach() } {
            return Ok(false);
        }
        if struct_release_room_inner(rel, n, true)? {
            return Ok(true);
        }
        let mut c = CFsmCtx {
            rel,
            ..CFsmCtx::default()
        };
        unsafe { ctx_lock_inner(&mut c)? };
        let res = (|| {
            if stats_fast_inner(rel)?.struct_pending_blocks + n as u64 > SIFT_FSM_POOL_SPAN as u64 {
                let _ =
                    reclaim_struct_batch_inner(&mut c, SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES as u32)?;
            }
            if (n as usize) <= SIFT_FSM_PAGE_CAP {
                prepare_struct_tail_inner(&mut c, n)?;
            }
            Ok(true)
        })();
        unsafe { sift_f2_pg_buf_unlock_release(c.buf0) };
        res
    })
}

fn append_entries_inner(
    page: *mut u8,
    ext: *const CSiftExtent,
    n: c_int,
    fence: u64,
) -> Result<(), SiftError> {
    let mut is_queue = false;
    host_try(|eb| unsafe {
        sift_rs_fsm_append_queue_entries(
            page,
            ext,
            n,
            fence,
            sift_f2_pg_f24_write_allowed(),
            sift_f2_pg_format_version() as u16,
            &mut is_queue,
            eb,
        )
    })?;
    if is_queue {
        unsafe { sift_f2_pg_phase_visit(1) };
    }
    Ok(())
}

pub(crate) fn stage_batch_inner(
    rel: *mut c_void,
    b: *mut CReleaseBatch,
    blk: u32,
) -> Result<(), SiftError> {
    unsafe { sift_f2_pg_phase_visit(6) };
    let batch = unsafe { &mut *b };
    let mut flags = SIFT_FSM_PAGE_DEFERRED;
    if batch.cls == SIFT_FSM_CLASS_STRUCT_Q {
        flags |= SIFT_FSM_PAGE_STRUCT_BATCH;
    }
    {
        let root = read_root_inner(rel, BUFFER_LOCK_SHARE)?;
        host_try(|eb| unsafe {
            sift_rs_fsm_release_guard(rel, root.page, batch.ext, batch.used, eb)
        })?;
    }
    let mut x = PgXlog::start(rel, INVALID_BUFFER)?;
    let nbuf = PgBuf::new_blk(rel, blk)?;
    let page = x.register_owned(nbuf, GENERIC_XLOG_FULL_IMAGE)?;
    unsafe { sift_fsm_init_list_page(page, batch.cls, flags, batch.head) };
    append_entries_inner(page, batch.ext, batch.used, 0)?;
    x.finish()?;
    if batch.head == INVALID_BLOCK_NUMBER {
        batch.tail = blk;
    }
    batch.head = blk;
    batch.used = 0;
    Ok(())
}

/// Direct C-ABI export replacing `sift_fsm_stage_batch`.
///
/// # Safety
/// `rel` and `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_stage_batch(rel: *mut c_void, b: *mut CReleaseBatch, blk: u32) {
    pg_call_res(rel, || stage_batch_inner(rel, b, blk));
}

fn fence_batch_inner(
    rel: *mut c_void,
    b: &CReleaseBatch,
    fence: u64,
    head: &mut u32,
    tail: &mut u32,
) -> Result<(), SiftError> {
    unsafe { sift_f2_pg_phase_visit(7) };
    let mut blk = b.head;
    let is_queue = b.cls == SIFT_FSM_CLASS_QUEUE;
    let mut forest = unsafe { core::mem::zeroed::<CFsmQueueForest>() };
    if is_queue {
        host_try(|eb| unsafe { sift_rs_fsm_queue_load(rel, *head, &mut forest, eb) })?;
    }
    let mut left = b.count;
    while left > 0 {
        let mut x = PgXlog::start(rel, INVALID_BUFFER)?;
        let lbuf = read_list_page_inner(rel, blk, b.cls, BUFFER_LOCK_EXCLUSIVE)?;
        let page = x.register_owned(lbuf, 0)?;
        let mut n = 0u32;
        let mut old_next = INVALID_BLOCK_NUMBER;
        host_try(|eb| unsafe {
            sift_rs_fsm_stamp_detached_page(
                page,
                blk,
                b.cls,
                left,
                b.tail,
                fence,
                is_queue,
                *head,
                &mut n,
                &mut old_next,
                eb,
            )
        })?;
        left -= n as c_int;
        if is_queue {
            host_try(|eb| unsafe {
                sift_rs_fsm_queue_push(&mut forest, blk, page.add(SIFT_PAGE_DATA_OFFSET), eb)
            })?;
            if *head == INVALID_BLOCK_NUMBER {
                *tail = blk;
            }
            *head = blk;
            unsafe { sift_fsm_list_seal(page) };
        }
        blk = old_next;
        x.finish()?;
    }
    Ok(())
}

fn xlog_register_list_page(
    rel: *mut c_void,
    x: *mut CSiftXlog,
    blk: u32,
    cls: u16,
) -> Result<*mut u8, SiftError> {
    let buf = read_list_page_inner(rel, blk, cls, BUFFER_LOCK_EXCLUSIVE)?;
    let mut page = ptr::null_mut();
    let raw = buf.buf;
    let r = host_try(|eb| unsafe { sift_f2_pg_xlog_register_try(x, raw, 0, &mut page, eb) });
    if r.is_ok() {
        let _ = buf.into_raw();
    }
    r?;
    Ok(page)
}

fn link_batch_inner(
    rel: *mut c_void,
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
    rel: *mut c_void,
    x: *mut CSiftXlog,
    release: *const CSiftRetire,
    safexid: u64,
) -> Result<(), SiftError> {
    unsafe { sift_f2_pg_phase_visit(8) };
    let root = unsafe { xlog_root_inner(rel, x)? };
    let r = unsafe { &*release };
    let s = &r.structural;
    let p = &r.payload;
    if s.used > 0 {
        host_try(|eb| unsafe { sift_rs_fsm_release_guard(rel, root, s.ext, s.used, eb) })?;
    }
    if p.used > 0 {
        host_try(|eb| unsafe { sift_rs_fsm_release_guard(rel, root, p.ext, p.used, eb) })?;
    }
    if s.count > 0 {
        let q = unsafe { fsm_struct_mut(root) };
        let epoch = unsafe { sift_f2_pg_struct_epoch_advance(q.struct_epoch) };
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
        let slice = unsafe { core::slice::from_raw_parts(p.ext, p.used as usize) };
        release_mvcc_in_inner(rel, x, root, slice, safexid)?;
    } else if p.count > 0 {
        let m = unsafe { fsm_meta_mut(root) };
        let (mut h, mut t) = (m.quarantine_head, m.quarantine_tail);
        link_batch_inner(rel, x, &mut h, &mut t, p, safexid)?;
        m.quarantine_head = h;
        m.quarantine_tail = t;
        m.quarantine_extents += p.count as u32;
        m.quarantine_blocks += p.blocks;
        if m.version == SIFT_FSM_VERSION {
            let v2 = unsafe { fsm_v2_mut(root) };
            for _ in 0..p.count {
                unsafe { sift_fsm_quarantine_note(v2, safexid) };
            }
        }
    }
    unsafe { sift_fsm_root_seal(root) };
    Ok(())
}

/// Direct C-ABI export replacing `sift_fsm_attach_batches`.
///
/// # Safety
/// `rel`, `x`, and `release` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_attach_batches(
    rel: *mut c_void,
    x: *mut CSiftXlog,
    release: *const CSiftRetire,
    safexid: u64,
) {
    pg_call_res(rel, || attach_batches_inner(rel, x, release, safexid));
}

fn prepare_replay_fence_inner(c: &mut CFsmCtx, set_head_cap: bool) -> Result<bool, SiftError> {
    let mut x = PgXlog::start(c.rel, c.buf0)?;
    if set_head_cap {
        let p0 = x.register_borrowed(c.buf0, 0)?;
        unsafe {
            let m = &mut *p0.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>();
            if m.common.format_minor < SIFT_F2_FMT_2_4 {
                m.common.format_minor = SIFT_F2_FMT_2_4;
            }
            m.common.compat_flags |= SIFT_F24_FSM_STRUCT_HEAD;
            let sz = m.common.struct_size as usize;
            meta_seal_buf(&mut *p0.cast::<[u8; BLCKSZ]>(), sz);
        }
        x.finish()?;
        unsafe { sift_f2_pg_meta_memo_inval(c.rel) };
        return Ok(true);
    }
    let root = unsafe { xlog_root_inner(c.rel, &mut x.raw)? };
    let no_work = unsafe {
        fsm_meta_mut(root).version != SIFT_FSM_VERSION
            || fsm_struct_mut(root).blocks == 0
            || (*root_slabs_hdr(root)).nslabs <= SIFT_FSM_ROOT_SLABS as u32
    };
    if no_work {
        x.abort();
        return Ok(true);
    }
    if !unsafe { spill_root_slab_inner(c, &mut x.raw, root, SIFT_FSM_ROOT_SLABS as u32)? } {
        x.abort();
        return Ok(false);
    }
    unsafe { sift_fsm_root_seal(root) };
    x.finish()?;
    Ok(true)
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
    let rel = c.rel;
    let mut x = PgXlog::start(rel, c.buf0)?;
    let root = unsafe { xlog_root_inner(rel, &mut x.raw)? };
    if unsafe { fsm_meta_mut(root).version } != SIFT_FSM_VERSION {
        x.abort();
        return Ok(0);
    }
    let q = unsafe { fsm_struct_mut(root) };
    if q.head == INVALID_BLOCK_NUMBER {
        x.abort();
        return Ok(0);
    }
    if *root_lsn == 0 {
        *root_lsn = unsafe { page_lsn(root) };
    }
    let head = q.head;
    let hbuf = read_list_page_inner(rel, head, SIFT_FSM_CLASS_STRUCT_Q, BUFFER_LOCK_EXCLUSIVE)?;
    let page = x.register_owned(hbuf, 0)?;
    let meta = unsafe {
        &*sift_f2_pg_buf_page(c.buf0)
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftColMetaPageData>()
    };
    let f24_ok = unsafe { sift_f2_pg_f24_write_allowed() }
        && unsafe { sift_f2_pg_format_version() } >= SIFT_F2_FMT_2_4 as c_int
        && meta.common.format_minor >= SIFT_F2_FMT_2_4;
    let allow_head = f24_ok && (meta.common.compat_flags & SIFT_F24_FSM_STRUCT_HEAD) != 0;
    let mut ev = CRsStructDrainEval::default();
    host_try(|eb| unsafe {
        sift_rs_fsm_eval_struct_head_drain(
            root.cast_const(),
            page.cast_const(),
            head,
            limit,
            oldest,
            replayed,
            *root_lsn,
            page_lsn(page),
            drain,
            sift_f2_pg_f24_write_allowed(),
            sift_f2_pg_format_version() as u16,
            meta.common.format_minor,
            meta.common.compat_flags,
            &mut ev,
            eb,
        )
    })?;
    if ev.kind == 1 || ev.kind == 2 {
        unsafe { sift_f2_pg_struct_epoch_bump_stat(c_int::from(ev.kind)) };
    }
    if ev.kind == 3 {
        x.abort();
        *need_cap = true;
        return Ok(0);
    }
    let mut fenced = false;
    if ev.freshly_fenced && ev.has_fence {
        let new_upper = (SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF) as u16;
        unsafe {
            ptr::write_unaligned(root.add(14).cast::<u16>(), new_upper);
            *fsm_fence_mut(root) = SiftFsmStructFence {
                epoch: ev.fence_epoch,
                lsn: ev.fence_lsn,
            };
        }
        fenced = true;
    }
    let through = if ev.kind == 4 { ev.through } else { 0 };
    let p = unsafe { list_page_mut(page) };
    let old_head = p.pad;
    let live_ptr = unsafe {
        (p as *const CSiftFsmPageHdr)
            .cast::<u8>()
            .add(24)
            .cast::<SiftFsmExtent>()
            .add(old_head as usize)
    };
    let mut n = 0u32;
    if through != 0 && p.nentries > 0 && unsafe { (*live_ptr).fence } <= through {
        let first_blk = unsafe { (*live_ptr).start };
        let in_slab = unsafe { slab_contains_in_inner(rel, root, &mut x.raw, first_blk)? };
        let mut data = [SiftFsmExtent {
            start: 0,
            nblocks: 0,
            fence: 0,
        }; SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES];
        let max_n = p
            .nentries
            .min(limit)
            .min(SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES as u32);
        while n < max_n && unsafe { (*live_ptr.add(n as usize)).fence } <= through {
            let blk = unsafe { (*live_ptr.add(n as usize)).start };
            if unsafe { slab_contains_in_inner(rel, root, &mut x.raw, blk)? } != in_slab {
                break;
            }
            if in_slab {
                if !unsafe { slab_can_put_inner(rel, root, &mut x.raw, blk)? } {
                    break;
                }
                unsafe { slab_put_inner(rel, &mut x.raw, root, blk)? };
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
            n = unsafe { push_class_in_inner(c, &mut x.raw, root, 0, data.as_ptr(), n as c_int)? }
                as u32;
        }
    }
    let unlink = n < limit
        && n == p.nentries
        && (drain || q.tail != head)
        && unsafe { slab_can_put_inner(rel, root, &mut x.raw, head)? };
    if n == 0 && !unlink && !fenced {
        x.abort();
        return Ok(0);
    }
    if unlink {
        q.head = p.next_blk;
        if q.head == INVALID_BLOCK_NUMBER {
            q.tail = INVALID_BLOCK_NUMBER;
        }
        unsafe { slab_put_inner(rel, &mut x.raw, root, head)? };
    }
    if n > 0 {
        host_try(|eb| unsafe { sift_f2_pg_struct_reuse_log_try(rel, live_ptr, n, eb) })?;
    }
    host_try(|eb| unsafe { sift_rs_fsm_advance_struct_head(page, n, allow_head, eb) })?;
    q.blocks -= u64::from(n);
    q.extents -= n;
    unsafe { sift_fsm_root_seal(root) };
    x.finish()?;
    Ok(n + u32::from(unlink))
}

pub(crate) fn reclaim_struct_batch_inner(
    c: &mut CFsmCtx,
    max_pages: u32,
) -> Result<u64, SiftError> {
    let rel = c.rel;
    let floor = unsafe { sift_f2_pg_struct_epoch_floor(rel) };
    if floor == 0 {
        return Ok(0);
    }
    let replayed = if unsafe { sift_f2_pg_rel_needs_wal(rel) && !sift_f2_pg_rel_is_new_file(rel) } {
        unsafe { sift_f2_pg_standby_replay_floor() }
    } else {
        u64::MAX
    };
    if replayed != u64::MAX
        && SIFT_FSM_ROOT_SLABS < SIFT_FSM_ROOT_SLABS_V3
        && !prepare_replay_fence_inner(c, false)?
    {
        unsafe { ctx_exclusive_inner(c)? };
        claim_slab_inner(c)?;
        if !prepare_replay_fence_inner(c, false)? {
            return Err(SiftError::Invariant {
                msg: "claiming a slab makes room for the structural replay fence".to_owned(),
            });
        }
    }
    let mut freed = 0u64;
    let mut root_lsn = 0u64;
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
            unsafe { ctx_exclusive_inner(c)? };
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

/* ---- Direct Rust hooks for `slab_reclaim_api.rs` (formerly in core_f2_fsm_ext_pg.c) ---- */

pub(crate) unsafe fn exec_empty_victim_rs(
    ctx: *mut c_void,
    v: &CRsEmptyVictim,
    truncating: bool,
) -> Result<u32, SiftError> {
    pg_check_interrupts()?;
    let c = unsafe { &mut *ctx.cast::<CFsmCtx>() };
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
    let hw = unsafe { sift_fsm_high_water(c) };
    host_try(|eb| unsafe {
        sift_rs_fsm_apply_empty_victim(root, owner_page, prev_page, v, hw, truncating, &mut res, eb)
    })?;
    if !res.accepted {
        x.abort();
        return Ok(u32::MAX);
    }
    if res.clear_chain_flag {
        unsafe { set_chain_flag_inner(c, &mut x.raw, false)? };
    }
    if v.lone_host {
        drop(extra_buf);
    }
    if res.at_end {
        unsafe { set_high_water_inner(c, &mut x.raw, res.new_hw)? };
    }
    x.finish()?;
    host_try(|eb| unsafe { sift_f2_pg_point_try(c"sift-fsm-recycle-after-unlink".as_ptr(), eb) })?;
    if !res.at_end {
        push_free_run_inner(c, v.start, v.nblocks)?;
    }
    Ok(res.nblocks)
}

pub(crate) unsafe fn exec_host_move_rs(
    ctx: *mut c_void,
    p: &CRsHostMovePlan,
) -> Result<bool, SiftError> {
    let c = unsafe { &mut *ctx.cast::<CFsmCtx>() };
    let mut x = PgXlog::start(c.rel, c.buf0)?;
    let _ = x.register_borrowed(c.buf0, 0)?;
    let root_buf = read_root_inner(c.rel, BUFFER_LOCK_EXCLUSIVE)?;
    let root = x.register_owned(root_buf, 0)?;
    let extra_buf = chain_read_buf_inner(c.rel, p.owner_blk, BUFFER_LOCK_EXCLUSIVE)?;
    let mut valid = false;
    let mut target_idx = 0u32;
    let mut new_blk = INVALID_BLOCK_NUMBER;
    host_try(|eb| unsafe {
        sift_rs_fsm_validate_host_move(
            extra_buf.page.cast_const(),
            p,
            &mut valid,
            &mut target_idx,
            &mut new_blk,
            eb,
        )
    })?;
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
    host_try(|eb| unsafe {
        sift_rs_fsm_apply_host_move(
            root,
            extra_buf.page.cast_const(),
            prev_page,
            new_page,
            p,
            target_idx,
            new_blk,
            &mut ok,
            eb,
        )
    })?;
    if !ok {
        x.abort();
        return Ok(false);
    }
    x.finish()?;
    Ok(true)
}

pub(crate) unsafe fn exec_suffix_victim_rs(
    ctx: *mut c_void,
    v: &CRsSuffixVictim,
) -> Result<u32, SiftError> {
    pg_check_interrupts()?;
    let c = unsafe { &mut *ctx.cast::<CFsmCtx>() };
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
    let hw = unsafe { sift_fsm_high_water(c) };
    host_try(|eb| unsafe {
        sift_rs_fsm_apply_suffix_victim(root, owner_page, v, hw, &mut res, eb)
    })?;
    if !res.accepted {
        x.abort();
        return Ok(0);
    }
    if res.at_end {
        unsafe { set_high_water_inner(c, &mut x.raw, res.new_hw)? };
    }
    x.finish()?;
    if !res.at_end {
        push_free_run_inner(c, res.trim_start, res.trim_nblocks)?;
    }
    Ok(res.trim_nblocks)
}
