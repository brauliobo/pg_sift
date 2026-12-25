//! Live C-ABI cutover replacing `src/core/f2/fsm/quarantine.c`.
//!
//! Skew-binary quarantine directory forest (`sift_fsm_queue_push`,
//! `sift_fsm_queue_load`, `sift_fsm_queue_select`), quarantine summary refresh,
//! lag pressure, O(1) quarantine peek, and structured reclaim/tail blockers.

mod ops;
pub(crate) use self::ops::quarantine_peek_inner;
pub use self::ops::{
    sift_rs_fsm_quarantine_lag, sift_rs_fsm_quarantine_peek, sift_rs_fsm_quarantine_refresh,
    sift_rs_fsm_queue_select, sift_rs_fsm_reclaim_blocker, sift_rs_fsm_shrink_block,
    sift_rs_fsm_tail_blocker,
};

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_fsm::quarantine::tail_enough;
use sift_f2_fsm::wire::{
    INVALID_FULL_XID, SIFT_FSM_PAGE_DIRECTORY, SIFT_FSM_ROOT_V2_OFF, SiftFsmExtent, SiftFsmRootV2,
    SiftQueueDirectory,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::CSiftFsmStats;
use crate::f2_fsm_manifest_ffi::fsm_check::{
    sift_rs_fsm_effective_high_water, sift_rs_fsm_stats_fast, sift_rs_fsm_tail_blocks_and_slab,
};
use crate::f2_fsm_manifest_ffi::fsm_core::{sift_fsm_quarantine_note, sift_fsm_queue_summarize};
use crate::f2_fsm_manifest_ffi::fsm_rt_r3::{
    peek_root, peek_struct_head, read_list_page_copy, read_meta_hw, write_tree,
};
use crate::f2_fsm_manifest_ffi::pg_io::{
    rel_nblocks, sift_f2_pg_horizon_try, sift_f2_pg_phase_visit, sift_f2_pg_standby_blocks_tail,
    sift_f2_pg_standby_safe_horizon_try, sift_f2_pg_standby_streams,
};
use crate::ffi_guard;

use super::{INVALID_BLOCK_NUMBER, corrupt_err, err_from_buf, internal_err};

const SIFT_FSM_CLASS_QUEUE: c_int = sift_f2_fsm::wire::SIFT_FSM_CLASS_QUEUE as c_int;

const SIFT_FSM_PAGE_HDR_SIZE: usize = 24;

// SiftShrinkBlock enum values
pub(crate) const SIFT_SHRINK_OPEN: c_int = 0;
pub(crate) const SIFT_SHRINK_STANDBY: c_int = 1;
pub(crate) const SIFT_SHRINK_LOCK: c_int = 2;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftFsmPageHdr {
    pub magic: u32,
    pub flags: u16,
    pub size_class: u16,
    pub crc32c: u32,
    pub nentries: u32,
    pub next_blk: u32,
    pub pad: u32,
}

const _: () = assert!(size_of::<CSiftFsmPageHdr>() == SIFT_FSM_PAGE_HDR_SIZE);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CFsmQueueTree {
    pub blk: u32,
    pub dir: SiftQueueDirectory,
    pub summary: SiftFsmRootV2,
    pub next: u32,
    pub local_count: u32,
}

impl Default for CFsmQueueTree {
    fn default() -> Self {
        Self {
            blk: 0,
            dir: SiftQueueDirectory {
                min_safexid: 0,
                children_min: 0,
                children_count: 0,
                rank: 0,
                right: 0,
                after: 0,
                repair_tree: 0,
                repair_path: 0,
            },
            summary: SiftFsmRootV2 {
                quarantine_min_safexid: 0,
                quarantine_min_count: 0,
                window_prev: [0; 3],
            },
            next: 0,
            local_count: 0,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CFsmQueueForest {
    pub trees: [CFsmQueueTree; 32],
    pub n: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftFsmQuarantinePeek {
    pub blocks: u64,
    pub min_safexid: u64,
    pub horizon: u64,
    pub standby_horizon: u64,
    pub feedback_horizon: u64,
    pub struct_pending_blocks: u64,
    pub vacuum_reading: bool,
    pub struct_reader_blocked: bool,
    pub struct_replay_blocked: bool,
}

use crate::f2_fsm_manifest_ffi::core_f2_wrap_pg::sift_f2_pg_feedback_horizon;

const PV_NOTE_PAGE: c_int = 12;
const PV_READ_TREE: c_int = 13;
const PV_QUEUE_LOAD: c_int = 14;
const PV_QUEUE_SELECT: c_int = 15;
const PV_QUEUE_SUMMARY: c_int = 16;
const PV_QUARANTINE_REFRESH: c_int = 17;
const PV_REPAIR_PATH: c_int = 18;

#[inline]
fn note_min(v2: &mut SiftFsmRootV2, xid: u64, count: u32) {
    if count == 0 {
        return;
    }
    if v2.quarantine_min_count == 0 || xid < v2.quarantine_min_safexid {
        v2.quarantine_min_safexid = xid;
        v2.quarantine_min_count = count;
    } else if xid == v2.quarantine_min_safexid {
        v2.quarantine_min_count = v2.quarantine_min_count.wrapping_add(count);
    }
}

#[inline]
unsafe fn fsmq_ptr(p: *const u8, nentries: u32) -> *const SiftQueueDirectory {
    // SAFETY: directory trailer sits immediately after `ext[nentries]` inside the page payload.
    unsafe {
        p.add(SIFT_FSM_PAGE_HDR_SIZE + (nentries as usize) * size_of::<SiftFsmExtent>())
            .cast()
    }
}

#[inline]
unsafe fn fsmq_mut_ptr(p: *mut u8, nentries: u32) -> *mut SiftQueueDirectory {
    // SAFETY: directory trailer sits immediately after `ext[nentries]` inside the page payload.
    unsafe {
        p.add(SIFT_FSM_PAGE_HDR_SIZE + (nentries as usize) * size_of::<SiftFsmExtent>())
            .cast()
    }
}

#[inline]
unsafe fn read_hdr(p: *const u8) -> CSiftFsmPageHdr {
    let mut h = CSiftFsmPageHdr {
        magic: 0,
        flags: 0,
        size_class: 0,
        crc32c: 0,
        nentries: 0,
        next_blk: 0,
        pad: 0,
    };
    // SAFETY: `p` points to `SiftFsmPageData` (24-byte header).
    unsafe { ptr::copy_nonoverlapping(p, (&raw mut h).cast::<u8>(), SIFT_FSM_PAGE_HDR_SIZE) };
    h
}

#[inline]
unsafe fn read_ext(p: *const u8, i: u32) -> SiftFsmExtent {
    let mut e = SiftFsmExtent {
        start: 0,
        nblocks: 0,
        fence: 0,
    };
    // SAFETY: `i < nentries <= SIFT_FSM_PAGE_CAP`.
    unsafe {
        ptr::copy_nonoverlapping(
            p.add(SIFT_FSM_PAGE_HDR_SIZE + (i as usize) * size_of::<SiftFsmExtent>()),
            (&raw mut e).cast::<u8>(),
            size_of::<SiftFsmExtent>(),
        );
    }
    e
}

unsafe fn note_page(summary: &mut SiftFsmRootV2, p: *const u8, valid_only: bool) {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2_pg_phase_visit(PV_NOTE_PAGE) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let h = unsafe { read_hdr(p) };
    let slot = h.pad & 0xFFFF;
    let count = h.pad >> 16;
    if count != 0 && slot < h.nentries {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let sx = unsafe { read_ext(p, slot) }.fence;
        if !valid_only || sx != INVALID_FULL_XID {
            note_min(summary, sx, count);
            return;
        }
    }
    for i in 0..h.nentries {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let sx = unsafe { read_ext(p, i) }.fence;
        if !valid_only || sx != INVALID_FULL_XID {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_fsm_quarantine_note(summary, sx) };
        }
    }
}

#[inline]
fn merge_min(summary: &mut SiftFsmRootV2, tree: &CFsmQueueTree) {
    note_min(
        summary,
        tree.summary.quarantine_min_safexid,
        tree.summary.quarantine_min_count,
    );
}

unsafe fn queue_tree(blk: u32, p: *const u8) -> CFsmQueueTree {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let h = unsafe { read_hdr(p) };
    let mut tree = CFsmQueueTree {
        blk,
        next: h.next_blk,
        ..CFsmQueueTree::default()
    };
    if (h.flags & SIFT_FSM_PAGE_DIRECTORY) == 0 {
        tree.dir.rank = u32::MAX;
        return tree;
    }
    // SAFETY: directory flag guarantees `SiftQueueDirectory` trailer is present.
    unsafe {
        ptr::copy_nonoverlapping(
            fsmq_ptr(p, h.nentries).cast::<u8>(),
            (&raw mut tree.dir).cast::<u8>(),
            size_of::<SiftQueueDirectory>(),
        );
    }
    tree.local_count = h.pad >> 16;
    note_min(&mut tree.summary, tree.dir.min_safexid, tree.local_count);
    note_min(
        &mut tree.summary,
        tree.dir.children_min,
        tree.dir.children_count,
    );
    tree
}

unsafe fn read_tree(rel: *mut c_void, blk: u32) -> Result<CFsmQueueTree, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2_pg_phase_visit(PV_READ_TREE) };
    let mut img = [0u8; BLCKSZ];
    read_list_page_copy(rel, blk, SIFT_FSM_CLASS_QUEUE, &mut img)?;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    Ok(unsafe { queue_tree(blk, img.as_ptr().add(SIFT_PAGE_DATA_OFFSET)) })
}

fn join_children(dir: &mut SiftQueueDirectory, left: &CFsmQueueTree, right: &CFsmQueueTree) {
    let mut summary = SiftFsmRootV2 {
        quarantine_min_safexid: 0,
        quarantine_min_count: 0,
        window_prev: [0; 3],
    };
    merge_min(&mut summary, left);
    merge_min(&mut summary, right);
    dir.children_min = summary.quarantine_min_safexid;
    dir.children_count = summary.quarantine_min_count;
    dir.rank = left.dir.rank + 1;
    dir.right = right.blk;
    dir.after = right.dir.after;
}

/// FFI entrypoint for `sift_fsm_queue_push`.
///
/// # Safety
/// `forest` and `p` must be valid writable pointers; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_queue_push(
    forest: *mut CFsmQueueForest,
    blk: u32,
    p: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let f = unsafe { &mut *forest };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut h = unsafe { read_hdr(p) };
        let mut dir = SiftQueueDirectory {
            min_safexid: 0,
            children_min: 0,
            children_count: 0,
            rank: 0,
            right: INVALID_BLOCK_NUMBER,
            after: h.next_blk,
            repair_tree: 0,
            repair_path: 0,
        };
        let mut n = f.n as usize;
        if n >= 2 && f.trees[n - 1].dir.rank == f.trees[n - 2].dir.rank {
            let left = f.trees[n - 1];
            let right = f.trees[n - 2];
            join_children(&mut dir, &left, &right);
            n -= 2;
        }
        if n >= f.trees.len() {
            return Err(internal_err(
                "skew binary queue fits the block address space",
            ));
        }
        h.flags |= SIFT_FSM_PAGE_DIRECTORY;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping((&raw const h).cast::<u8>(), p, SIFT_FSM_PAGE_HDR_SIZE);
            ptr::copy_nonoverlapping(
                (&raw const dir).cast::<u8>(),
                fsmq_mut_ptr(p, h.nentries).cast::<u8>(),
                size_of::<SiftQueueDirectory>(),
            );
            sift_fsm_queue_summarize(p);
            f.trees[n] = queue_tree(blk, p);
        }
        f.n = (n + 1) as c_int;
        Ok(())
    })
}

