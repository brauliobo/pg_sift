//! Thin C-ABI FFI shims backed by `#![forbid(unsafe_code)]` `sift_f2_fsm::{slab_ops,sweep}`
//! for `src/core/f2/fsm/{slab_reclaim.c,sweep.c,slab.c,chain.c,fsm.c}`.

use core::cell::RefCell;
use core::ffi::c_void;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_fsm::pages::FsmRootPage;
use sift_f2_fsm::slab::SlabDirectory;
use sift_f2_fsm::slab_ops::{
    MetaPoolDryTable, SlabAddress, SlabMemoCache, SparseCursorCache, SparseRehomeHost,
    advance_struct_head_page, apply_empty_victim_on_pages, apply_host_move_on_pages,
    apply_suffix_victim_on_pages, eval_meta_batch_take, expand_pool_window,
    find_slab_owner_in_addrs, patch_plan_prev_after_unlink, rehome_sparse_lists, slab_set_in_page,
    sparse_list_head_from_root, stamp_detached_release_page, validate_host_move_target,
};
use sift_f2_fsm::slab_reclaim::{
    EmptySlabVictim, HostMovePlan, SuffixTrimVictim, plan_sparse_repack_floor,
};
use sift_f2_fsm::sweep::{AllocTouchTracker, RelLocator};
use sift_f2_wire::page::BLCKSZ;
use sift_host::{BlockNo, SiftError};

use crate::c_host::CAbiHost;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use super::fsm_ops::{CRsEmptyVictim, CRsHostMovePlan, CRsSuffixVictim};
use super::fsm_rt_r3::{read_list_page_copy, rehome_list_page, root_snapshot_copy};
use super::pg_io::CFsmCtx;
use super::{
    opt_page_mut, page_mut, page_ref_and_out, req_mut, req_ref, require_rel, write_out_slice,
};

thread_local! {
    static SPARSE_CURSORS: RefCell<SparseCursorCache> = const { RefCell::new(SparseCursorCache::new()) };
    static DRY_POOLS: RefCell<MetaPoolDryTable> = const { RefCell::new(MetaPoolDryTable::new()) };
    static ALLOC_TOUCHED: RefCell<AllocTouchTracker> = const { RefCell::new(AllocTouchTracker::new()) };
    static SLAB_MEMOS: RefCell<SlabMemoCache> = const { RefCell::new(SlabMemoCache::new()) };
}

/// C-ABI mutation outcome for `apply_empty_victim_on_pages`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRsEmptyDropOut {
    pub accepted: bool,
    pub at_end: bool,
    pub clear_chain_flag: bool,
    pub _pad: u8,
    pub new_hw: u32,
    pub nblocks: u32,
}

/// C-ABI mutation outcome for `apply_suffix_victim_on_pages`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRsSuffixTrimOut {
    pub accepted: bool,
    pub at_end: bool,
    pub _pad: [u8; 2],
    pub new_hw: u32,
    pub trim_start: u32,
    pub trim_nblocks: u32,
}

/// C-ABI relation locator mirror (`RelFileLocator`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRsRelLocator {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
}

impl From<CRsRelLocator> for RelLocator {
    fn from(r: CRsRelLocator) -> Self {
        Self::new(r.spc_oid, r.db_oid, r.rel_number)
    }
}

impl From<RelLocator> for CRsRelLocator {
    fn from(r: RelLocator) -> Self {
        Self {
            spc_oid: r.spc_oid,
            db_oid: r.db_oid,
            rel_number: r.rel_number,
        }
    }
}

impl From<&CRsHostMovePlan> for HostMovePlan {
    fn from(p: &CRsHostMovePlan) -> Self {
        Self {
            owner_blk: BlockNo::new(p.owner_blk),
            prev_blk: BlockNo::new(p.prev_blk),
            target_start: BlockNo::new(p.target_start),
        }
    }
}

