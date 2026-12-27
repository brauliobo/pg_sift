//! Pure-Rust FSM runtime helpers replacing `src/host_pg/core_f2_fsm_pg.c` and
//! `sift_r3_fsm_pending_meta_info_try`.
//!

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_f2_fsm::wire::{
    SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_NCLASSES, SIFT_FSM_PAGE_CAP,
    SIFT_FSM_PAGE_DIRECTORY, SIFT_FSM_STRUCT_OFF, SIFT_FSM_VERSION, SIFT_FSM_WINDOW_CLASSES,
    SiftFsmExtent, SiftFsmStructQueue, SiftQueueDirectory,
};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;

use crate::f2::manifest::fsm::rehome_coalesce::CR3WindowSwap;
use crate::f2::manifest::fsm::release_guard::CFsmExtVec;
use crate::f2::manifest::{CSiftExtent, sift_r3_pfree};
use crate::manifest::fsm::core::sift_fsm_slab_used;
use crate::manifest::fsm::page::sift_fsm_root_seal;
use crate::manifest::fsm::rt::CtxGuard;
use crate::manifest::fsm::rt::ctx_lock_inner;
use crate::manifest::fsm::rt::ctx_open_shared_inner;
use crate::manifest::fsm::rt::fsm_meta_mut;
use crate::manifest::fsm::rt::fsm_v2_mut;
use crate::manifest::fsm::rt::list_page_mut;
use crate::manifest::fsm::rt::read_list_page_inner;
use crate::manifest::fsm::rt::read_root_inner;
use crate::manifest::fsm::rt::sift_fsm_init_list_page;
use crate::manifest::fsm::rt::sift_fsm_list_seal;
use crate::manifest::fsm::rt_chain::dir_put_inner;
use crate::manifest::fsm::rt_chain::dir_read_inner;
use crate::manifest::fsm::rt_chain::dir_take_inner;
use crate::manifest::fsm::rt_chain::sift_fsm_dir_find;
use crate::manifest::fsm::rt_chain::sift_fsm_dir_fits;
use crate::manifest::fsm::rt_chain::sift_fsm_dir_free;
use crate::manifest::fsm::rt_lists::note_shrink_inner;
use crate::manifest::fsm::rt_lists::slab_mark_inner;
use crate::manifest::fsm::rt_lists::walk_list_inner;
use crate::manifest::fsm::rt_reclaim::reclaim_locked_inner;
use crate::manifest::fsm::rt_reclaim::repack_lists_inner;
use crate::manifest::fsm::rt_release::meta_pool_drain_inner;
use crate::manifest::fsm::rt_release::release_inner;
use crate::manifest::fsm::rt_slab::adopt_slabs_inner;
use crate::manifest::fsm::rt_struct::fsm_fence_mut;
use crate::manifest::fsm::rt_struct::page_lsn;
use crate::manifest::fsm::rt_struct::root_has_replay_fence;
use crate::manifest::fsm::rt_struct::walk_struct_queue_inner;
use crate::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::manifest::fsm::rt_sweep::sift_fsm_sweep_due;
use crate::manifest::fsm::rt_sweep::sweep_orphans_inner;
use crate::manifest::pg_io::BUFFER_LOCK_EXCLUSIVE;
use crate::manifest::pg_io::BUFFER_LOCK_SHARE;
use crate::manifest::pg_io::CFsmCtx;
use crate::manifest::pg_io::CSiftFsmPageHdr;
use crate::manifest::pg_io::GENERIC_XLOG_FULL_IMAGE;
use crate::manifest::pg_io::PgBuf;
use crate::manifest::pg_io::PgXlog;
use crate::manifest::pg_io::sift_f2_pg_col_meta_read_try;
use crate::manifest::pg_io::sift_f2_pg_newlog_write_try;
use crate::manifest::pg_io::sift_f2_pg_phase_visit;
use crate::manifest::pg_io::sift_f2_pg_rel_is_index;
use crate::manifest::pg_io::sift_f2_pg_rel_is_new_file;
use crate::manifest::pg_io::sift_f2_pg_rel_locator;
use crate::manifest::pg_io::sift_f2_pg_rel_needs_wal;
use crate::manifest::pg_io::sift_f2_pg_standby_replay_floor;
use crate::manifest::pg_io::sift_f2_pg_struct_epoch_attach;
use crate::manifest::pg_io::sift_f2_pg_struct_epoch_floor;

