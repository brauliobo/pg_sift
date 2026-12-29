use crate::c::CAbiHost;
use crate::guard::opt_slice;
use crate::manifest::fsm::ops::{CRsEmptyVictim, CRsHostMovePlan, CRsSuffixVictim};
use crate::manifest::fsm::tree::{read_list_page_copy, rehome_list_page, root_snapshot_copy};
use crate::manifest::pg_io::CFsmCtx;
use crate::manifest::{
    opt_page_mut, page_mut, page_ref_and_out, req_mut, req_ref, require_rel, write_out_slice,
};
use core::cell::RefCell;
use core::ffi::c_void;
use sift_abi::HostRel;
use sift_f2_fsm::pages::FsmRootPage;
use sift_f2_fsm::slab::SlabDirectory;
use sift_f2_fsm::slab_ops::{
    MetaPoolDryTable, OnlineReclaimNegativeCache, SlabAddress, SlabMemoCache, SparseCursorCache,
    SparseRehomeHost, advance_struct_head_page, apply_empty_victim_on_pages,
    apply_host_move_on_pages, apply_suffix_victim_on_pages, eval_meta_batch_take,
    expand_pool_window, find_slab_owner_in_addrs, patch_plan_prev_after_unlink,
    rehome_sparse_lists, slab_set_in_page, sparse_list_head_from_root, stamp_detached_release_page,
    validate_host_move_target,
};
use sift_f2_fsm::slab_reclaim::{
    EmptySlabVictim, HostMovePlan, SuffixTrimVictim, plan_sparse_repack_floor,
};
use sift_f2_fsm::sweep::{AllocTouchTracker, RelLocator};
use sift_f2_wire::page::BLCKSZ;
use sift_host::{BlockNo, SiftError};
sift_pg_base::pg_backend_local! {
    static SPARSE_CURSORS: RefCell<SparseCursorCache> = const { RefCell::new(SparseCursorCache::new()) };
    static DRY_POOLS: RefCell<MetaPoolDryTable> = const { RefCell::new(MetaPoolDryTable::new()) };
    static ALLOC_TOUCHED: RefCell<AllocTouchTracker> = const { RefCell::new(AllocTouchTracker::new()) };
    static SLAB_MEMOS: RefCell<SlabMemoCache> = const { RefCell::new(SlabMemoCache::new()) };
    static ONLINE_RECLAIM_NEG: RefCell<OnlineReclaimNegativeCache> = const { RefCell::new(OnlineReclaimNegativeCache::new()) };
}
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
pub unsafe fn sift_rs_fsm_apply_empty_victim(
    root_page: *mut u8,
    owner_page: *mut u8,
    prev_page: *mut u8,
    victim: &CRsEmptyVictim,
    hw: u32,
    truncating: bool,
    out: &mut CRsEmptyDropOut,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let root_buf = page_mut(root_page, "sift_rs_fsm_apply_empty_victim")?;
        let owner_buf = opt_page_mut(owner_page, "owner_page")?;
        let prev_buf = opt_page_mut(prev_page, "prev_page")?;
        let v = req_ref(victim, "sift_rs_fsm_apply_empty_victim")?;
        let dst = req_mut(out, "sift_rs_fsm_apply_empty_victim")?;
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
    }
}
pub unsafe fn sift_rs_fsm_apply_suffix_victim(
    root_page: *mut u8,
    owner_page: *mut u8,
    victim: &CRsSuffixVictim,
    hw: u32,
    out: &mut CRsSuffixTrimOut,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (root_buf, owner_buf) = (
            page_mut(root_page, "sift_rs_fsm_apply_suffix_victim")?,
            opt_page_mut(owner_page, "owner_page")?,
        );
        let (v, dst) = (
            req_ref(victim, "sift_rs_fsm_apply_suffix_victim")?,
            req_mut(out, "sift_rs_fsm_apply_suffix_victim")?,
        );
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
    }
}
pub unsafe fn sift_rs_fsm_validate_host_move(
    owner_page: *const u8,
    plan: &CRsHostMovePlan,
    out_valid: &mut bool,
    out_target_idx: &mut u32,
    out_new_blk: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (obuf, v_dst) =
            page_ref_and_out(owner_page, out_valid, "sift_rs_fsm_validate_host_move")?;
        let hp = HostMovePlan::from(req_ref(plan, "sift_rs_fsm_validate_host_move")?);
        let idx_dst = req_mut(out_target_idx, "sift_rs_fsm_validate_host_move")?;
        let blk_dst = req_mut(out_new_blk, "sift_rs_fsm_validate_host_move")?;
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
    }
}