/// Validates and applies one planned empty-slab drop directly onto PG page buffers.
///
/// # Safety
/// `root_page` is writable `BLCKSZ`; `owner_page` and `prev_page` are null or writable `BLCKSZ`;
/// `victim`, `out`, and `err` are valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fsm_apply_empty_victim(
    root_page: *mut u8,
    owner_page: *mut u8,
    prev_page: *mut u8,
    victim: *const CRsEmptyVictim,
    hw: u32,
    truncating: bool,
    out: *mut CRsEmptyDropOut,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid writable page buffers and victim/out pointers.
        let root_buf = unsafe { page_mut(root_page, "sift_rs_fsm_apply_empty_victim") }?;
        // SAFETY: caller provides optional writable `owner_page` and `prev_page`.
        let owner_buf = unsafe { opt_page_mut(owner_page, "owner_page") }?;
        // SAFETY: caller provides optional writable `prev_page`.
        let prev_buf = unsafe { opt_page_mut(prev_page, "prev_page") }?;
        // SAFETY: caller provides readable `victim` and writable `out`.
        let v = unsafe { req_ref(victim, "sift_rs_fsm_apply_empty_victim") }?;
        // SAFETY: caller provides writable `out`.
        let dst = unsafe { req_mut(out, "sift_rs_fsm_apply_empty_victim") }?;
        let ev = EmptySlabVictim {
            start: BlockNo::new(v.start),
            nblocks: v.nblocks,
            owner_blk: BlockNo::new(v.owner_blk),
            prev_blk: BlockNo::new(v.prev_blk),
            lone_host: v.lone_host,
            nslabs_after: v.nslabs_after,
        };
        let res = apply_empty_victim_on_pages(root_buf, owner_buf, prev_buf, &ev, hw, truncating)?;
        *dst = CRsEmptyDropOut {
            accepted: res.accepted,
            at_end: res.at_end,
            clear_chain_flag: res.clear_chain_flag,
            _pad: 0,
            new_hw: res.new_hw,
            nblocks: res.nblocks,
        };
        Ok(())
    })
}

/// Validates and applies one planned suffix trim directly onto PG page buffers.
///
/// # Safety
/// `root_page` is writable `BLCKSZ`; `owner_page` is null or writable `BLCKSZ`; `victim`, `out`, `err` valid.
pub unsafe extern "C" fn sift_rs_fsm_apply_suffix_victim(
    root_page: *mut u8,
    owner_page: *mut u8,
    victim: *const CRsSuffixVictim,
    hw: u32,
    out: *mut CRsSuffixTrimOut,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid writable page buffers and victim/out pointers.
        let (root_buf, owner_buf) = unsafe {
            (
                page_mut(root_page, "sift_rs_fsm_apply_suffix_victim")?,
                opt_page_mut(owner_page, "owner_page")?,
            )
        };
        // SAFETY: caller provides readable `victim` and writable `out`.
        let (v, dst) = unsafe {
            (
                req_ref(victim, "sift_rs_fsm_apply_suffix_victim")?,
                req_mut(out, "sift_rs_fsm_apply_suffix_victim")?,
            )
        };
        let sv = SuffixTrimVictim {
            start: BlockNo::new(v.start),
            old_nblocks: v.old_nblocks,
            keep: v.keep,
            owner_blk: BlockNo::new(v.owner_blk),
            nslabs: v.nslabs,
        };
        let res = apply_suffix_victim_on_pages(root_buf, owner_buf, &sv, hw)?;
        *dst = CRsSuffixTrimOut {
            accepted: res.accepted,
            at_end: res.at_end,
            _pad: [0; 2],
            new_hw: res.new_hw,
            trim_start: res.trim_start,
            trim_nblocks: res.trim_nblocks,
        };
        Ok(())
    })
}