#[inline]
unsafe fn window_forget(root: *mut u8, cls: c_int) {
    let m = unsafe { fsm_meta_mut(root) };
    let slot = cls - i32::from(m.window_first);
    if m.version >= 2 && slot >= 0 && (slot as usize) < SIFT_FSM_WINDOW_CLASSES {
        unsafe { fsm_v2_mut(root).window_prev[slot as usize] = INVALID_BLOCK_NUMBER };
    }
}

#[inline]
unsafe fn list_ext_ptr(page: *mut u8) -> *mut SiftFsmExtent {
    unsafe {
        page.add(SIFT_PAGE_DATA_OFFSET + size_of::<CSiftFsmPageHdr>())
            .cast::<SiftFsmExtent>()
    }
}

#[inline]
unsafe fn list_dir_ptr(page: *mut u8) -> *mut SiftQueueDirectory {
    let n = unsafe { list_page_mut(page).nentries as usize };
    unsafe { list_ext_ptr(page).add(n).cast::<SiftQueueDirectory>() }
}

#[inline]
unsafe fn fsm_struct_ref(root: *const u8) -> &'static SiftFsmStructQueue {
    unsafe { &*root.add(SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_OFF).cast() }
}

#[inline]
unsafe fn fsm_struct_mut<'a>(root: *mut u8) -> &'a mut SiftFsmStructQueue {
    unsafe { &mut *root.add(SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_OFF).cast() }
}

/// Reads an FSM list page into `out_page` under share lock.
pub(crate) fn read_list_page_copy(
    rel: *mut sift_abi::HostRel,
    blk: u32,
    cls: c_int,
    out_page: &mut [u8; BLCKSZ],
) -> Result<(), SiftError> {
    let buf = read_list_page_inner(rel, blk, cls as u16, BUFFER_LOCK_SHARE)?;
    out_page.copy_from_slice(unsafe { buf.bytes() });
    Ok(())
}

/// Snapshots the FSM root page into `out_root` under share lock.
pub(crate) fn root_snapshot_copy(
    rel: *mut sift_abi::HostRel,
    out_root: &mut [u8; BLCKSZ],
) -> Result<(), SiftError> {
    let buf = read_root_inner(rel, BUFFER_LOCK_SHARE)?;
    out_root.copy_from_slice(unsafe { buf.bytes() });
    Ok(())
}

/// Reads `high_water` from Block 0 via cached meta read.
pub(crate) fn read_meta_hw(rel: *mut sift_abi::HostRel) -> Result<u32, SiftError> {
    let meta =
        sift_pg_base::guard::host_out(SiftColMetaPageData::default(), |output, eb| unsafe {
            sift_f2_pg_col_meta_read_try(rel, output, eb)
        })?;
    Ok(meta.high_water)
}

/// Reads `high_water` from Block 0 under share lock.
pub(crate) fn high_water_locked(rel: *mut sift_abi::HostRel) -> Result<u32, SiftError> {
    let buf = PgBuf::lock_meta(rel, BUFFER_LOCK_SHARE)?;
    let hw = unsafe {
        (*buf
            .page
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftColMetaPageData>())
        .high_water
    };
    Ok(hw)
}

/// Updates a quarantine directory trailer (and optionally swaps entries with `target`).
pub(crate) fn write_tree(
    rel: *mut sift_abi::HostRel,
    blk: u32,
    dir: &SiftQueueDirectory,
    target: u32,
) -> Result<(), SiftError> {
    sift_f2_pg_phase_visit(19);
    let mut x = PgXlog::start(rel, INVALID_BUFFER)?;
    let b1 = read_list_page_inner(rel, blk, SIFT_FSM_CLASS_QUEUE, BUFFER_LOCK_EXCLUSIVE)?;
    let page = x.register_owned(b1, 0)?;
    if target != INVALID_BLOCK_NUMBER {
        let b2 = read_list_page_inner(rel, target, SIFT_FSM_CLASS_QUEUE, BUFFER_LOCK_EXCLUSIVE)?;
        let other = x.register_owned(b2, 0)?;
        unsafe {
            let p = list_page_mut(page);
            let q = list_page_mut(other);
            let saved = *list_dir_ptr(other);
            let n = p.nentries;
            let qn = q.nentries;
            let pe = list_ext_ptr(page);
            let qe = list_ext_ptr(other);
            let zero = SiftFsmExtent {
                start: 0,
                nblocks: 0,
                fence: 0,
            };
            for i in 0..n.max(qn) as usize {
                let e = if (i as u32) < n { *pe.add(i) } else { zero };
                *pe.add(i) = if (i as u32) < qn { *qe.add(i) } else { zero };
                *qe.add(i) = e;
            }
            p.nentries = qn;
            q.nentries = n;
            *list_dir_ptr(other) = saved;
            sift_fsm_list_seal(other);
        }
    }
    unsafe {
        *list_dir_ptr(page) = *dir;
        sift_fsm_list_seal(page);
    }
    x.finish()
}

