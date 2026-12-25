//! Thin C-ABI FFI shims backed by `#![forbid(unsafe_code)]` `sift_f2_fsm::alloc_ops`
//! over `CAbiHost` for `src/core/f2/fsm/{fsm.c,slab.c,reclaim.c,struct_queue.c,chain.c}`.

use core::ffi::c_void;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_fsm::alloc_ops::{
    BestClassInfo, FsmAllocHost, MetaGrowHost, alloc_below_flow, alloc_locked_flow,
    alloc_meta_page_flow, alloc_reused_locked_flow, alloc_stream_flow, check_release_owner_via,
    check_stream_capacity, grow_meta_flow, pick_free_slab_owner, plan_spill_root_slab_on_pages,
    push_free_run_loop, read_find_below_via, read_lowest_class_via, read_meta_flags_via,
    read_queue_release_room_via, read_reuse_class_via, read_struct_release_room_via,
    slab_flip_and_update_dir_bits,
};
use sift_host::{BlockNo, Host, RelHandle, SiftError};

use crate::c_host::CAbiHost;
use crate::ffi_guard;
use crate::guard::{host_try, opt_slice_mut};

use super::fsm_rt_core::{fsm_h_ctx_info_rs, fsm_h_op_rs, fsm_h_set_flag_rs};
use super::{CSiftExtent, opt_page_mut, page_mut, req_mut, require_rel};

const OP_CTX_EXCLUSIVE: i32 = 1;
const OP_RECLAIM_BATCH: i32 = 2;
const OP_RECLAIM_LOCKED: i32 = 3;
const OP_RECYCLE_EMPTY: i32 = 4;
const OP_COALESCE_LISTS: i32 = 5;
const OP_POP_CLASS: i32 = 6;
const OP_PUSH_RUN_STEP: i32 = 7;
const OP_EXTEND_HW: i32 = 8;
const OP_GROW_META: i32 = 9;
const OP_RECLAIM_STRUCT: i32 = 10;
const OP_DRAIN_POOL: i32 = 13;
const OP_META_TAKE: i32 = 14;
const OP_CLAIM_SLAB: i32 = 15;

use crate::r3_f2_fm_ffi::fm_leaf::sift_r3_fsm_testing_assert_enabled;

struct PgFsmHost {
    ctx: *mut c_void,
}

impl PgFsmHost {
    fn info(&self) -> (RelHandle, u32) {
        // SAFETY: `ctx` is a valid `FsmCtx *`.
        let (rel, mask) = unsafe { fsm_h_ctx_info_rs(self.ctx) };
        (RelHandle::from_raw(rel), mask)
    }

    fn op(&self, op: i32, a0: u64, a1: u64) -> Result<(u64, u64), SiftError> {
        // SAFETY: `ctx` is a valid `FsmCtx *`.
        unsafe { fsm_h_op_rs(self.ctx, op, a0, a1) }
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
        // SAFETY: `ctx` is a valid `FsmCtx *`.
        unsafe { fsm_h_set_flag_rs(self.ctx, 0, v) };
    }

    fn ctx_exclusive(&self) -> Result<(), SiftError> {
        self.op(OP_CTX_EXCLUSIVE, 0, 0)?;
        Ok(())
    }

    fn lowest_class(&self, cls: i32) -> Result<BestClassInfo, SiftError> {
        let (rel, mask) = self.info();
        read_lowest_class_via(&CAbiHost, rel, cls.max(0) as usize, (mask & 64) != 0)
    }

    fn reuse_class(
        &self,
        nblocks: u64,
        minimum: u32,
        cls: i32,
    ) -> Result<Option<(i32, i32)>, SiftError> {
        let (rel, mask) = self.info();
        read_reuse_class_via(
            &CAbiHost,
            rel,
            nblocks,
            minimum,
            cls.max(0) as usize,
            (mask & 64) != 0,
        )
    }

    fn find_below(
        &self,
        npages: u64,
        max_blk: u32,
        one_run: bool,
        last: bool,
    ) -> Result<Option<(u32, i32)>, SiftError> {
        let (rel, _) = self.info();
        read_find_below_via(&CAbiHost, rel, npages, max_blk, one_run, last)
    }

