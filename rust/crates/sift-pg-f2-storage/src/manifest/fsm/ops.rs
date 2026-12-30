use crate::c::CAbiHost;
use crate::manifest::fsm::slab_sweep::{CRsRelLocator, with_online_reclaim_neg};
use crate::manifest::{
    CSiftExtent, CSiftFsmSlabTableHdr, in_slice, page_mut, page_ref, req_ref, require_rel,
    write_out_slice,
};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_fsm::pages::{FsmChainPage, FsmListPage, FsmRootPage};
use sift_f2_fsm::slab::{
    SlabDirectory, meta_reserve, slab_dir_choose_take, slab_first_free, slab_free_class,
    slab_table_find, slab_take_window,
};
use sift_f2_fsm::slab_ops::plan_online_reclaim_coalesced;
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
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CRsStructDrainEval {
    pub kind: u8,
    pub freshly_fenced: bool,
    pub has_fence: bool,
    pub _pad: u8,
    pub through: u64,
    pub fence_epoch: u64,
    pub fence_lsn: u64,
}
unsafe fn slab_table_slice<'a>(
    t: *const CSiftFsmSlabTableHdr,
) -> Option<(CSiftFsmSlabTableHdr, &'a [SiftFsmSlab])> {
    unsafe {
        if t.is_null() {
            return None;
        }
        let hdr = ptr::read(t);
        let slabs = if hdr.nslabs == 0 {
            &[]
        } else {
            let base = t
                .byte_add(core::mem::size_of::<CSiftFsmSlabTableHdr>())
                .cast::<SiftFsmSlab>();
            sift_pg_base::guard::opt_slice(base, hdr.nslabs as usize)
        };
        Some((hdr, slabs))
    }
}
unsafe fn plan_victims_with_dir<T: Copy, G, P>(
    rel: *mut HostRel,
    max_pages: usize,
    out: *mut T,
    cap: u32,
    out_n: *mut u32,
    out_scanned: *mut bool,
    out_has_chain: *mut bool,
    err: &mut SiftErrBuf,
    fn_name: &str,
    should_scan: G,
    plan_fn: P,
) -> SiftStatus
where
    G: FnOnce(&FsmRootPage) -> bool,
    P: FnOnce(&SlabDirectory, &FsmRootPage, usize) -> Vec<T>,
{
    unsafe {
        {
            let _f = || {
                let rel_h = require_rel(rel, fn_name)?;
                let eng: FsmEngine<'static, CAbiHost, NoopLifecycle> =
                    FsmEngine::new(&CAbiHost, rel_h);
                let root = eng.read_root()?;
                if let Some(hc) = out_has_chain.as_mut() {
                    *hc = root.chain != 0;
                }
                if !should_scan(&root) {
                    {
                        write_out_slice::<T>(&[], out, cap as usize, out_n, fn_name)?;
                        if let Some(sc) = out_scanned.as_mut() {
                            *sc = false;
                        }
                    }
                    return Ok(());
                }
                let dir = SlabDirectory::load(&CAbiHost, rel_h, &root, max_pages.max(16))?;
                let items = plan_fn(&dir, &root, cap as usize);
                {
                    write_out_slice(&items, out, cap as usize, out_n, fn_name)?;
                    if let Some(sc) = out_scanned.as_mut() {
                        *sc = true;
                    }
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe fn sift_rs_fsm_slab_free_class(
    m: *const SiftFsmMetaPageData,
    want: i32,
    split: bool,
) -> i32 {
    let Some(meta) = (unsafe { m.as_ref() }) else {
        return -1;
    };
    if want < 0 {
        return -1;
    }
    slab_free_class(&meta.class_free_extents, want as usize, split).map_or(-1, |k| k as i32)
}
pub unsafe fn sift_rs_fsm_slab_take_window(
    slab: *mut SiftFsmSlab,
    max_take: u32,
    out_lo: *mut u32,
    out_mask: *mut u32,
) -> u32 {
    unsafe {
        let (Some(s), Some(lo), Some(mask)) = (slab.as_mut(), out_lo.as_mut(), out_mask.as_mut())
        else {
            return 0;
        };
        let (res_lo, res_mask, got) = slab_take_window(s, max_take);
        *lo = res_lo;
        *mask = res_mask;
        got
    }
}
pub unsafe fn sift_rs_fsm_table_find(t: *const CSiftFsmSlabTableHdr, blk: u32) -> i32 {
    let Some((_, slabs)) = (unsafe { slab_table_slice(t) }) else {
        return -1;
    };
    slab_table_find(slabs, BlockNo::new(blk)).map_or(-1, |idx| idx as i32)
}
pub fn sift_rs_fsm_dir_choose_take(
    n: u32,
    lowest_free: i32,
    lowest_partial: i32,
    move_active: bool,
) -> i32 {
    slab_dir_choose_take(n as usize, lowest_free, lowest_partial, move_active)
        .map_or(-1, |idx| idx as i32)
}
pub unsafe fn sift_rs_fsm_slab_first_free(s: *const SiftFsmSlab) -> u32 {
    match unsafe { s.as_ref() } {
        Some(slab) => slab_first_free(slab).map_or(BlockNo::INVALID.as_u32(), BlockNo::as_u32),
        None => BlockNo::INVALID.as_u32(),
    }
}
pub unsafe fn sift_rs_fsm_check_chain_page(
    page: *const u8,
    blk: u32,
) -> Result<(), sift_host::SiftError> {
    let buf = unsafe { page_ref(page, "sift_rs_fsm_check_chain_page") }?;
    let _ = FsmChainPage::decode(BlockNo::new(blk), buf)?;
    Ok(())
}

pub(crate) unsafe fn sift_rs_fsm_plan_empty_slabs(
    rel: *mut HostRel,
    hw: u32,
    truncating: bool,
    out: *mut CRsEmptyVictim,
    cap: u32,
    out_n: *mut u32,
    out_scanned: *mut bool,
    out_has_chain: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        plan_victims_with_dir(
            rel,
            hw as usize,
            out,
            cap,
            out_n,
            out_scanned,
            out_has_chain,
            &mut *err,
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
pub(crate) unsafe fn sift_rs_fsm_plan_suffix_trims(
    rel: *mut HostRel,
    hw: u32,
    out: *mut CRsSuffixVictim,
    cap: u32,
    out_n: *mut u32,
    out_scanned: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        plan_victims_with_dir(
            rel,
            hw as usize,
            out,
            cap,
            out_n,
            out_scanned,
            core::ptr::null_mut(),
            &mut *err,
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
#[derive(Default)]
pub(crate) struct RsOnlineReclaimPlan {
    pub empty: Vec<CRsEmptyVictim>,
    pub suffix: Vec<CRsSuffixVictim>,
    pub sparse_floor: Option<BlockNo>,
    pub root_lsn: u64,
    pub meta_free: u64,
    pub scanned: bool,
}

pub(crate) unsafe fn sift_rs_fsm_plan_online_reclaim(
    rel: *mut HostRel,
    loc: *const CRsRelLocator,
    hw: u32,
    empty_cap: u32,
    suffix_cap: u32,
) -> Result<RsOnlineReclaimPlan, SiftError> {
    let rel_h = require_rel(rel, "sift_rs_fsm_plan_online_reclaim")?;
    let rel_loc = (*unsafe { req_ref(loc, "sift_rs_fsm_plan_online_reclaim")? }).into();
    let eng: FsmEngine<'static, CAbiHost, NoopLifecycle> = FsmEngine::new(&CAbiHost, rel_h);
    let root = eng.read_root()?;
    let plan = with_online_reclaim_neg(|neg| {
        plan_online_reclaim_coalesced(
            &CAbiHost,
            rel_h,
            &root,
            rel_loc,
            hw,
            empty_cap as usize,
            suffix_cap as usize,
            neg,
        )
    })?;
    Ok(RsOnlineReclaimPlan {
        empty: plan
            .empty
            .into_iter()
            .map(|v| CRsEmptyVictim {
                start: v.start.as_u32(),
                nblocks: v.nblocks,
                owner_blk: v.owner_blk.as_u32(),
                prev_blk: v.prev_blk.as_u32(),
                lone_host: v.lone_host,
                nslabs_after: v.nslabs_after,
            })
            .collect(),
        suffix: plan
            .suffix
            .into_iter()
            .map(|v| CRsSuffixVictim {
                start: v.start.as_u32(),
                old_nblocks: v.old_nblocks,
                keep: v.keep,
                owner_blk: v.owner_blk.as_u32(),
                nslabs: v.nslabs,
            })
            .collect(),
        sparse_floor: plan.sparse_floor,
        root_lsn: plan.root_lsn,
        meta_free: u64::from(root.meta.meta_free_count),
        scanned: plan.scanned,
    })
}

pub(crate) unsafe fn sift_rs_fsm_plan_host_move(
    rel: *mut HostRel,
    max_pages: u32,
    out: *mut CRsHostMovePlan,
) -> Result<(), SiftError> {
    let rel_h = require_rel(rel, "sift_rs_fsm_plan_host_move")?;
    let Some(dst) = (unsafe { out.as_mut() }) else {
        return Err(SiftError::invalid(
            "sift_rs_fsm_plan_host_move: out must not be null",
        ));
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
    let dir = SlabDirectory::load(&CAbiHost, rel_h, &root, (max_pages as usize).max(16))?;
    if let Some(plan) = plan_host_move(&dir, &root) {
        *dst = CRsHostMovePlan {
            owner_blk: plan.owner_blk.as_u32(),
            prev_blk: plan.prev_blk.as_u32(),
            target_start: plan.target_start.as_u32(),
        };
    }
    Ok(())
}
pub unsafe fn sift_rs_fsm_list_insert_sorted(
    page: *mut u8,
    ext: *const SiftFsmExtent,
    n: i32,
    out_taken: *mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(taken_dst) = out_taken.as_mut() else {
            return Err(SiftError::invalid(
                "sift_rs_fsm_list_insert_sorted: out_taken must not be null",
            ));
        };
        if n <= 0 {
            *taken_dst = 0;
            return Ok(());
        }
        let slice = in_slice(ext, n as usize, "sift_rs_fsm_list_insert_sorted")?;
        let buf = page_mut(page, "sift_rs_fsm_list_insert_sorted")?;
        *taken_dst = FsmListPage::insert_sorted_desc_in_buf(buf, slice)? as i32;
        Ok(())
    }
}
pub unsafe fn sift_rs_fsm_append_queue_entries(
    page: *mut u8,
    ext: *const CSiftExtent,
    n: i32,
    fence: u64,
    f24_ext_write_allowed: bool,
    format_version: u16,
    out_is_queue: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let buf = page_mut(page, "sift_rs_fsm_append_queue_entries")?;
        let slice = in_slice(ext, n.max(0) as usize, "sift_rs_fsm_append_queue_entries")?;
        let mut ranges = Vec::with_capacity(slice.len());
        for e in slice {
            ranges.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
        }
        let is_q =
            append_entries_to_page_buf(buf, &ranges, fence, f24_ext_write_allowed, format_version)?;
        if let Some(dst) = out_is_queue.as_mut() {
            *dst = is_q;
        }
        Ok(())
    }
}
pub fn sift_rs_fsm_validate_struct_entries(
    entries: &[SiftFsmExtent],

    struct_epoch: u64,
) -> Result<(), sift_host::SiftError> {
    let slice = entries;
    validate_struct_queue_entries(slice, struct_epoch)
}

pub unsafe fn sift_rs_fsm_eval_struct_head_drain(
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let root_buf = page_ref(root_page, "sift_rs_fsm_eval_struct_head_drain")?;
        let head_buf = page_ref(head_page, "sift_rs_fsm_eval_struct_head_drain")?;
        let Some(dst) = out.as_mut() else {
            return Err(SiftError::invalid(
                "sift_rs_fsm_eval_struct_head_drain: out must not be null",
            ));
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
    }
}