/// Checks whether a host-move target is still valid and returns `(target_idx, new_blk)`.
///
/// # Safety
/// `owner_page` is readable `BLCKSZ`; `plan`, `out_valid`, `out_target_idx`, `out_new_blk`, `err` valid.
pub unsafe extern "C" fn sift_rs_fsm_validate_host_move(
    owner_page: *const u8,
    plan: *const CRsHostMovePlan,
    out_valid: *mut bool,
    out_target_idx: *mut u32,
    out_new_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid readable page and writable output pointers.
        let (obuf, v_dst) =
            unsafe { page_ref_and_out(owner_page, out_valid, "sift_rs_fsm_validate_host_move") }?;
        // SAFETY: caller provides valid `plan` and writable outputs.
        let hp = HostMovePlan::from(unsafe { req_ref(plan, "sift_rs_fsm_validate_host_move") }?);
        // SAFETY: caller provides writable `out_target_idx` and `out_new_blk`.
        let idx_dst = unsafe { req_mut(out_target_idx, "sift_rs_fsm_validate_host_move") }?;
        // SAFETY: caller provides writable `out_new_blk`.
        let blk_dst = unsafe { req_mut(out_new_blk, "sift_rs_fsm_validate_host_move") }?;
        match validate_host_move_target(obuf, &hp)? {
            Some((at, nb)) => {
                *v_dst = true;
                *idx_dst = at as u32;
                *blk_dst = nb.as_u32();
            }
            None => {
                *v_dst = false;
                *idx_dst = 0;
                *blk_dst = BlockNo::INVALID.as_u32();
            }
        }
        Ok(())
    })
}

/// Applies a validated chain host move to `root_page`, optional `prev_page`, and `new_page`.
///
/// # Safety
/// All non-null page pointers must be valid `BLCKSZ` buffers; `plan`, `out_ok`, `err` valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fsm_apply_host_move(
    root_page: *mut u8,
    owner_page: *const u8,
    prev_page: *mut u8,
    new_page: *mut u8,
    plan: *const CRsHostMovePlan,
    target_idx: u32,
    new_blk: u32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid readable `owner_page`, writable `out_ok`, and valid `plan`.
        let (obuf, ok_dst) =
            unsafe { page_ref_and_out(owner_page, out_ok, "sift_rs_fsm_apply_host_move") }?;
        // SAFETY: caller provides valid writable page buffers and `plan`.
        let hp = HostMovePlan::from(unsafe { req_ref(plan, "sift_rs_fsm_apply_host_move") }?);
        // SAFETY: caller provides valid writable `root_page`, optional `prev_page`, and `new_page`.
        let rbuf = unsafe { page_mut(root_page, "root_page") }?;
        // SAFETY: caller provides optional writable `prev_page`.
        let pbuf = unsafe { opt_page_mut(prev_page, "prev_page") }?;
        // SAFETY: caller provides writable `new_page`.
        let nbuf = unsafe { page_mut(new_page, "new_page") }?;
        *ok_dst = apply_host_move_on_pages(
            rbuf,
            obuf,
            pbuf,
            nbuf,
            &hp,
            target_idx as usize,
            BlockNo::new(new_blk),
        )?;
        Ok(())
    })
}

/// Patches remaining `prev_blk` links in a C `EmptyVictim` array after unlinking `plan[from_idx]`.
///
/// # Safety
/// `plan` holds `nplan` writable `CRsEmptyVictim` entries.
pub(crate) unsafe extern "C" fn sift_rs_fsm_patch_plan_prev(
    plan: *mut CRsEmptyVictim,
    nplan: u32,
    from_idx: u32,
) {
    // SAFETY: caller passes a valid array of `nplan` entries.
    let slice = unsafe { opt_slice_mut(plan, nplan as usize) };
    let idx = from_idx as usize;
    if idx >= slice.len() {
        return;
    }
    let mut vec: Vec<EmptySlabVictim> = slice
        .iter()
        .map(|v| EmptySlabVictim {
            start: BlockNo::new(v.start),
            nblocks: v.nblocks,
            owner_blk: BlockNo::new(v.owner_blk),
            prev_blk: BlockNo::new(v.prev_blk),
            lone_host: v.lone_host,
            nslabs_after: v.nslabs_after,
        })
        .collect();
    patch_plan_prev_after_unlink(&mut vec, idx);
    for (dst, src) in slice.iter_mut().zip(vec.iter()) {
        dst.prev_blk = src.prev_blk.as_u32();
    }
}