    fn reclaim_batch(&self) -> Result<(), SiftError> {
        self.op(OP_RECLAIM_BATCH, 0, 0)?;
        Ok(())
    }

    fn reclaim_locked(&self) -> Result<(), SiftError> {
        self.op(OP_RECLAIM_LOCKED, 0, 0)?;
        Ok(())
    }

    fn recycle_empty_slabs(&self, limit: u32) -> Result<u32, SiftError> {
        Ok(self.op(OP_RECYCLE_EMPTY, u64::from(limit), 0)?.0 as u32)
    }

    fn coalesce_lists(&self, target: i32) -> Result<bool, SiftError> {
        Ok(self.op(OP_COALESCE_LISTS, target as u64, 0)?.0 != 0)
    }

    fn pop_class(&self, cls: i32) -> Result<Option<u32>, SiftError> {
        let (ok, start) = self.op(OP_POP_CLASS, cls as u64, 0)?;
        Ok((ok != 0).then_some(start as u32))
    }

    fn push_free_run_step(&self, start: u32, n: u32) -> Result<u32, SiftError> {
        Ok(self.op(OP_PUSH_RUN_STEP, u64::from(start), u64::from(n))?.0 as u32)
    }

    fn extend_high_water(&self, n: u32) -> Result<u32, SiftError> {
        Ok(self.op(OP_EXTEND_HW, u64::from(n), 0)?.0 as u32)
    }

    fn below_reserve(&self) -> Result<bool, SiftError> {
        let (rel, _) = self.info();
        Ok(read_meta_flags_via(&CAbiHost, rel)?.1)
    }

    fn grow_meta(&self) -> Result<(), SiftError> {
        self.op(OP_GROW_META, 0, 0)?;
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
        // SAFETY: `ctx` is a valid `FsmCtx *`.
        unsafe { fsm_h_set_flag_rs(self.ctx, 1, v) };
    }

    fn keep_empty(&self) -> bool {
        (self.info().1 & 4) != 0
    }

    fn meta_move_active(&self) -> bool {
        (self.info().1 & 16) != 0
    }

    fn ctx_exclusive(&self) -> Result<(), SiftError> {
        self.op(OP_CTX_EXCLUSIVE, 0, 0)?;
        Ok(())
    }

    fn meta_take(&self) -> Result<u32, SiftError> {
        Ok(self.op(OP_META_TAKE, 0, 0)?.0 as u32)
    }

    fn reclaim_struct_batch(&self, max_pages: u32) -> Result<u64, SiftError> {
        Ok(self.op(OP_RECLAIM_STRUCT, u64::from(max_pages), 0)?.0)
    }

    fn recycle_empty_slabs(&self, limit: u32) -> Result<u32, SiftError> {
        Ok(self.op(OP_RECYCLE_EMPTY, u64::from(limit), 0)?.0 as u32)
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
        self.op(OP_RECLAIM_BATCH, 0, 0)?;
        Ok(())
    }

    fn drain_lease_pool_to_slabs(&self) -> Result<(), SiftError> {
        self.op(OP_DRAIN_POOL, 0, 0)?;
        Ok(())
    }

    fn claim_slab(&self) -> Result<(), SiftError> {
        self.op(OP_CLAIM_SLAB, 0, 0)?;
        Ok(())
    }
}

/// Live `sift_fsm_push_free_run` (`fsm.c`).
///
/// # Safety
/// `ctx` is a valid `FsmCtx *`; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_push_free_run(
    ctx: *mut c_void,
    start: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, { push_free_run_loop(&PgFsmHost { ctx }, start, n) })
}

/// Live `alloc_locked` (`fsm.c`).
///
/// # Safety
/// `ctx` valid; `out` and `err` writable.
pub unsafe extern "C" fn sift_rs_fsm_alloc_locked(
    ctx: *mut c_void,
    nblocks: u32,
    out: *mut CSiftExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes a valid writable `out`.
        let Some(dst) = (unsafe { out.as_mut() }) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_alloc_locked: null out".to_owned(),
            });
        };
        let ext = alloc_locked_flow(&PgFsmHost { ctx }, nblocks)?;
        *dst = CSiftExtent {
            start: ext.start.as_u32(),
            nblocks: ext.nblocks,
        };
        Ok(())
    })
}