/// Snapshot of FSM root fields needed by `quarantine_peek`.
#[derive(Default)]
pub(crate) struct RootPeek {
    pub qblocks: u64,
    pub min_xid: u64,
    pub qhead: u32,
    pub struct_blocks: u64,
    pub struct_head: u32,
    pub root_lsn: u64,
    pub has_fence: bool,
    pub fence_epoch: u64,
    pub fence_lsn: u64,
}

pub(crate) fn peek_root(rel: *mut sift_abi::HostRel) -> Result<RootPeek, SiftError> {
    let buf = read_root_inner(rel, BUFFER_LOCK_SHARE)?;
    let root = buf.page;
    let mut out = RootPeek {
        qhead: INVALID_BLOCK_NUMBER,
        struct_head: INVALID_BLOCK_NUMBER,
        ..RootPeek::default()
    };
    unsafe {
        let m = fsm_meta_mut(root);
        out.qblocks = m.quarantine_blocks;
        out.min_xid = if m.version >= 2 {
            fsm_v2_mut(root).quarantine_min_safexid
        } else {
            0
        };
        out.qhead = m.quarantine_head;
        if m.version == SIFT_FSM_VERSION {
            let sq = fsm_struct_ref(root);
            out.struct_blocks = sq.blocks;
            out.struct_head = sq.head;
            out.root_lsn = page_lsn(root);
            out.has_fence = root_has_replay_fence(root);
            if out.has_fence {
                let f = fsm_fence_mut(root);
                out.fence_epoch = f.epoch;
                out.fence_lsn = f.lsn;
            }
        }
    }
    Ok(out)
}

#[derive(Default)]
pub(crate) struct StructHeadPeek {
    pub floor: u64,
    pub first_epoch: u64,
    pub page_lsn: u64,
    pub pflags: u16,
    pub needs_wal_live: bool,
    pub replayed: u64,
}

pub(crate) fn peek_struct_head(
    rel: *mut sift_abi::HostRel,
    struct_head: u32,
) -> Result<StructHeadPeek, SiftError> {
    let mut out = StructHeadPeek {
        replayed: u64::MAX,
        ..StructHeadPeek::default()
    };
    unsafe {
        let _ = sift_f2_pg_struct_epoch_attach();
        out.floor = sift_f2_pg_struct_epoch_floor(rel);
    }
    {
        let sbuf = PgBuf::read(rel, struct_head, BUFFER_LOCK_SHARE)?;
        unsafe {
            let sp = list_page_mut(sbuf.page);
            let head = sp.pad as usize;
            if sp.nentries > 0 && head < SIFT_FSM_PAGE_CAP {
                out.first_epoch = (*list_ext_ptr(sbuf.page).add(head)).fence;
                out.page_lsn = page_lsn(sbuf.page);
                out.pflags = sp.flags;
            }
        }
    }
    unsafe {
        out.needs_wal_live = sift_f2_pg_rel_needs_wal(rel) && !sift_f2_pg_rel_is_new_file(rel);
        if out.needs_wal_live {
            out.replayed = sift_f2_pg_standby_replay_floor();
        }
    }
    Ok(out)
}

/// Walks all class lists, MVCC quarantine, and structural queue into `out_held`.
pub(crate) unsafe fn collect_held(
    rel: *mut sift_abi::HostRel,
    root: *const u8,
    out_held: &mut CFsmExtVec,
) -> Result<(), SiftError> {
    let mut pages = CFsmExtVec {
        v: ptr::null_mut(),
        n: 0,
        max: 0,
    };
    let root_mut = root.cast_mut();
    let res = (|| -> Result<(), SiftError> {
        let m = unsafe { fsm_meta_mut(root_mut) };
        for k in 0..SIFT_FSM_NCLASSES {
            let _ = walk_list_inner(rel, m.class_head[k], k as u16, out_held, &mut pages)?;
        }
        let _ = walk_list_inner(
            rel,
            m.quarantine_head,
            SIFT_FSM_CLASS_QUEUE,
            out_held,
            &mut pages,
        )?;
        unsafe { walk_struct_queue_inner(rel, root_mut, out_held, &mut pages)? };
        Ok(())
    })();
    if !pages.v.is_null() {
        unsafe { sift_r3_pfree(pages.v) };
    }
    res
}