unsafe fn repair_path(rel: *mut c_void, mut head: CFsmQueueTree) -> Result<(), SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2_pg_phase_visit(PV_REPAIR_PATH) };
    let mut path = head.dir.repair_path;
    let mut blk = head.dir.repair_tree;
    let mut parents = [CFsmQueueTree::default(); 32];
    let mut n = 0usize;
    while path > 1 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let tree = unsafe { read_tree(rel, blk)? };
        if tree.dir.rank == 0 || tree.dir.rank >= 32 || n >= parents.len() {
            return Err(corrupt_err(format!(
                "Invalid quarantine directory path at block {blk}."
            )));
        }
        parents[n] = tree;
        n += 1;
        blk = if (path & 1) != 0 {
            tree.dir.right
        } else {
            tree.next
        };
        path >>= 1;
    }
    while n > 0 {
        n -= 1;
        let mut tree = parents[n];
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let left = unsafe { read_tree(rel, tree.next)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let right = unsafe { read_tree(rel, tree.dir.right)? };
        join_children(&mut tree.dir, &left, &right);
        if tree.blk != head.blk {
            write_tree(rel, tree.blk, &tree.dir, INVALID_BLOCK_NUMBER)?;
        } else {
            head.dir = tree.dir;
        }
    }
    head.dir.repair_path = 0;
    head.dir.repair_tree = 0;
    write_tree(rel, head.blk, &head.dir, INVALID_BLOCK_NUMBER)?;
    Ok(())
}