struct PgSparseHost {
    ctx: *mut c_void,
    rel: *mut c_void,
    hw: u32,
}

impl SparseRehomeHost for PgSparseHost {
    fn root_lsn(&self) -> Result<u64, SiftError> {
        let mut buf = [0u8; BLCKSZ];
        root_snapshot_copy(self.rel, &mut buf)?;
        Ok(FsmRootPage::decode(&buf)?.page_lsn)
    }

    fn sparse_repack_floor(&self) -> Result<(u32, bool), SiftError> {
        let rel_h = require_rel(self.rel.cast::<HostRel>(), "sparse_repack_floor")?;
        let mut buf = [0u8; BLCKSZ];
        root_snapshot_copy(self.rel, &mut buf)?;
        let root = FsmRootPage::decode(&buf)?;
        if root.chain == 0 && root.slabs.len() <= 2 {
            return Ok((BlockNo::INVALID.as_u32(), false));
        }
        let dir = SlabDirectory::load(&CAbiHost, rel_h, &root, (self.hw as usize).max(16))?;
        let floor = plan_sparse_repack_floor(&dir, &root)
            .map_or(BlockNo::INVALID.as_u32(), BlockNo::as_u32);
        Ok((floor, true))
    }

    fn list_head(&self, cls: i32) -> Result<u32, SiftError> {
        let mut buf = [0u8; BLCKSZ];
        root_snapshot_copy(self.rel, &mut buf)?;
        sparse_list_head_from_root(&buf, cls)
    }

    fn list_next(&self, cls: i32, blk: u32) -> Result<u32, SiftError> {
        let mut buf = [0u8; BLCKSZ];
        read_list_page_copy(self.rel, blk, cls, &mut buf)?;
        let lp = sift_f2_fsm::pages::FsmListPage::decode(&buf, cls as u16)?;
        Ok(lp.next_blk)
    }

    fn rehome_list_page(&self, cls: i32, prev: u32, blk: u32) -> Result<u32, SiftError> {
        // SAFETY: `ctx` is a valid `FsmCtx *`.
        unsafe { rehome_list_page(&mut *self.ctx.cast::<CFsmCtx>(), cls, prev, blk) }
    }
}

/// Live `sift_fsm_rehome_sparse_lists` backed by `sift_f2_fsm::slab_ops::rehome_sparse_lists`.
///
/// # Safety
/// `ctx` and `rel` are valid PG pointers; `loc`, `out_moved`, `out_scanned`, `err` valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_fsm_rehome_sparse_lists(
    ctx: *mut c_void,
    rel: *mut c_void,
    loc: *const CRsRelLocator,
    hw: u32,
    max_pages: u32,
    scan_max: u32,
    out_moved: *mut u32,
    out_scanned: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let (l, m_dst, s_dst) = unsafe {
            (
                req_ref(loc, "sift_rs_fsm_rehome_sparse_lists")?,
                req_mut(out_moved, "sift_rs_fsm_rehome_sparse_lists")?,
                req_mut(out_scanned, "sift_rs_fsm_rehome_sparse_lists")?,
            )
        };
        let host = PgSparseHost { ctx, rel, hw };
        let (moved, scanned) = SPARSE_CURSORS.with(|cell| {
            rehome_sparse_lists(
                &mut cell.borrow_mut(),
                (*l).into(),
                &host,
                max_pages,
                scan_max,
            )
        })?;
        *m_dst = moved;
        *s_dst = scanned;
        Ok(())
    })
}

/// Live `meta_batch_record` reserve evaluation (`slab.c`).
///
/// # Safety
/// `root_page` is readable `BLCKSZ`; `out_limit` and `err` are writable.
pub unsafe extern "C" fn sift_rs_fsm_eval_meta_batch_take(
    root_page: *const u8,
    pool_lost: bool,
    names_all_extents: bool,
    pool_span: u32,
    out_limit: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides a readable `BLCKSZ` root page and writable `out_limit`.
        let (buf, dst) =
            unsafe { page_ref_and_out(root_page, out_limit, "sift_rs_fsm_eval_meta_batch_take") }?;
        *dst = eval_meta_batch_take(buf, pool_lost, names_all_extents, pool_span)?;
        Ok(())
    })
}

