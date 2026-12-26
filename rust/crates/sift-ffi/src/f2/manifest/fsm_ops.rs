//! Thin C-ABI FFI shims backed by `#![forbid(unsafe_code)]` `sift-f2-fsm`
//! for `src/core/f2/fsm/{slab,slab_reclaim,chain,struct_queue,sweep,lists,reclaim}.c`.

use core::ptr;
use core::slice;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_fsm::pages::{FsmChainPage, FsmListPage, FsmRootPage};
use sift_f2_fsm::slab::{
    SlabDirectory, meta_below_reserve_raw, meta_reserve, slab_dir_choose_take, slab_first_free,
    slab_free_class, slab_table_find, slab_take_window,
};
use sift_f2_fsm::slab_reclaim::{plan_empty_slabs, plan_host_move, plan_suffix_trims};
use sift_f2_fsm::struct_queue::{
    StructQueueDrainDecision, append_entries_to_page_buf, evaluate_struct_head_drain,
    record_replay_fence, validate_struct_queue_entries,
};
use sift_f2_fsm::wire::{
    SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_KEEP_SLABS, SIFT_TAIL_SHRINK_MIN_BLOCKS, SiftFsmExtent,
    SiftFsmMetaPageData, SiftFsmSlab, SiftFsmStructFence,
};
use sift_f2_fsm::{FsmEngine, NoopLifecycle};
use sift_host::{BlockNo, ExtentRange, SiftError};

use crate::c_host::CAbiHost;
use crate::ffi_guard;

use super::{
    CSiftExtent, CSiftFsmSlabTableHdr, in_slice, page_mut, page_ref, require_rel, write_out_slice,
};

/// C-ABI mirror of `EmptyVictim` in `src/core/f2/fsm/slab_reclaim.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CRsEmptyVictim {
    pub start: u32,
    pub nblocks: u32,
    pub owner_blk: u32,
    pub prev_blk: u32,
    pub lone_host: bool,
    pub nslabs_after: u32,
}

/// C-ABI mirror of `SuffixVictim` in `src/core/f2/fsm/slab_reclaim.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CRsSuffixVictim {
    pub start: u32,
    pub old_nblocks: u32,
    pub keep: u32,
    pub owner_blk: u32,
    pub nslabs: u32,
}

/// C-ABI mirror of `HostMovePlan` in `src/core/f2/fsm/slab_reclaim.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CRsHostMovePlan {
    pub owner_blk: u32,
    pub prev_blk: u32,
    pub target_start: u32,
}

/// C-ABI result for `evaluate_struct_head_drain` (`reclaim_head` in `struct_queue.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CRsStructDrainEval {
    /// 0 = Empty, 1 = BlockedByReader, 2 = BlockedByReplay, 3 = NeedHeadCapBit51, 4 = Drain.
    pub kind: u8,
    pub freshly_fenced: bool,
    pub has_fence: bool,
    pub _pad: u8,
    pub through: u64,
    pub fence_epoch: u64,
    pub fence_lsn: u64,
}

/// Null-safe read slice over a `SiftFsmSlabTable`'s flexible `slab[]` array.
///
/// # Safety
/// `t` must point to a valid `CSiftFsmSlabTableHdr` followed by `t.nslabs` slabs,
/// with pointer provenance covering the full flexible-array table.
unsafe fn slab_table_slice<'a>(
    t: *const CSiftFsmSlabTableHdr,
) -> Option<(CSiftFsmSlabTableHdr, &'a [SiftFsmSlab])> {
    if t.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `t` points to a valid `SiftFsmSlabTable` header.
    let hdr = unsafe { ptr::read(t) };
    let slabs = if hdr.nslabs == 0 {
        &[]
    } else {
        // SAFETY: `slab[]` immediately follows the 8-byte header with `hdr.nslabs` entries.
        unsafe {
            let base = t
                .cast::<u8>()
                .add(core::mem::size_of::<CSiftFsmSlabTableHdr>())
                .cast::<SiftFsmSlab>();
            slice::from_raw_parts(base, hdr.nslabs as usize)
        }
    };
    Some((hdr, slabs))
}

