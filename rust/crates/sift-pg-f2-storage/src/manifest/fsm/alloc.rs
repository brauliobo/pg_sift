use crate::c::CAbiHost;
use crate::guard::opt_slice_mut;
use crate::manifest::fsm::rt::{
    fsm_h_ctx_info_rs, fsm_h_op_rs, fsm_h_set_flag_rs, read_root_inner,
};
use crate::manifest::pg_io::BUFFER_LOCK_SHARE;
use crate::manifest::{CSiftExtent, opt_page_mut, page_mut, require_rel};
use core::ffi::c_void;
use sift_abi::HostRel;
use sift_f2_fsm::alloc::{
    BestClassInfo, FsmAllocHost, MetaGrowHost, alloc_below_flow, alloc_locked_flow,
    alloc_meta_page_flow, alloc_reused_locked_flow, alloc_stream_flow, check_release_owner_via,
    check_stream_capacity, grow_meta_flow, pick_free_slab_owner, plan_spill_root_slab_on_pages,
    push_free_run_loop, read_find_below_via, read_lowest_class_via, read_meta_flags_via,
    read_queue_release_room_via, read_reuse_class_via, read_struct_release_room_via,
    slab_flip_and_update_dir_bits,
};
use sift_f2_wire::page::BLCKSZ;
use sift_host::{BlockNo, Host, RelHandle, SiftError};
fn with_shared_root<T>(
    rel: *mut HostRel,
    f: impl FnOnce(RelHandle, &[u8; BLCKSZ]) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let rel_h = require_rel(rel, "with_shared_root")?;
    // Hold Block 1 SHARE while reading head/tail list pages so concurrent
    // shared-block-0 allocators cannot unlink or recycle a list page mid-read.
    let root_buf = read_root_inner(rel, BUFFER_LOCK_SHARE)?;
    let root_page = unsafe { &*root_buf.page.cast::<[u8; BLCKSZ]>() };
    f(rel_h, root_page)
}
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(i32)]
enum FsmAllocOp {
    CtxExclusive = 1,
    ReclaimBatch = 2,
    ReclaimLocked = 3,
    RecycleEmpty = 4,
    CoalesceLists = 5,
    PopClass = 6,
    PushRunStep = 7,
    ExtendHw = 8,
    GrowMeta = 9,
    ReclaimStruct = 10,
    DrainPool = 13,
    MetaTake = 14,
    ClaimSlab = 15,
}
use crate::f2::manifest::fm::sift_r3_fsm_testing_assert_enabled;
struct PgFsmHost {
    ctx: *mut c_void,
}
impl PgFsmHost {
    fn info(&self) -> (RelHandle, u32) {
        let (rel, mask) = unsafe { fsm_h_ctx_info_rs(self.ctx.cast()) };
        (RelHandle::from_raw(rel), mask)
    }
    fn op(&self, op: i32, a0: u64, a1: u64) -> Result<(u64, u64), SiftError> {
        unsafe { fsm_h_op_rs(self.ctx.cast(), op, a0, a1) }
    }
}
impl FsmAllocHost for PgFsmHost {
    fn check_interrupts(&self) -> Result<(), SiftError> {
        if CAbiHost.interrupt_pending() {
            CAbiHost.check_interrupts_slow()?;
        }
        Ok(())
    }
    fn is_shared(&self) -> bool {
        (self.info().1 & 1) != 0
    }
    fn in_reclaim(&self) -> bool {
        (self.info().1 & 2) != 0
    }
    fn keep_empty(&self) -> bool {
        (self.info().1 & 4) != 0
    }
    fn recycled_empty(&self) -> bool {
        (self.info().1 & 8) != 0
    }
    fn set_recycled_empty(&self, v: bool) {
        unsafe { fsm_h_set_flag_rs(self.ctx.cast(), 0, v) };
    }
    fn ctx_exclusive(&self) -> Result<(), SiftError> {
        self.op(FsmAllocOp::CtxExclusive as i32, 0, 0)?;
        Ok(())
    }
    fn lowest_class(&self, cls: i32) -> Result<BestClassInfo, SiftError> {
        let (rel, mask) = self.info();
        with_shared_root(rel.as_raw(), |rel_h, root_buf| {
            read_lowest_class_via(
                &CAbiHost,
                rel_h,
                root_buf,
                cls.max(0) as usize,
                (mask & 64) != 0,
            )
        })
    }
    fn reuse_class(
        &self,
        nblocks: u64,
        minimum: u32,
        cls: i32,
    ) -> Result<Option<(i32, i32)>, SiftError> {
        let (rel, mask) = self.info();
        with_shared_root(rel.as_raw(), |rel_h, root_buf| {
            read_reuse_class_via(
                &CAbiHost,
                rel_h,
                root_buf,
                nblocks,
                minimum,
                cls.max(0) as usize,
                (mask & 64) != 0,
            )
        })
    }
    fn find_below(
        &self,
        npages: u64,
        max_blk: u32,
        one_run: bool,
        last: bool,
    ) -> Result<Option<(u32, i32)>, SiftError> {
        let (rel, _) = self.info();
        with_shared_root(rel.as_raw(), |rel_h, root_buf| {
            read_find_below_via(&CAbiHost, rel_h, root_buf, npages, max_blk, one_run, last)
        })
    }
    fn reclaim_batch(&self) -> Result<(), SiftError> {
        self.op(FsmAllocOp::ReclaimBatch as i32, 0, 0)?;
        Ok(())
    }
    fn reclaim_locked(&self) -> Result<(), SiftError> {
        self.op(FsmAllocOp::ReclaimLocked as i32, 0, 0)?;
        Ok(())
    }
    fn recycle_empty_slabs(&self, limit: u32) -> Result<u32, SiftError> {
        Ok(self
            .op(FsmAllocOp::RecycleEmpty as i32, u64::from(limit), 0)?
            .0 as u32)
    }
    fn coalesce_lists(&self, target: i32) -> Result<bool, SiftError> {
        Ok(self
            .op(FsmAllocOp::CoalesceLists as i32, target as u64, 0)?
            .0
            != 0)
    }
    fn pop_class(&self, cls: i32) -> Result<Option<u32>, SiftError> {
        let (ok, start) = self.op(FsmAllocOp::PopClass as i32, cls as u64, 0)?;
        Ok((ok != 0).then_some(start as u32))
    }
    fn push_free_run_step(&self, start: u32, n: u32) -> Result<u32, SiftError> {
        Ok(self
            .op(
                FsmAllocOp::PushRunStep as i32,
                u64::from(start),
                u64::from(n),
            )?
            .0 as u32)
    }
    fn extend_high_water(&self, n: u32) -> Result<u32, SiftError> {
        Ok(self.op(FsmAllocOp::ExtendHw as i32, u64::from(n), 0)?.0 as u32)
    }
    fn below_reserve(&self) -> Result<bool, SiftError> {
        let (rel, _) = self.info();
        Ok(read_meta_flags_via(&CAbiHost, rel)?.1)
    }
    fn grow_meta(&self) -> Result<(), SiftError> {
        self.op(FsmAllocOp::GrowMeta as i32, 0, 0)?;
        Ok(())
    }
}
impl MetaGrowHost for PgFsmHost {
    fn check_interrupts(&self) -> Result<(), SiftError> {
        <Self as FsmAllocHost>::check_interrupts(self)
    }
    fn is_in_reclaim(&self) -> bool {
        (self.info().1 & 2) != 0
    }
    fn set_in_reclaim(&self, v: bool) {
        unsafe { fsm_h_set_flag_rs(self.ctx.cast(), 1, v) };
    }
    fn keep_empty(&self) -> bool {
        (self.info().1 & 4) != 0
    }
    fn meta_move_active(&self) -> bool {
        (self.info().1 & 16) != 0
    }
    fn ctx_exclusive(&self) -> Result<(), SiftError> {
        self.op(FsmAllocOp::CtxExclusive as i32, 0, 0)?;
        Ok(())
    }
    fn meta_take(&self) -> Result<u32, SiftError> {
        Ok(self.op(FsmAllocOp::MetaTake as i32, 0, 0)?.0 as u32)
    }
    fn reclaim_struct_batch(&self, max_pages: u32) -> Result<u64, SiftError> {
        Ok(self
            .op(FsmAllocOp::ReclaimStruct as i32, u64::from(max_pages), 0)?
            .0)
    }
    fn recycle_empty_slabs(&self, limit: u32) -> Result<u32, SiftError> {
        Ok(self
            .op(FsmAllocOp::RecycleEmpty as i32, u64::from(limit), 0)?
            .0 as u32)
    }
    fn below_reserve(&self) -> Result<bool, SiftError> {
        let (rel, _) = self.info();
        Ok(read_meta_flags_via(&CAbiHost, rel)?.1)
    }
    fn below_grow_reserve(&self) -> Result<bool, SiftError> {
        let (rel, _) = self.info();
        Ok(read_meta_flags_via(&CAbiHost, rel)?.2)
    }
    fn has_queued(&self) -> Result<bool, SiftError> {
        let (rel, _) = self.info();
        Ok(read_meta_flags_via(&CAbiHost, rel)?.3)
    }
    fn reclaim_batch(&self) -> Result<(), SiftError> {
        self.op(FsmAllocOp::ReclaimBatch as i32, 0, 0)?;
        Ok(())
    }
    fn drain_lease_pool_to_slabs(&self) -> Result<(), SiftError> {
        self.op(FsmAllocOp::DrainPool as i32, 0, 0)?;
        Ok(())
    }
    fn claim_slab(&self) -> Result<(), SiftError> {
        self.op(FsmAllocOp::ClaimSlab as i32, 0, 0)?;
        Ok(())
    }
}
pub unsafe fn sift_rs_fsm_push_free_run(
    ctx: *mut c_void,
    start: u32,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    push_free_run_loop(&PgFsmHost { ctx }, start, n)
}
pub unsafe fn sift_rs_fsm_alloc_locked(
    ctx: *mut c_void,
    nblocks: u32,
) -> Result<CSiftExtent, sift_host::SiftError> {
    let ext = alloc_locked_flow(&PgFsmHost { ctx }, nblocks)?;
    Ok(CSiftExtent {
        start: ext.start.as_u32(),
        nblocks: ext.nblocks,
    })
}
pub unsafe fn sift_rs_fsm_alloc_reused_locked(
    ctx: *mut c_void,
    want_blocks: u32,
) -> Result<Option<CSiftExtent>, sift_host::SiftError> {
    Ok(alloc_reused_locked_flow(&PgFsmHost { ctx }, want_blocks)?.map(|ext| CSiftExtent {
        start: ext.start.as_u32(),
        nblocks: ext.nblocks,
    }))
}
pub unsafe fn sift_rs_fsm_alloc_below_locked(
    ctx: *mut c_void,
    npages: u64,
    max_blk: u32,
    one_run: bool,
    dst: &mut [CSiftExtent],
) -> Result<i32, sift_host::SiftError> {
    let exts = alloc_below_flow(&PgFsmHost { ctx }, npages, max_blk, one_run, dst.len())?;
    for (slot, e) in dst.iter_mut().zip(exts.iter()) {
        *slot = CSiftExtent {
            start: e.start.as_u32(),
            nblocks: e.nblocks,
        };
    }
    Ok(exts.len() as i32)
}
pub unsafe fn sift_rs_fsm_alloc_stream_locked(
    ctx: *mut c_void,
    nblocks: u64,
    chunk: u32,
    dst: &mut [CSiftExtent],
    next_idx: &mut i32,
) -> Result<(), sift_host::SiftError> {
    let max = dst.len() as i32;
    let rem = max.saturating_sub(*next_idx);
    check_stream_capacity(nblocks, chunk, rem, max)?;
    alloc_stream_flow(
        &PgFsmHost { ctx },
        nblocks,
        chunk,
        rem.max(0) as usize,
        |ext| {
            let pos = *next_idx as usize;
            if pos < dst.len() {
                dst[pos] = CSiftExtent {
                    start: ext.start.as_u32(),
                    nblocks: ext.nblocks,
                };
                *next_idx += 1;
            }
        },
    )
}
pub unsafe fn sift_rs_fsm_grow_meta(ctx: *mut c_void) -> Result<(), sift_host::SiftError> {
    grow_meta_flow(&PgFsmHost { ctx })
}
pub unsafe fn sift_rs_fsm_alloc_meta_page(
    ctx: *mut c_void,
) -> Result<(u32, bool), sift_host::SiftError> {
    alloc_meta_page_flow(&PgFsmHost { ctx })
}
pub unsafe fn sift_rs_fsm_meta_has_spare(rel: *mut HostRel) -> Result<bool, sift_host::SiftError> {
    let rel_h = require_rel(rel, "sift_rs_fsm_meta_has_spare")?;
    Ok(read_meta_flags_via(&CAbiHost, rel_h)?.0)
}
pub unsafe fn sift_rs_fsm_release_room(
    rel: *mut HostRel,
    n: i32,
) -> Result<bool, sift_host::SiftError> {
    Ok(n >= 0
        && with_shared_root(rel, |rel_h, root_buf| {
            read_queue_release_room_via(&CAbiHost, rel_h, root_buf, n as usize)
        })?)
}
pub unsafe fn sift_rs_fsm_struct_release_room(
    rel: *mut HostRel,
    n: i32,
    check_pressure: bool,
) -> Result<bool, sift_host::SiftError> {
    Ok(n >= 0
        && with_shared_root(rel, |rel_h, root_buf| {
            read_struct_release_room_via(&CAbiHost, rel_h, root_buf, n as usize, check_pressure)
        })?)
}
pub unsafe fn sift_rs_fsm_spill_root_slab(
    root_page: *mut u8,
    existing_chain_page: *mut u8,
    existing_chain_blk: u32,
    new_chain_page: *mut u8,
    capacity: u32,
) -> Result<(i32, u32), sift_host::SiftError> {
    let (rbuf, cbuf, nbuf) = unsafe {
        (
            page_mut(root_page, "root_page")?,
            opt_page_mut(existing_chain_page, "existing_chain_page")?,
            page_mut(new_chain_page, "new_chain_page")?,
        )
    };
    Ok(
        match plan_spill_root_slab_on_pages(
            rbuf,
            cbuf,
            existing_chain_blk,
            nbuf,
            capacity as usize,
        )? {
            None => (0, 0),
            Some((0, _)) => (1, 0),
            Some((1, _)) => (2, 0),
            Some((_, blk)) => (3, blk),
        },
    )
}