/// Live pool window expansion (`meta_batch_record` in `slab.c`).
///
/// # Safety
/// `out` holds `out_cap` writable `u32`s; `out_n` and `err` are writable.
pub unsafe extern "C" fn sift_rs_fsm_expand_pool_window(
    lo: u32,
    mask: u32,
    pool_span: u32,
    out: *mut u32,
    out_cap: u32,
    out_n: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let blks = expand_pool_window(lo, mask, pool_span);
        // SAFETY: caller provides valid output buffer `out[0..out_cap]` and `out_n`.
        unsafe { write_out_slice(&blks, out, out_cap as usize, out_n, "expand_pool_window") }
    })
}

/// Live `slab_set` page bit flip (`chain.c`).
///
/// # Safety
/// `root_page` is writable `BLCKSZ`; `owner_chain_page` is null or writable `BLCKSZ`.
pub unsafe extern "C" fn sift_rs_fsm_slab_set_in_page(
    root_page: *mut u8,
    owner_chain_page: *mut u8,
    owner_blk: u32,
    blk: u32,
    free: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides writable `BLCKSZ` page buffer(s).
        let rbuf = unsafe { page_mut(root_page, "sift_rs_fsm_slab_set_in_page") }?;
        let cbuf = if owner_chain_page.is_null() {
            None
        } else {
            // SAFETY: non-null `owner_chain_page` points to writable `BLCKSZ` bytes.
            Some(unsafe { page_mut(owner_chain_page, "owner_chain_page") }?)
        };
        slab_set_in_page(rbuf, cbuf, BlockNo::new(owner_blk), BlockNo::new(blk), free)
    })
}

/// Live `MetaPoolDryTable` operations replacing `dry_pools[128]` in `fsm.c`.
///
/// # Safety
/// `loc` must be null or point to a valid `CRsRelLocator`.
pub unsafe extern "C" fn sift_rs_fsm_meta_pool_forget(loc: *const CRsRelLocator) {
    // SAFETY: caller passes a valid `CRsRelLocator` pointer (or null).
    if let Some(l) = unsafe { loc.as_ref() } {
        DRY_POOLS.with(|cell| cell.borrow_mut().forget((*l).into()));
    }
}

/// Checks whether a backend should retry refilling the meta pool (`fsm.c`).
///
/// # Safety
/// `loc` must point to a valid `CRsRelLocator`.
pub unsafe extern "C" fn sift_rs_fsm_meta_pool_should_refill(
    loc: *const CRsRelLocator,
    retry_every: u32,
) -> bool {
    // SAFETY: caller passes a valid `CRsRelLocator` pointer (or null).
    match unsafe { loc.as_ref() } {
        Some(l) => DRY_POOLS.with(|cell| {
            cell.borrow_mut()
                .should_try_refill((*l).into(), retry_every)
        }),
        None => false,
    }
}

/// Marks a relation's meta pool as dry or wet (`fsm.c`).
///
/// # Safety
/// `loc` must point to a valid `CRsRelLocator`.
pub unsafe extern "C" fn sift_rs_fsm_meta_pool_set_dry(loc: *const CRsRelLocator, dry: bool) {
    // SAFETY: caller passes a valid `CRsRelLocator` pointer (or null).
    if let Some(l) = unsafe { loc.as_ref() } {
        DRY_POOLS.with(|cell| cell.borrow_mut().set_dry((*l).into(), dry));
    }
}