/// Shared slab-directory planner wrapper for `plan_empty_slabs` and `plan_suffix_trims`.
///
/// # Safety
/// `rel` must be a valid `HostRel`; `out` holds `cap` writable `T`s; `out_n`, `out_scanned`, `err` valid.
#[allow(clippy::too_many_arguments)]
unsafe fn plan_victims_with_dir<T: Copy, G, P>(
    rel: *mut HostRel,
    max_pages: usize,
    out: *mut T,
    cap: u32,
    out_n: *mut u32,
    out_scanned: *mut bool,
    err: *mut SiftErrBuf,
    fn_name: &str,
    should_scan: G,
    plan_fn: P,
) -> SiftStatus
where
    G: FnOnce(&FsmRootPage) -> bool,
    P: FnOnce(&SlabDirectory, &FsmRootPage, usize) -> Vec<T>,
{
    ffi_guard!(err, {
        let rel_h = require_rel(rel, fn_name)?;
        let eng: FsmEngine<'static, CAbiHost, NoopLifecycle> = FsmEngine::new(&CAbiHost, rel_h);
        let root = eng.read_root()?;
        if !should_scan(&root) {
            // SAFETY: caller passes valid `out_n` and optional `out_scanned`.
            unsafe {
                write_out_slice::<T>(&[], out, cap as usize, out_n, fn_name)?;
                if let Some(sc) = out_scanned.as_mut() {
                    *sc = false;
                }
            }
            return Ok(());
        }
        // Load slab chain directly without re-reading Block 0 (caller holds Block 0 exclusively in FsmCtx).
        let dir = SlabDirectory::load(&CAbiHost, rel_h, &root, max_pages.max(16))?;
        let items = plan_fn(&dir, &root, cap as usize);
        // SAFETY: caller passes valid `out[0..cap]`, `out_n`, and optional `out_scanned`.
        unsafe {
            write_out_slice(&items, out, cap as usize, out_n, fn_name)?;
            if let Some(sc) = out_scanned.as_mut() {
                *sc = true;
            }
        }
        Ok(())
    })
}

/// Live `slab_free_class` backed by `sift_f2_fsm::slab::slab_free_class`.
///
/// # Safety
/// `m` must be null or point to a valid `SiftFsmMetaPageData`.
pub unsafe extern "C" fn sift_rs_fsm_slab_free_class(
    m: *const SiftFsmMetaPageData,
    want: i32,
    split: bool,
) -> i32 {
    // SAFETY: caller passes null or a valid `SiftFsmMetaPageData`.
    let Some(meta) = (unsafe { m.as_ref() }) else {
        return -1;
    };
    if want < 0 {
        return -1;
    }
    slab_free_class(&meta.class_free_extents, want as usize, split).map_or(-1, |k| k as i32)
}

/// Live `sift_fsm_slab_take_window` bitmap scan backed by `sift_f2_fsm::slab::slab_take_window`.
///
/// # Safety
/// `slab`, `out_lo`, and `out_mask` must be valid writable pointers.
pub unsafe extern "C" fn sift_rs_fsm_slab_take_window(
    slab: *mut SiftFsmSlab,
    max_take: u32,
    out_lo: *mut u32,
    out_mask: *mut u32,
) -> u32 {
    // SAFETY: caller passes valid writable pointers.
    let (Some(s), Some(lo), Some(mask)) = (
        unsafe { slab.as_mut() },
        unsafe { out_lo.as_mut() },
        unsafe { out_mask.as_mut() },
    ) else {
        return 0;
    };
    let (res_lo, res_mask, got) = slab_take_window(s, max_take);
    *lo = res_lo;
    *mask = res_mask;
    got
}

/// Live `meta_below_reserve` backed by `sift_f2_fsm::slab::meta_below_reserve_raw`.
pub extern "C" fn sift_rs_fsm_meta_below_reserve(
    meta_free_count: u32,
    nslabs: u32,
    quarantine_extents: u32,
    struct_pending_blocks: u64,
) -> bool {
    meta_below_reserve_raw(
        meta_free_count,
        nslabs,
        quarantine_extents,
        struct_pending_blocks,
    )
}

/// Live `sift_fsm_table_find` backed by `sift_f2_fsm::slab::slab_table_find`.
///
/// # Safety
/// `t` points to a valid `SiftFsmSlabTable`.
pub unsafe extern "C" fn sift_rs_fsm_table_find(t: *const CSiftFsmSlabTableHdr, blk: u32) -> i32 {
    // SAFETY: caller guarantees `t` is a valid slab table.
    let Some((_, slabs)) = (unsafe { slab_table_slice(t) }) else {
        return -1;
    };
    slab_table_find(slabs, BlockNo::new(blk)).map_or(-1, |idx| idx as i32)
}