/// Quiet MVCC release swallowing errors into orphan hints.
pub(crate) unsafe fn release_quiet(
    rel: *mut sift_abi::HostRel,
    ext: *const CSiftExtent,
    n: c_int,
    safexid: u64,
    hold_interrupts: unsafe extern "C" fn(),
    resume_interrupts: unsafe extern "C" fn(),
) {
    unsafe { hold_interrupts() };
    let slice = unsafe { core::slice::from_raw_parts(ext, n as usize) };
    if release_inner(rel, slice, safexid).is_err() {
        unsafe { sift_fsm_note_orphans(sift_f2_pg_rel_locator(rel)) };
    }
    unsafe { resume_interrupts() };
}

/// Adopts `ext[0..n]` as metadata slabs inside a fresh `FsmCtx`.
pub(crate) unsafe fn adopt_below(
    rel: *mut sift_abi::HostRel,
    ext: *const CSiftExtent,
    n: c_int,
) -> Result<(), SiftError> {
    let mut c = CFsmCtx {
        rel,
        ..CFsmCtx::default()
    };
    ctx_lock_inner(&mut c)?;
    let mut cg = CtxGuard(c);
    unsafe { adopt_slabs_inner(&mut cg.0, ext, n) }
}

/// Rehomes a single FSM list page below its current block number if possible.
pub(crate) fn rehome_list_page(
    c: &mut CFsmCtx,
    cls: c_int,
    prev: u32,
    blk: u32,
) -> Result<u32, SiftError> {
    let rel = c.rel;
    let mut res = blk;
    let mut freed = false;
    {
        let mut x = PgXlog::start(rel, c.buf0)?;
        let root_buf = read_root_inner(rel, BUFFER_LOCK_EXCLUSIVE)?;
        let root = x.register_owned(root_buf, 0)?;
        let mut d = unsafe { dir_read_inner(rel, root, &mut x.raw)? };
        struct DirGuard(crate::manifest::pg_io::CSiftFsmSlabDir);
        impl Drop for DirGuard {
            fn drop(&mut self) {
                unsafe { sift_fsm_dir_free(&mut self.0) };
            }
        }
        d.lowest_partial = -1;
        let mut dg = DirGuard(d);
        let to = dir_take_inner(&mut dg.0)?;
        if to != INVALID_BLOCK_NUMBER && to < blk {
            let old = read_list_page_inner(rel, blk, cls as u16, BUFFER_LOCK_EXCLUSIVE)?;
            let m = unsafe { fsm_meta_mut(root) };
            let skip = cls == SIFT_FSM_CLASS_QUEUE as c_int
                && (unsafe { list_page_mut(old.page).flags } & SIFT_FSM_PAGE_DIRECTORY) != 0
                && (m.quarantine_head != blk || m.quarantine_tail != blk);
            if !skip {
                let nb = PgBuf::new_blk(rel, to)?;
                let page = x.register_owned(nb, GENERIC_XLOG_FULL_IMAGE)?;
                unsafe { ptr::copy_nonoverlapping(old.page, page, BLCKSZ) };
                drop(old);
                unsafe { sift_fsm_list_seal(page) };
                if prev != INVALID_BLOCK_NUMBER {
                    let pb = read_list_page_inner(rel, prev, cls as u16, BUFFER_LOCK_EXCLUSIVE)?;
                    let before = x.register_owned(pb, 0)?;
                    unsafe {
                        list_page_mut(before).next_blk = to;
                        sift_fsm_list_seal(before);
                    }
                } else if cls == SIFT_FSM_CLASS_STRUCT_Q as c_int {
                    unsafe { fsm_struct_mut(root).head = to };
                } else if cls == SIFT_FSM_CLASS_QUEUE as c_int {
                    m.quarantine_head = to;
                } else {
                    m.class_head[cls as usize] = to;
                }
                unsafe { window_forget(root, cls) };
                if cls == SIFT_FSM_CLASS_STRUCT_Q as c_int
                    && unsafe { fsm_struct_mut(root).tail == blk }
                {
                    unsafe { fsm_struct_mut(root).tail = to };
                }
                if cls == SIFT_FSM_CLASS_QUEUE as c_int && m.quarantine_tail == blk {
                    m.quarantine_tail = to;
                }
                freed = unsafe { sift_fsm_dir_fits(&dg.0, blk) };
                if freed {
                    dir_put_inner(&mut dg.0, blk)?;
                }
                drop(dg);
                unsafe { sift_fsm_root_seal(root) };
                x.finish()?;
                res = to;
            }
        }
    }
    if res != blk && !freed {
        unsafe { slab_mark_inner(rel, &blk, 1, true)? };
    }
    Ok(res)
}