/// Live `AllocTouchTracker` FFI replacing `FsmAllocTouched` in `sweep.c`.
///
/// # Safety
/// `loc` must point to a valid `CRsRelLocator`.
pub unsafe extern "C" fn sift_rs_fsm_alloc_touch_track(loc: *const CRsRelLocator, subid: u32) {
    // SAFETY: caller passes a valid `CRsRelLocator` pointer.
    if let Some(l) = unsafe { loc.as_ref() } {
        ALLOC_TOUCHED.with(|cell| cell.borrow_mut().track((*l).into(), subid));
    }
}

/// Drains all tracked allocators on xact abort/exit and invokes `on_loc` for each (`sweep.c`).
///
/// # Safety
/// `on_loc` must be a valid C callback or null.
pub unsafe extern "C" fn sift_rs_fsm_alloc_touch_drain(
    clear_only: bool,
    on_loc: Option<unsafe extern "C" fn(*const CRsRelLocator)>,
) {
    if clear_only {
        ALLOC_TOUCHED.with(|cell| cell.borrow_mut().clear());
        return;
    }
    let locs = ALLOC_TOUCHED.with(|cell| cell.borrow_mut().drain_all());
    if let Some(cb) = on_loc {
        for loc in locs {
            let c_loc = CRsRelLocator::from(loc);
            // SAFETY: caller provides a valid non-throwing C callback.
            unsafe { cb(&c_loc) };
        }
    }
}

/// Handles subtransaction commit/abort on `AllocTouchTracker` (`sweep.c`).
///
/// # Safety
/// `on_abort` must be a valid C callback or null.
pub unsafe extern "C" fn sift_rs_fsm_alloc_touch_subxact(
    is_abort: bool,
    subid: u32,
    parent_subid: u32,
    on_abort: Option<unsafe extern "C" fn(*const CRsRelLocator)>,
) {
    if is_abort {
        let locs = ALLOC_TOUCHED.with(|cell| cell.borrow_mut().abort_subxact(subid));
        if let Some(cb) = on_abort {
            for loc in locs {
                let c_loc = CRsRelLocator::from(loc);
                // SAFETY: caller provides a valid non-throwing C callback.
                unsafe { cb(&c_loc) };
            }
        }
    } else {
        ALLOC_TOUCHED.with(|cell| cell.borrow_mut().commit_subxact(subid, parent_subid));
    }
}

/// Direct C-ABI export replacing `sift_fsm_chain_memo_forget` (`core/f2/fsm/int.h`).
///
/// # Safety
/// `loc` must be null or point to a valid `CRsRelLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_chain_memo_forget(loc: *const CRsRelLocator) {
    // SAFETY: caller passes null or valid `CRsRelLocator`.
    if let Some(l) = unsafe { loc.as_ref() } {
        SLAB_MEMOS.with(|cell| cell.borrow_mut().forget((*l).into()));
    }
}

/// Looks up cached chain slab owner for `blk` (`slab_owner` in `chain.c`).
/// Returns `true` on cache hit (writing `out_owner` = owner block or `INVALID`), `false` on miss.
///
/// # Safety
/// `loc` and `out_owner` must be valid pointers.
pub unsafe extern "C" fn sift_rs_fsm_chain_memo_find(
    loc: *const CRsRelLocator,
    head: u32,
    stamp: u64,
    blk: u32,
    out_owner: *mut u32,
) -> bool {
    // SAFETY: caller passes valid `loc` and `out_owner`.
    let (Some(l), Some(dst)) = (unsafe { loc.as_ref() }, unsafe { out_owner.as_mut() }) else {
        return false;
    };
    SLAB_MEMOS.with(|cell| {
        let borrow = cell.borrow();
        let Some((addrs, _)) = borrow.lookup((*l).into(), head, stamp) else {
            return false;
        };
        *dst = find_slab_owner_in_addrs(addrs, blk).unwrap_or(BlockNo::INVALID.as_u32());
        true
    })
}