/// Live `slab_dir_choose_take` (`chain.c:sift_fsm_dir_take`).
pub extern "C" fn sift_rs_fsm_dir_choose_take(
    n: u32,
    lowest_free: i32,
    lowest_partial: i32,
    move_active: bool,
) -> i32 {
    slab_dir_choose_take(n as usize, lowest_free, lowest_partial, move_active)
        .map_or(-1, |idx| idx as i32)
}

/// Live `slab_first_free` (`slab_reclaim.c`) backed by `sift_f2_fsm::slab::slab_first_free`.
///
/// # Safety
/// `s` points to a valid `SiftFsmSlab` (or null).
pub unsafe extern "C" fn sift_rs_fsm_slab_first_free(s: *const SiftFsmSlab) -> u32 {
    // SAFETY: caller passes null or valid `SiftFsmSlab`.
    match unsafe { s.as_ref() } {
        Some(slab) => slab_first_free(slab).map_or(BlockNo::INVALID.as_u32(), BlockNo::as_u32),
        None => BlockNo::INVALID.as_u32(),
    }
}

/// Live `check_chain_page` (`chain.c`) backed by `sift_f2_fsm::pages::FsmChainPage::decode`.
///
/// # Safety
/// `page` points to `BLCKSZ` readable bytes; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_check_chain_page(
    page: *const u8,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides a readable BLCKSZ page buffer.
        let buf = unsafe { page_ref(page, "sift_rs_fsm_check_chain_page") }?;
        let _ = FsmChainPage::decode(BlockNo::new(blk), buf)?;
        Ok(())
    })
}

/// Live `plan_empty_batch` (`slab_reclaim.c`) backed by `sift_f2_fsm::slab_reclaim::plan_empty_slabs`.
///
/// # Safety
/// `rel` is a valid `HostRel`; `out` holds `cap` writable `CRsEmptyVictim`s; `out_n`, `out_scanned`, `err` valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_fsm_plan_empty_slabs(
    rel: *mut HostRel,
    hw: u32,
    truncating: bool,
    out: *mut CRsEmptyVictim,
    cap: u32,
    out_n: *mut u32,
    out_scanned: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards validated caller contract to `plan_victims_with_dir`.
    unsafe {
        plan_victims_with_dir(
            rel,
            hw as usize,
            out,
            cap,
            out_n,
            out_scanned,
            err,
            "sift_rs_fsm_plan_empty_slabs",
            |root| root.chain != 0 || (root.slabs.len() as u32) > SIFT_FSM_KEEP_SLABS,
            |dir, root, max| {
                plan_empty_slabs(dir, root, BlockNo::new(hw), truncating, max)
                    .into_iter()
                    .map(|v| CRsEmptyVictim {
                        start: v.start.as_u32(),
                        nblocks: v.nblocks,
                        owner_blk: v.owner_blk.as_u32(),
                        prev_blk: v.prev_blk.as_u32(),
                        lone_host: v.lone_host,
                        nslabs_after: v.nslabs_after,
                    })
                    .collect()
            },
        )
    }
}

/// Live `plan_suffix_batch` (`slab_reclaim.c`) backed by `sift_f2_fsm::slab_reclaim::plan_suffix_trims`.
///
/// # Safety
/// `rel` is a valid `HostRel`; `out` holds `cap` writable `CRsSuffixVictim`s; `out_n`, `out_scanned`, `err` valid.
pub(crate) unsafe extern "C" fn sift_rs_fsm_plan_suffix_trims(
    rel: *mut HostRel,
    hw: u32,
    out: *mut CRsSuffixVictim,
    cap: u32,
    out_n: *mut u32,
    out_scanned: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards validated caller contract to `plan_victims_with_dir`.
    unsafe {
        plan_victims_with_dir(
            rel,
            hw as usize,
            out,
            cap,
            out_n,
            out_scanned,
            err,
            "sift_rs_fsm_plan_suffix_trims",
            |root| {
                let nroot = root.slabs.len() as u32;
                (root.chain != 0 || nroot > 1)
                    && u64::from(root.meta.meta_free_count)
                        >= u64::from(meta_reserve(nroot)) + SIFT_TAIL_SHRINK_MIN_BLOCKS
            },
            |dir, root, max| {
                plan_suffix_trims(dir, root, BlockNo::new(hw), max)
                    .into_iter()
                    .map(|v| CRsSuffixVictim {
                        start: v.start.as_u32(),
                        old_nblocks: v.old_nblocks,
                        keep: v.keep,
                        owner_blk: v.owner_blk.as_u32(),
                        nslabs: v.nslabs,
                    })
                    .collect()
            },
        )
    }
}