pub(crate) fn list_head(rel: *mut sift_abi::HostRel, cls: c_int) -> Result<u32, SiftError> {
    let buf = read_root_inner(rel, BUFFER_LOCK_EXCLUSIVE)?;
    let root = buf.page;
    let m = unsafe { fsm_meta_mut(root) };
    let head = if cls == SIFT_FSM_CLASS_STRUCT_Q as c_int {
        if m.version == SIFT_FSM_VERSION {
            unsafe { fsm_struct_ref(root).head }
        } else {
            INVALID_BLOCK_NUMBER
        }
    } else if cls == SIFT_FSM_CLASS_QUEUE as c_int {
        m.quarantine_head
    } else {
        m.class_head[cls as usize]
    };
    Ok(head)
}

pub(crate) fn list_next(
    rel: *mut sift_abi::HostRel,
    cls: c_int,
    blk: u32,
) -> Result<u32, SiftError> {
    let buf = read_list_page_inner(rel, blk, cls as u16, BUFFER_LOCK_EXCLUSIVE)?;
    Ok(unsafe { list_page_mut(buf.page).next_blk })
}

pub(crate) unsafe fn dir_take_n(
    rel: *mut sift_abi::HostRel,
    root_copy: *mut u8,
    out_blks: &mut [u32],
) -> Result<(), SiftError> {
    let mut d = unsafe { dir_read_inner(rel, root_copy, ptr::null_mut())? };
    let mut res = Ok(());
    for slot in out_blks.iter_mut() {
        match dir_take_inner(&mut d) {
            Ok(b) => *slot = b,
            Err(e) => {
                res = Err(e);
                break;
            }
        }
    }
    unsafe { sift_fsm_dir_free(&mut d) };
    res
}