/// Stores refreshed chain slab bounds into `SLAB_MEMOS` (`memo_refresh` in `chain.c`).
///
/// # Safety
/// `loc` is valid; `starts`, `ends`, `owners` hold `n` readable `u32`s.
pub unsafe extern "C" fn sift_rs_fsm_chain_memo_put(
    loc: *const CRsRelLocator,
    head: u32,
    stamp: u64,
    starts: *const u32,
    ends: *const u32,
    owners: *const u32,
    n: u32,
) {
    // SAFETY: caller passes valid locator and parallel arrays of length `n`.
    let (l, s, e, o) = unsafe {
        let Some(l) = loc.as_ref() else {
            return;
        };
        (
            l,
            opt_slice(starts, n as usize),
            opt_slice(ends, n as usize),
            opt_slice(owners, n as usize),
        )
    };
    let len = s.len().min(e.len()).min(o.len());
    let mut addrs = Vec::with_capacity(len);
    for i in 0..len {
        addrs.push(SlabAddress {
            start: s[i],
            end: e[i],
            owner: o[i],
        });
    }
    SLAB_MEMOS.with(|cell| cell.borrow_mut().put((*l).into(), head, stamp, addrs));
}

/// Reads cached `with_free` chain hint (`sift_fsm_slab_pick` in `chain.c`).
///
/// # Safety
/// `loc` must be a valid pointer.
pub unsafe extern "C" fn sift_rs_fsm_chain_memo_with_free(
    loc: *const CRsRelLocator,
    head: u32,
    stamp: u64,
) -> u32 {
    // SAFETY: caller passes a valid `loc`.
    let Some(l) = (unsafe { loc.as_ref() }) else {
        return 0;
    };
    SLAB_MEMOS.with(|cell| {
        cell.borrow()
            .lookup((*l).into(), head, stamp)
            .map_or(0, |(_, wf)| wf)
    })
}

/// Updates cached `with_free` chain hint (`chain_pick` in `chain.c`).
///
/// # Safety
/// `loc` must be a valid pointer.
pub unsafe extern "C" fn sift_rs_fsm_chain_memo_set_free(
    loc: *const CRsRelLocator,
    head: u32,
    stamp: u64,
    blk: u32,
) {
    // SAFETY: caller passes a valid `loc`.
    if let Some(l) = unsafe { loc.as_ref() } {
        SLAB_MEMOS.with(|cell| {
            cell.borrow_mut()
                .set_with_free((*l).into(), head, stamp, blk)
        });
    }
}

/// Live `fence_batch` page validation and epoch stamping (`struct_queue.c`).
///
/// # Safety
/// `page` is writable `BLCKSZ`; `out_n`, `out_old_next`, `err` are writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fsm_stamp_detached_page(
    page: *mut u8,
    blk: u32,
    cls: u16,
    left: i32,
    batch_tail: u32,
    fence: u64,
    is_queue: bool,
    new_queue_next: u32,
    out_n: *mut u32,
    out_old_next: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides a writable `BLCKSZ` page and writable outputs.
        let (buf, n_dst, next_dst) = unsafe {
            let buf = page_mut(page, "sift_rs_fsm_stamp_detached_page")?;
            let (Some(n), Some(nx)) = (out_n.as_mut(), out_old_next.as_mut()) else {
                return Err(SiftError::InvalidParam {
                    msg: "sift_rs_fsm_stamp_detached_page: null output".to_owned(),
                });
            };
            (buf, n, nx)
        };
        let (n, old_next) = stamp_detached_release_page(
            buf,
            blk,
            cls,
            left,
            batch_tail,
            fence,
            is_queue,
            new_queue_next,
        )?;
        *n_dst = n;
        *next_dst = old_next;
        Ok(())
    })
}

/// Live `reclaim_head` post-drain head page update (`struct_queue.c`).
///
/// # Safety
/// `page` is writable `BLCKSZ`; `err` is null or writable.
pub unsafe extern "C" fn sift_rs_fsm_advance_struct_head(
    page: *mut u8,
    drained: u32,
    allow_head: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides a writable `BLCKSZ` page.
        let buf = unsafe { page_mut(page, "sift_rs_fsm_advance_struct_head") }?;
        advance_struct_head_page(buf, drained, allow_head)
    })
}