pub unsafe fn sift_rs_fsm_slab_flip_and_update(
    slab: *mut sift_f2_fsm::wire::SiftFsmSlab,
    blk: u32,
    free: bool,
    chain_host: bool,
    k: i32,
    has_free_bits: *mut u64,
    has_partial_bits: *mut u64,
    words: u32,
    lowest_free: *mut i32,
    lowest_partial: *mut i32,
) -> Result<(), sift_host::SiftError> {
    let (s, lf, lp, hf, hp) = unsafe {
        let (Some(s), Some(lf), Some(lp)) =
            (slab.as_mut(), lowest_free.as_mut(), lowest_partial.as_mut())
        else {
            return Err(SiftError::invalid(
                "sift_rs_fsm_slab_flip_and_update: null pointer",
            ));
        };
        (
            s,
            lf,
            lp,
            opt_slice_mut(has_free_bits, words as usize),
            opt_slice_mut(has_partial_bits, words as usize),
        )
    };
    slab_flip_and_update_dir_bits(
        s,
        BlockNo::new(blk),
        free,
        chain_host,
        k.max(0) as usize,
        hf,
        hp,
        lf,
        lp,
    )
}

pub unsafe fn sift_rs_fsm_slab_pick(
    root_page: *const u8,
    prefer_partial: bool,
    skip_hint: u32,
    mut read_chain: impl FnMut(u32) -> Result<[u8; BLCKSZ], SiftError>,
) -> Result<Option<(u32, i32, u32)>, SiftError> {
    let rbuf = unsafe { crate::manifest::page_ref(root_page, "sift_rs_fsm_slab_pick")? };
    Ok(
        pick_free_slab_owner(rbuf, prefer_partial, skip_hint, |blk| read_chain(blk))?
            .map(|(owner, idx, hint)| (owner, idx as i32, hint)),
    )
}
pub unsafe fn sift_rs_fsm_check_release_owner(
    rel: *mut HostRel,
    single_blocks: bool,
    blocks: *const u32,
    extents: *const CSiftExtent,
    count: i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if count <= 0 {
            return Ok(());
        }
        let rel_h = require_rel(rel, "sift_rs_fsm_check_release_owner")?;
        let n = count as usize;
        let check_unheld = sift_r3_fsm_testing_assert_enabled();
        if single_blocks {
            let bs = crate::guard::opt_slice(blocks, n);
            check_release_owner_via(&CAbiHost, rel_h, true, bs, &[], check_unheld)
        } else {
            let es: Vec<(u32, u32)> = crate::guard::opt_slice(extents, n)
                .iter()
                .map(|e| (e.start, e.nblocks))
                .collect();
            check_release_owner_via(&CAbiHost, rel_h, false, &[], &es, check_unheld)
        }
    }
}