pub(crate) unsafe fn format_list_page(
    img: *mut u8,
    cls: c_int,
    next_blk: u32,
    exts: &[SiftFsmExtent],
) {
    unsafe {
        sift_fsm_init_list_page(img, cls as u16, 0, next_blk);
        if !exts.is_empty() {
            sift_pg_base::guard::write_slice(list_ext_ptr(img), exts.as_ref());
        }
        list_page_mut(img).nentries = exts.len() as u32;
        sift_fsm_list_seal(img);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn coalesce_commit(
    c: &mut CFsmCtx,
    merge: bool,
    target: c_int,
    first: c_int,
    next_prev: &[u32; SIFT_FSM_WINDOW_CLASSES],
    swaps: &[CR3WindowSwap; SIFT_FSM_NCLASSES],
    new_heads: &[u32; SIFT_FSM_NCLASSES],
    added_counts: &[u32; SIFT_FSM_NCLASSES],
    newpages: &[u32],
    new_imgs: &[u8],
    oldpages: &[u32],
) -> Result<(), SiftError> {
    let rel = c.rel;
    let res: Result<(), SiftError> = (|| {
        if merge {
            unsafe { slab_mark_inner(rel, newpages.as_ptr(), newpages.len() as c_int, false)? };
            unsafe {
                sift_f2_pg_newlog_write_try(
                    rel,
                    newpages.as_ptr(),
                    new_imgs.as_ptr(),
                    newpages.len() as c_int,
                )
            }?;
        }
        let mut x = PgXlog::start(rel, c.buf0)?;
        let root_buf = read_root_inner(rel, BUFFER_LOCK_EXCLUSIVE)?;
        let root = x.register_owned(root_buf, 0)?;
        let m = unsafe { fsm_meta_mut(root) };
        let v2 = unsafe { fsm_v2_mut(root) };
        let mut changed = merge;
        if merge {
            for (k, sw) in swaps.iter().enumerate().take(target as usize) {
                if sw.prev == INVALID_BLOCK_NUMBER {
                    m.class_head[k] = sw.replacement;
                } else {
                    let pb = read_list_page_inner(rel, sw.prev, k as u16, BUFFER_LOCK_EXCLUSIVE)?;
                    let prev = x.register_owned(pb, 0)?;
                    unsafe {
                        list_page_mut(prev).next_blk = sw.replacement;
                        sift_fsm_list_seal(prev);
                    }
                }
                m.class_free_extents[k] = m.class_free_extents[k].wrapping_sub(sw.nentries);
            }
        }
        changed |= i32::from(m.window_target) != target
            || i32::from(m.window_first) != first
            || v2.window_prev != *next_prev;
        m.window_first = first as u8;
        m.window_target = target as u8;
        v2.window_prev = *next_prev;
        if merge {
            for k in 0..SIFT_FSM_NCLASSES {
                if k >= target as usize {
                    m.class_head[k] = new_heads[k];
                }
                m.class_free_extents[k] = m.class_free_extents[k].wrapping_add(added_counts[k]);
            }
        }
        if changed {
            unsafe { sift_fsm_root_seal(root) };
            x.finish()?;
        } else {
            drop(x);
        }
        if merge {
            unsafe { slab_mark_inner(rel, oldpages.as_ptr(), oldpages.len() as c_int, true)? };
        }
        Ok(())
    })();
    if res.is_err() {
        unsafe { sift_fsm_note_orphans(sift_f2_pg_rel_locator(rel)) };
    }
    res
}

/// Returns `(pool_blocks, found_end_slab, slab_nblocks, slab_used, meta_free, nslabs)`.
pub(crate) fn pending_meta_info(
    rel: *mut sift_abi::HostRel,
    end: u32,
) -> Result<(u64, bool, u32, u32, u32, u32), SiftError> {
    let buf = read_root_inner(rel, BUFFER_LOCK_SHARE)?;
    let root = buf.page;
    let m = unsafe { fsm_meta_mut(root) };
    let mut d = unsafe { dir_read_inner(rel, root, ptr::null_mut())? };
    let k = unsafe { sift_fsm_dir_find(&d, end.wrapping_sub(1)) };
    let pool_blocks = u64::from(m.pool_mask.count_ones());
    let meta_free = m.meta_free_count;
    let nslabs = d.n;
    let mut found_end = false;
    let mut slab_nblocks = 0u32;
    let mut slab_used = 0u32;
    if k > 0 {
        let s = unsafe { *d.slab.add(k as usize) };
        if unsafe { (*s).start + (*s).nblocks == end } {
            found_end = true;
            slab_nblocks = unsafe { (*s).nblocks };
            slab_used = unsafe { sift_fsm_slab_used(s) };
        }
    }
    unsafe { sift_fsm_dir_free(&mut d) };
    Ok((
        pool_blocks,
        found_end,
        slab_nblocks,
        slab_used,
        meta_free,
        nslabs,
    ))
}

pub(crate) fn note_shrink_rel(
    rel: *mut sift_abi::HostRel,
    blocked: u16,
    cut: bool,
) -> Result<(), SiftError> {
    let buf = PgBuf::lock_meta(rel, BUFFER_LOCK_EXCLUSIVE)?;
    let cur = unsafe {
        (*buf
            .page
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftColMetaPageData>())
        .shrink_blocked
    };
    if !cut && cur == blocked {
        return Ok(());
    }
    note_shrink_inner(rel, buf, blocked, cut)
}

pub(crate) fn tail_cut(
    rel: *mut sift_abi::HostRel,
    relocated: bool,
    exclusive: bool,
    standby: u64,
    preview: bool,
) -> Result<(u32, u64), SiftError> {
    let mut cut = 0u32;
    let mut cg = CtxGuard(unsafe { ctx_open_shared_inner(rel)? });
    cg.0.exclusive = exclusive;
    cg.0.trim_inner_slabs = relocated && unsafe { sift_f2_pg_rel_is_index(rel) };
    cg.0.standby_horizon = standby;
    let freed = if preview {
        repack_lists_inner(&mut cg.0, &mut cut, 2)?
    } else {
        reclaim_locked_inner(&mut cg.0, &mut cut)?
    };
    Ok((cut, freed))
}

pub(crate) fn sweep_if_due(rel: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    if unsafe { sift_fsm_sweep_due(rel) } {
        let _ = sweep_orphans_inner(rel)?;
    }
    Ok(())
}

pub(crate) fn drain_meta_pool(rel: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    meta_pool_drain_inner(rel)
}

pub(crate) fn reopen_ctx_box(rel: *mut sift_abi::HostRel) -> Result<Box<CFsmCtx>, SiftError> {
    Ok(Box::new(unsafe { ctx_open_shared_inner(rel)? }))
}

pub(crate) fn close_ctx_box(ctx: Box<CFsmCtx>) {
    let _guard = CtxGuard(*ctx);
}