/// Live `sift_fsm_alloc_reused_locked` (`fsm.c`).
///
/// # Safety
/// `ctx`, `out_found`, `out`, `err` valid.
pub unsafe extern "C" fn sift_rs_fsm_alloc_reused_locked(
    ctx: *mut c_void,
    want_blocks: u32,
    out_found: *mut bool,
    out: *mut CSiftExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid writable output pointers.
        let (Some(f_dst), Some(e_dst)) = (unsafe { out_found.as_mut() }, unsafe { out.as_mut() })
        else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_alloc_reused_locked: null out".to_owned(),
            });
        };
        match alloc_reused_locked_flow(&PgFsmHost { ctx }, want_blocks)? {
            Some(ext) => {
                *f_dst = true;
                *e_dst = CSiftExtent {
                    start: ext.start.as_u32(),
                    nblocks: ext.nblocks,
                };
            }
            None => *f_dst = false,
        }
        Ok(())
    })
}

/// Live `alloc_below_cb` (`fsm.c`).
///
/// # Safety
/// `ctx` valid; `out` holds `max` writable `CSiftExtent`s; `out_n` and `err` writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fsm_alloc_below_locked(
    ctx: *mut c_void,
    npages: u64,
    max_blk: u32,
    one_run: bool,
    out: *mut CSiftExtent,
    max: i32,
    out_n: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid `out[0..max]` and `out_n`.
        let Some(n_dst) = (unsafe { out_n.as_mut() }) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_alloc_below_locked: null out_n".to_owned(),
            });
        };
        let exts = alloc_below_flow(
            &PgFsmHost { ctx },
            npages,
            max_blk,
            one_run,
            max.max(0) as usize,
        )?;
        // SAFETY: caller passes valid writable `out[0..max]`.
        let dst = unsafe { opt_slice_mut(out, max.max(0) as usize) };
        for (slot, e) in dst.iter_mut().zip(exts.iter()) {
            *slot = CSiftExtent {
                start: e.start.as_u32(),
                nblocks: e.nblocks,
            };
        }
        *n_dst = exts.len() as i32;
        Ok(())
    })
}

/// Live `alloc_stream_cb` (`fsm.c`).
///
/// # Safety
/// `ctx` valid; `out` holds `max` writable `CSiftExtent`s; `next_idx` and `err` writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fsm_alloc_stream_locked(
    ctx: *mut c_void,
    nblocks: u64,
    chunk: u32,
    out: *mut CSiftExtent,
    max: i32,
    next_idx: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid `out[0..max]` and `next_idx`.
        let Some(idx_ref) = (unsafe { next_idx.as_mut() }) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_alloc_stream_locked: null next_idx".to_owned(),
            });
        };
        let rem = max.saturating_sub(*idx_ref);
        check_stream_capacity(nblocks, chunk, rem, max)?;
        // SAFETY: caller passes valid writable `out[0..max]`.
        let dst = unsafe { opt_slice_mut(out, max.max(0) as usize) };
        alloc_stream_flow(
            &PgFsmHost { ctx },
            nblocks,
            chunk,
            rem.max(0) as usize,
            |ext| {
                let pos = *idx_ref as usize;
                if pos < dst.len() {
                    dst[pos] = CSiftExtent {
                        start: ext.start.as_u32(),
                        nblocks: ext.nblocks,
                    };
                    *idx_ref += 1;
                }
            },
        )
    })
}

/// Live `sift_fsm_grow_meta` (`slab.c`).
///
/// # Safety
/// `ctx` is a valid `FsmCtx *`; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_grow_meta(
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, { grow_meta_flow(&PgFsmHost { ctx }) })
}

/// Live `sift_fsm_alloc_meta_page_try` body (`slab.c`).
///
/// # Safety
/// `ctx`, `out_blk`, `out_grew`, `err` valid.
pub unsafe extern "C" fn sift_rs_fsm_alloc_meta_page(
    ctx: *mut c_void,
    out_blk: *mut u32,
    out_grew: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid writable output pointers.
        let (Some(b_dst), Some(g_dst)) =
            (unsafe { out_blk.as_mut() }, unsafe { out_grew.as_mut() })
        else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_alloc_meta_page: null output".to_owned(),
            });
        };
        let (blk, grew) = alloc_meta_page_flow(&PgFsmHost { ctx })?;
        *b_dst = blk;
        *g_dst = grew;
        Ok(())
    })
}