/// Live `plan_host_move_cb` (`slab_reclaim.c`) backed by `sift_f2_fsm::slab_reclaim::plan_host_move`.
///
/// # Safety
/// `rel` is a valid `HostRel`; `out` is writable; `err` null or writable.
pub(crate) unsafe extern "C" fn sift_rs_fsm_plan_host_move(
    rel: *mut HostRel,
    max_pages: u32,
    out: *mut CRsHostMovePlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rel_h = require_rel(rel, "sift_rs_fsm_plan_host_move")?;
        // SAFETY: caller passes a valid writable `out`.
        let Some(dst) = (unsafe { out.as_mut() }) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_plan_host_move: out must not be null".to_owned(),
            });
        };
        *dst = CRsHostMovePlan {
            owner_blk: BlockNo::INVALID.as_u32(),
            prev_blk: BlockNo::INVALID.as_u32(),
            target_start: 0,
        };
        let eng: FsmEngine<'static, CAbiHost, NoopLifecycle> = FsmEngine::new(&CAbiHost, rel_h);
        let root = eng.read_root()?;
        if root.chain == 0 {
            return Ok(());
        }
        // Load slab chain directly without re-reading Block 0 (caller holds Block 0 exclusively).
        let dir = SlabDirectory::load(&CAbiHost, rel_h, &root, (max_pages as usize).max(16))?;
        if let Some(plan) = plan_host_move(&dir, &root) {
            *dst = CRsHostMovePlan {
                owner_blk: plan.owner_blk.as_u32(),
                prev_blk: plan.prev_blk.as_u32(),
                target_start: plan.target_start.as_u32(),
            };
        }
        Ok(())
    })
}

/// Live `sift_fsm_push_class_in` page insertion + descending sort + sealing (`lists.c`).
///
/// # Safety
/// `page` points to a writable `BLCKSZ` buffer; `ext` holds `n` readable entries; `out_taken` & `err` valid.
pub unsafe extern "C" fn sift_rs_fsm_list_insert_sorted(
    page: *mut u8,
    ext: *const SiftFsmExtent,
    n: i32,
    out_taken: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes a valid writable `out_taken`.
        let Some(taken_dst) = (unsafe { out_taken.as_mut() }) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_list_insert_sorted: out_taken must not be null".to_owned(),
            });
        };
        if n <= 0 {
            *taken_dst = 0;
            return Ok(());
        }
        // SAFETY: `ext` holds `n` readable entries.
        let slice = unsafe { in_slice(ext, n as usize, "sift_rs_fsm_list_insert_sorted") }?;
        // SAFETY: `page` points to `BLCKSZ` writable bytes.
        let buf = unsafe { page_mut(page, "sift_rs_fsm_list_insert_sorted") }?;
        *taken_dst = FsmListPage::insert_sorted_desc_in_buf(buf, slice)? as i32;
        Ok(())
    })
}

/// Live `append_entries` (`struct_queue.c`) backed by `append_entries_to_page_buf`.
///
/// # Safety
/// `page` is a writable `BLCKSZ` buffer; `ext` holds `n` readable `CSiftExtent`s; `err` valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fsm_append_queue_entries(
    page: *mut u8,
    ext: *const CSiftExtent,
    n: i32,
    fence: u64,
    f24_ext_write_allowed: bool,
    format_version: u16,
    out_is_queue: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `page` points to `BLCKSZ` writable bytes.
        let buf = unsafe { page_mut(page, "sift_rs_fsm_append_queue_entries") }?;
        // SAFETY: `ext` holds `n.max(0)` readable `CSiftExtent`s.
        let slice =
            unsafe { in_slice(ext, n.max(0) as usize, "sift_rs_fsm_append_queue_entries") }?;
        let mut ranges = Vec::with_capacity(slice.len());
        for e in slice {
            ranges.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
        }
        let is_q =
            append_entries_to_page_buf(buf, &ranges, fence, f24_ext_write_allowed, format_version)?;
        // SAFETY: `out_is_queue` checked non-null.
        if let Some(dst) = unsafe { out_is_queue.as_mut() } {
            *dst = is_q;
        }
        Ok(())
    })
}