pub unsafe fn sift_rs_fsm_apply_host_move(
    root_page: *mut u8,
    owner_page: *const u8,
    prev_page: *mut u8,
    new_page: *mut u8,
    plan: &CRsHostMovePlan,
    target_idx: u32,
    new_blk: u32,
    out_ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (obuf, ok_dst) = page_ref_and_out(owner_page, out_ok, "sift_rs_fsm_apply_host_move")?;
        let hp = HostMovePlan::from(req_ref(plan, "sift_rs_fsm_apply_host_move")?);
        let rbuf = page_mut(root_page, "root_page")?;
        let pbuf = opt_page_mut(prev_page, "prev_page")?;
        let nbuf = page_mut(new_page, "new_page")?;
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
    }
}
pub(crate) fn sift_rs_fsm_patch_plan_prev(plan: &mut [CRsEmptyVictim], from_idx: u32) {
    let idx = from_idx as usize;
    if idx >= plan.len() {
        return;
    }
    let mut vec: Vec<EmptySlabVictim> = plan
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
    for (dst, src) in plan.iter_mut().zip(vec.iter()) {
        dst.prev_blk = src.prev_blk.as_u32();
    }
}
struct PgSparseHost {
    ctx: *mut c_void,
    rel: *mut HostRel,
    hw: u32,
    prefetched_floor: Option<Option<BlockNo>>,
}
impl SparseRehomeHost for PgSparseHost {
    fn root_lsn(&self) -> Result<u64, SiftError> {
        let mut buf = [0u8; BLCKSZ];
        root_snapshot_copy(self.rel, &mut buf)?;
        Ok(FsmRootPage::decode(&buf)?.page_lsn)
    }
    fn sparse_repack_floor(&self) -> Result<(u32, bool), SiftError> {
        if let Some(floor) = self.prefetched_floor {
            return Ok((
                floor.map_or(BlockNo::INVALID.as_u32(), BlockNo::as_u32),
                false,
            ));
        }
        let rel_h = require_rel(self.rel, "sparse_repack_floor")?;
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
        unsafe { rehome_list_page(&mut *self.ctx.cast::<CFsmCtx>(), cls, prev, blk) }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_fsm_rehome_sparse_lists_with_floor(
    ctx: *mut c_void,
    rel: *mut HostRel,
    loc: *const CRsRelLocator,
    hw: u32,
    max_pages: u32,
    scan_max: u32,
    prefetched_floor: Option<Option<BlockNo>>,
    out_moved: &mut u32,
    out_scanned: &mut bool,
    out_parked: Option<&mut bool>,
) -> Result<(), SiftError> {
    let (l, m_dst, s_dst) = unsafe {
        (
            req_ref(loc, "sift_rs_fsm_rehome_sparse_lists")?,
            req_mut(out_moved, "sift_rs_fsm_rehome_sparse_lists")?,
            req_mut(out_scanned, "sift_rs_fsm_rehome_sparse_lists")?,
        )
    };
    let rel_loc: RelLocator = (*l).into();
    let host = PgSparseHost {
        ctx,
        rel,
        hw,
        prefetched_floor,
    };
    let (moved, scanned, parked) = SPARSE_CURSORS.with(|cell| {
        let mut cursors = cell.borrow_mut();
        let (m, s) = rehome_sparse_lists(&mut cursors, rel_loc, &host, max_pages, scan_max)?;
        let p = cursors.get_mut(rel_loc).parked;
        Ok::<_, SiftError>((m, s, p))
    })?;
    *m_dst = moved;
    *s_dst = scanned;
    if let Some(p_dst) = out_parked {
        *p_dst = parked;
    }
    Ok(())
}

pub(crate) fn with_online_reclaim_neg<R>(f: impl FnOnce(&OnlineReclaimNegativeCache) -> R) -> R {
    ONLINE_RECLAIM_NEG.with(|cell| f(&cell.borrow()))
}

pub(crate) unsafe fn sift_rs_fsm_online_reclaim_neg_record(
    loc: *const CRsRelLocator,
    root_lsn: u64,
    hw: u32,
) {
    if let Some(l) = unsafe { loc.as_ref() } {
        ONLINE_RECLAIM_NEG.with(|cell| cell.borrow_mut().record_clean((*l).into(), root_lsn, hw));
    }
}
pub unsafe fn sift_rs_fsm_eval_meta_batch_take(
    root_page: *const u8,
    pool_lost: bool,
    names_all_extents: bool,
    pool_span: u32,
    out_limit: &mut i32,
) -> Result<(), sift_host::SiftError> {
    let (buf, dst) =
        unsafe { page_ref_and_out(root_page, out_limit, "sift_rs_fsm_eval_meta_batch_take") }?;
    *dst = eval_meta_batch_take(buf, pool_lost, names_all_extents, pool_span)?;
    Ok(())
}
pub unsafe fn sift_rs_fsm_expand_pool_window(
    lo: u32,
    mask: u32,
    pool_span: u32,
    out: *mut u32,
    out_cap: u32,
    out_n: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let blks = expand_pool_window(lo, mask, pool_span);
    unsafe { write_out_slice(&blks, out, out_cap as usize, out_n, "expand_pool_window") }
}
pub unsafe fn sift_rs_fsm_slab_set_in_page(
    root_page: *mut u8,
    owner_chain_page: *mut u8,
    owner_blk: u32,
    blk: u32,
    free: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rbuf = page_mut(root_page, "sift_rs_fsm_slab_set_in_page")?;
        let cbuf = if owner_chain_page.is_null() {
            None
        } else {
            Some(page_mut(owner_chain_page, "owner_chain_page")?)
        };
        slab_set_in_page(rbuf, cbuf, BlockNo::new(owner_blk), BlockNo::new(blk), free)
    }
}
pub unsafe fn sift_rs_fsm_meta_pool_forget(loc: *const CRsRelLocator) {
    if let Some(l) = unsafe { loc.as_ref() } {
        DRY_POOLS.with(|cell| cell.borrow_mut().forget((*l).into()));
    }
}
pub unsafe fn sift_rs_fsm_meta_pool_should_refill(
    loc: *const CRsRelLocator,
    retry_every: u32,
) -> bool {
    match unsafe { loc.as_ref() } {
        Some(l) => DRY_POOLS.with(|cell| {
            cell.borrow_mut()
                .should_try_refill((*l).into(), retry_every)
        }),
        None => false,
    }
}
pub unsafe fn sift_rs_fsm_meta_pool_set_dry(loc: *const CRsRelLocator, dry: bool) {
    if let Some(l) = unsafe { loc.as_ref() } {
        DRY_POOLS.with(|cell| cell.borrow_mut().set_dry((*l).into(), dry));
    }
}
pub unsafe fn sift_rs_fsm_alloc_touch_track(loc: *const CRsRelLocator, subid: u32) {
    if let Some(l) = unsafe { loc.as_ref() } {
        ALLOC_TOUCHED.with(|cell| cell.borrow_mut().track((*l).into(), subid));
    }
}
pub unsafe fn sift_rs_fsm_alloc_touch_drain(
    clear_only: bool,
    on_loc: Option<unsafe fn(*const CRsRelLocator)>,
) {
    if clear_only {
        ALLOC_TOUCHED.with(|cell| cell.borrow_mut().clear());
        return;
    }
    let locs = ALLOC_TOUCHED.with(|cell| cell.borrow_mut().drain_all());
    if let Some(cb) = on_loc {
        for loc in locs {
            let c_loc = CRsRelLocator::from(loc);
            unsafe { cb(&c_loc) };
        }
    }
}
pub unsafe fn sift_rs_fsm_alloc_touch_subxact(
    is_abort: bool,
    subid: u32,
    parent_subid: u32,
    on_abort: Option<unsafe fn(*const CRsRelLocator)>,
) {
    if is_abort {
        let locs = ALLOC_TOUCHED.with(|cell| cell.borrow_mut().abort_subxact(subid));
        if let Some(cb) = on_abort {
            for loc in locs {
                let c_loc = CRsRelLocator::from(loc);
                unsafe { cb(&c_loc) };
            }
        }
    } else {
        ALLOC_TOUCHED.with(|cell| cell.borrow_mut().commit_subxact(subid, parent_subid));
    }
}
pub(crate) unsafe fn sift_fsm_chain_memo_forget(loc: *const CRsRelLocator) {
    if let Some(l) = unsafe { loc.as_ref() } {
        let rel_loc: RelLocator = (*l).into();
        SLAB_MEMOS.with(|cell| cell.borrow_mut().forget(rel_loc));
        ONLINE_RECLAIM_NEG.with(|cell| cell.borrow_mut().forget(rel_loc));
    }
}
pub unsafe fn sift_rs_fsm_chain_memo_find(
    loc: *const CRsRelLocator,
    head: u32,
    stamp: u64,
    blk: u32,
    out_owner: *mut u32,
) -> bool {
    unsafe {
        let (Some(l), Some(dst)) = (loc.as_ref(), out_owner.as_mut()) else {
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
}
pub unsafe fn sift_rs_fsm_chain_memo_put(
    loc: *const CRsRelLocator,
    head: u32,
    stamp: u64,
    starts: &[u32],
    ends: *const u32,
    owners: *const u32,
    n: u32,
) {
    let (l, s, e, o) = unsafe {
        let Some(l) = loc.as_ref() else {
            return;
        };
        (
            l,
            starts,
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
pub unsafe fn sift_rs_fsm_chain_memo_with_free(
    loc: *const CRsRelLocator,
    head: u32,
    stamp: u64,
) -> u32 {
    let Some(l) = (unsafe { loc.as_ref() }) else {
        return 0;
    };
    SLAB_MEMOS.with(|cell| {
        cell.borrow()
            .lookup((*l).into(), head, stamp)
            .map_or(0, |(_, wf)| wf)
    })
}
pub unsafe fn sift_rs_fsm_chain_memo_set_free(
    loc: *const CRsRelLocator,
    head: u32,
    stamp: u64,
    blk: u32,
) {
    if let Some(l) = unsafe { loc.as_ref() } {
        SLAB_MEMOS.with(|cell| {
            cell.borrow_mut()
                .set_with_free((*l).into(), head, stamp, blk)
        });
    }
}

pub unsafe fn sift_rs_fsm_stamp_detached_page(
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
) -> Result<(), sift_host::SiftError> {
    let (buf, n_dst, next_dst) = unsafe {
        let buf = page_mut(page, "sift_rs_fsm_stamp_detached_page")?;
        let (Some(n), Some(nx)) = (out_n.as_mut(), out_old_next.as_mut()) else {
            return Err(SiftError::invalid(
                "sift_rs_fsm_stamp_detached_page: null output",
            ));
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
}
pub unsafe fn sift_rs_fsm_advance_struct_head(
    page: *mut u8,
    drained: u32,
    allow_head: bool,
) -> Result<(), sift_host::SiftError> {
    let buf = unsafe { page_mut(page, "sift_rs_fsm_advance_struct_head") }?;
    advance_struct_head_page(buf, drained, allow_head)
}