/// Live `sift_fsm_meta_has_spare` over `CAbiHost` (`slab.c`).
///
/// # Safety
/// `rel` is a valid `HostRel`; `out` and `err` are writable.
pub unsafe extern "C" fn sift_rs_fsm_meta_has_spare(
    rel: *mut HostRel,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rel_h = require_rel(rel, "sift_rs_fsm_meta_has_spare")?;
        // SAFETY: caller passes a valid writable `out`.
        let Some(dst) = (unsafe { out.as_mut() }) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_meta_has_spare: null out".to_owned(),
            });
        };
        *dst = read_meta_flags_via(&CAbiHost, rel_h)?.0;
        Ok(())
    })
}

/// Live `sift_fsm_release_room` over `CAbiHost` (`reclaim.c`).
///
/// # Safety
/// `rel` is a valid `HostRel`; `out_room` and `err` are writable.
pub unsafe extern "C" fn sift_rs_fsm_release_room(
    rel: *mut HostRel,
    n: i32,
    out_room: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rel_h = require_rel(rel, "sift_rs_fsm_release_room")?;
        // SAFETY: caller passes a valid writable `out_room`.
        let Some(dst) = (unsafe { out_room.as_mut() }) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_release_room: null out_room".to_owned(),
            });
        };
        *dst = n >= 0 && read_queue_release_room_via(&CAbiHost, rel_h, n as usize)?;
        Ok(())
    })
}

/// Live `struct_release_room` over `CAbiHost` (`struct_queue.c`).
///
/// # Safety
/// `rel` is a valid `HostRel`; `out_room` and `err` are writable.
pub unsafe extern "C" fn sift_rs_fsm_struct_release_room(
    rel: *mut HostRel,
    n: i32,
    check_pressure: bool,
    out_room: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rel_h = require_rel(rel, "sift_rs_fsm_struct_release_room")?;
        // SAFETY: caller passes a valid writable `out_room`.
        let Some(dst) = (unsafe { out_room.as_mut() }) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_struct_release_room: null out_room".to_owned(),
            });
        };
        *dst =
            n >= 0 && read_struct_release_room_via(&CAbiHost, rel_h, n as usize, check_pressure)?;
        Ok(())
    })
}

/// Live `sift_fsm_spill_root_slab` page transform (`chain.c`).
///
/// # Safety
/// `root_page` and `new_chain_page` are writable `BLCKSZ`; `existing_chain_page` null or writable `BLCKSZ`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fsm_spill_root_slab(
    root_page: *mut u8,
    existing_chain_page: *mut u8,
    existing_chain_blk: u32,
    new_chain_page: *mut u8,
    capacity: u32,
    out_action: *mut i32,
    out_new_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid writable page buffers and outputs.
        let (rbuf, cbuf, nbuf, act_dst, blk_dst) = unsafe {
            (
                page_mut(root_page, "root_page")?,
                opt_page_mut(existing_chain_page, "existing_chain_page")?,
                page_mut(new_chain_page, "new_chain_page")?,
                req_mut(out_action, "sift_rs_fsm_spill_root_slab")?,
                req_mut(out_new_blk, "sift_rs_fsm_spill_root_slab")?,
            )
        };
        match plan_spill_root_slab_on_pages(
            rbuf,
            cbuf,
            existing_chain_blk,
            nbuf,
            capacity as usize,
        )? {
            None => {
                *act_dst = 0;
                *blk_dst = 0;
            }
            Some((0, _)) => {
                *act_dst = 1;
                *blk_dst = 0;
            }
            Some((1, _)) => {
                *act_dst = 2;
                *blk_dst = 0;
            }
            Some((_, blk)) => {
                *act_dst = 3;
                *blk_dst = blk;
            }
        }
        Ok(())
    })
}