/// Live `sift_fsm_walk_struct_queue` entry validation (`struct_queue.c`).
///
/// # Safety
/// `entries` holds `n` readable `SiftFsmExtent`s; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_validate_struct_entries(
    entries: *const SiftFsmExtent,
    n: usize,
    struct_epoch: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let slice = {
            // SAFETY: `entries` holds `n` readable `SiftFsmExtent`s.
            unsafe { crate::guard::opt_slice(entries, n) }
        };
        validate_struct_queue_entries(slice, struct_epoch)
    })
}

/// Live `reclaim_head` drain & replay-fence evaluation (`struct_queue.c`).
///
/// # Safety
/// `root_page` and `head_page` are readable `BLCKSZ` buffers; `out` and `err` are writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fsm_eval_struct_head_drain(
    root_page: *const u8,
    head_page: *const u8,
    head_blk: u32,
    limit: u32,
    oldest_reader_epoch: u64,
    replayed_lsn: u64,
    root_lsn: u64,
    page_lsn: u64,
    drain_tail: bool,
    f24_ext_write_allowed: bool,
    format_version: u16,
    meta_format_minor: u16,
    meta_compat_flags: u64,
    out: *mut CRsStructDrainEval,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes readable `BLCKSZ` pages and writable `out`.
        let root_buf = unsafe { page_ref(root_page, "sift_rs_fsm_eval_struct_head_drain") }?;
        // SAFETY: caller passes readable `BLCKSZ` head page.
        let head_buf = unsafe { page_ref(head_page, "sift_rs_fsm_eval_struct_head_drain") }?;
        // SAFETY: caller passes writable `out`.
        let Some(dst) = (unsafe { out.as_mut() }) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_eval_struct_head_drain: out must not be null".to_owned(),
            });
        };
        let root = FsmRootPage::decode(root_buf)?;
        let mut head = FsmListPage::decode(head_buf, SIFT_FSM_CLASS_STRUCT_Q)?;
        head.page_lsn = page_lsn;
        let dec = evaluate_struct_head_drain(
            &root,
            &head,
            BlockNo::new(head_blk),
            limit as usize,
            oldest_reader_epoch,
            replayed_lsn,
            root_lsn,
            drain_tail,
            f24_ext_write_allowed,
            format_version,
            meta_format_minor,
            meta_compat_flags,
        );
        let fill_fence = |dst: &mut CRsStructDrainEval, f: Option<SiftFsmStructFence>| {
            if let Some(fence) = f {
                dst.has_fence = true;
                dst.fence_epoch = fence.epoch;
                dst.fence_lsn = fence.lsn;
            }
        };
        *dst = CRsStructDrainEval::default();
        match dec {
            StructQueueDrainDecision::Empty => dst.kind = 0,
            StructQueueDrainDecision::BlockedByReader { through, .. } => {
                dst.kind = 1;
                dst.through = through;
            }
            StructQueueDrainDecision::BlockedByReplay {
                fence,
                freshly_fenced,
                ..
            } => {
                dst.kind = 2;
                dst.freshly_fenced = freshly_fenced;
                fill_fence(dst, Some(fence));
            }
            StructQueueDrainDecision::NeedHeadCapBit51 {
                through,
                freshly_fenced,
            } => {
                dst.kind = 3;
                dst.through = through;
                dst.freshly_fenced = freshly_fenced;
                if freshly_fenced {
                    let mut sim = root;
                    let _ = record_replay_fence(&mut sim, &head, root_lsn, page_lsn, replayed_lsn);
                    fill_fence(dst, Some(sim.fence));
                }
            }
            StructQueueDrainDecision::Drain {
                through,
                freshly_fenced,
                fence,
                ..
            } => {
                dst.kind = 4;
                dst.through = through;
                dst.freshly_fenced = freshly_fenced;
                fill_fence(dst, fence);
            }
        }
        Ok(())
    })
}