unsafe fn queue_load_inner(
    rel: *mut c_void,
    head: u32,
    forest: &mut CFsmQueueForest,
) -> Result<(), SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2_pg_phase_visit(PV_QUEUE_LOAD) };
    forest.n = 0;
    if head == INVALID_BLOCK_NUMBER {
        return Ok(());
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut tree = unsafe { read_tree(rel, head)? };
    if tree.dir.repair_path != 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { repair_path(rel, tree)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        tree = unsafe { read_tree(rel, head)? };
    }
    loop {
        if forest.n as usize == forest.trees.len() {
            return Err(corrupt_err("Too many quarantine directory roots."));
        }
        forest.trees[forest.n as usize] = tree;
        forest.n += 1;
        if tree.dir.rank == u32::MAX || tree.dir.after == INVALID_BLOCK_NUMBER {
            break;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        tree = unsafe { read_tree(rel, tree.dir.after)? };
    }
    let n = forest.n as usize;
    forest.trees[..n].reverse();
    Ok(())
}

/// FFI entrypoint for `sift_fsm_queue_load`.
///
/// # Safety
/// `rel` and `forest` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_queue_load(
    rel: *mut c_void,
    head: u32,
    forest: *mut CFsmQueueForest,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { queue_load_inner(rel, head, &mut *forest) }
    })
}