/// Live `flip` in `chain.c`: flips a block bit in `slab` and updates `has_free_bits` / `has_partial_bits`.
///
/// # Safety
/// `slab`, `has_free_bits`, `has_partial_bits`, `lowest_free`, `lowest_partial`, `err` valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fsm_slab_flip_and_update(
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid slab, bitmaps of length `words`, and writable min pointers.
        let (s, lf, lp, hf, hp) = unsafe {
            let (Some(s), Some(lf), Some(lp)) =
                (slab.as_mut(), lowest_free.as_mut(), lowest_partial.as_mut())
            else {
                return Err(SiftError::InvalidParam {
                    msg: "sift_rs_fsm_slab_flip_and_update: null pointer".to_owned(),
                });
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
    })
}

/// Live `sift_fsm_slab_pick` (`chain.c`): chooses `(owner_blk, slab_idx, new_hint)` using
/// `read_chain_cb` (which returns registered WAL copy if present, else reads via PG).
///
/// # Safety
/// `root_page` is readable `BLCKSZ`; outputs are writable; `read_chain_cb` is valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fsm_slab_pick(
    root_page: *const u8,
    prefer_partial: bool,
    skip_hint: u32,
    read_chain_cb: Option<
        unsafe extern "C" fn(*mut c_void, u32, *mut u8, *mut SiftErrBuf) -> SiftStatus,
    >,
    read_ctx: *mut c_void,
    out_found: *mut bool,
    out_owner_blk: *mut u32,
    out_slab_idx: *mut i32,
    out_new_hint: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides readable `BLCKSZ` root page and writable outputs.
        let (rbuf, f_dst, o_dst, i_dst, h_dst) = unsafe {
            (
                super::page_ref(root_page, "sift_rs_fsm_slab_pick")?,
                req_mut(out_found, "sift_rs_fsm_slab_pick")?,
                req_mut(out_owner_blk, "sift_rs_fsm_slab_pick")?,
                req_mut(out_slab_idx, "sift_rs_fsm_slab_pick")?,
                req_mut(out_new_hint, "sift_rs_fsm_slab_pick")?,
            )
        };
        let Some(cb) = read_chain_cb else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_slab_pick: null read_chain_cb".to_owned(),
            });
        };
        match pick_free_slab_owner(rbuf, prefer_partial, skip_hint, |blk| {
            let mut buf = [0u8; sift_f2_wire::page::BLCKSZ];
            // SAFETY: `cb` and `read_ctx` come from the C caller; `buf` is writable `BLCKSZ`.
            host_try(|eb| unsafe { cb(read_ctx, blk, buf.as_mut_ptr(), eb) })?;
            Ok(buf)
        })? {
            Some((owner, idx, hint)) => {
                *f_dst = true;
                *o_dst = owner;
                *i_dst = idx as i32;
                *h_dst = hint;
            }
            None => {
                *f_dst = false;
                *o_dst = 0;
                *i_dst = -1;
                *h_dst = 0;
            }
        }
        Ok(())
    })
}

/// Live `check_owner` in `src/core/f2/fsm/release.c` over `CAbiHost`.
///
/// # Safety
/// `rel` is a valid `HostRel`; `blocks` or `extents` holds `count` readable items per `single_blocks`.
pub unsafe extern "C" fn sift_rs_fsm_check_release_owner(
    rel: *mut HostRel,
    single_blocks: bool,
    blocks: *const u32,
    extents: *const CSiftExtent,
    count: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if count <= 0 {
            return Ok(());
        }
        let rel_h = require_rel(rel, "sift_rs_fsm_check_release_owner")?;
        let n = count as usize;
        // SAFETY: pure compile-time flag query in C.
        let check_unheld = unsafe { sift_r3_fsm_testing_assert_enabled() };
        if single_blocks {
            // SAFETY: caller guarantees `blocks` holds `n` readable `u32`s.
            let bs = unsafe { crate::guard::opt_slice(blocks, n) };
            check_release_owner_via(&CAbiHost, rel_h, true, bs, &[], check_unheld)
        } else {
            // SAFETY: caller guarantees `extents` holds `n` readable `CSiftExtent`s.
            let es: Vec<(u32, u32)> = unsafe { crate::guard::opt_slice(extents, n) }
                .iter()
                .map(|e| (e.start, e.nblocks))
                .collect();
            check_release_owner_via(&CAbiHost, rel_h, false, &[], &es, check_unheld)
        }
    })
}
