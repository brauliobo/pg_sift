//! Thin C-ABI FFI shims backed by `#![forbid(unsafe_code)]` `sift_f2_fsm::repack`
//! for `src/core/f2/fsm/{reclaim.c,merge.h,lists.c}`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_fsm::quarantine::quarantine_lag;
use sift_f2_fsm::repack::{
    RepackCommit, RepackEnv, RepackHost, RepackMode, RepackVisit, coalesce_lists_should_repack,
    eval_quarantine_head_eligible, queue_head_has_room, repack_lists, root_is_maintenance_idle,
    walk_list_pages,
};
use sift_f2_fsm::wire::SiftFsmExtent;
use sift_f2_wire::page::BLCKSZ;
use sift_host::{Host, SiftError};

use crate::c_host::CAbiHost;
use crate::f2::manifest::fsm_release_guard::CFsmExtVec;
use crate::f2::manifest::{r3_alloc, r3_realloc, sift_r3_current_mcxt};
use crate::ffi_guard;
use crate::guard::opt_slice_mut;

use super::fsm_rt_r3::{read_list_page_copy, root_snapshot_copy};
use super::fsm_rt_reclaim::{repack_commit_rs, repack_op_rs};
use super::fsm_rt_slab::claim_slab_inner;
use super::page_ref_and_out;
use super::pg_io::{CFsmCtx, rel_nblocks};

/// C-ABI environment snapshot matching `RsRepackEnv` in `src/core/f2/fsm/reclaim.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRsRepackEnv {
    pub replayed: bool,
    pub exclusive: bool,
    pub vacuum_reading: bool,
    pub trim_inner_slabs: bool,
    pub is_index: bool,
    pub is_relation: bool,
    pub meta_move_active: bool,
    pub _pad: u8,
    pub max_root_slabs: u32,
    pub nblocks: u32,
    pub horizon: u64,
    pub standby_horizon: u64,
    pub standby_lag: u64,
}

impl From<CRsRepackEnv> for RepackEnv {
    fn from(e: CRsRepackEnv) -> Self {
        Self {
            replayed: e.replayed,
            exclusive: e.exclusive,
            vacuum_reading: e.vacuum_reading,
            trim_inner_slabs: e.trim_inner_slabs,
            is_index: e.is_index,
            is_relation: e.is_relation,
            meta_move_active: e.meta_move_active,
            max_root_slabs: e.max_root_slabs,
            nblocks: e.nblocks,
            horizon: e.horizon,
            standby_horizon: e.standby_horizon,
            standby_lag: e.standby_lag,
        }
    }
}

use super::core_f2_wrap_f2i::sift_fsm_repack_phase_visit;

fn extvec_push(ev: *mut CFsmExtVec, start: u32, nblocks: u32, fence: u64) -> Result<(), SiftError> {
    if ev.is_null() {
        return Ok(());
    }
    let vec = unsafe { &mut *ev };
    if vec.n == vec.max {
        let new_max = if vec.max == 0 { 64 } else { vec.max * 2 };
        let bytes = new_max * size_of::<SiftFsmExtent>();
        vec.v = if vec.v.is_null() {
            unsafe { r3_alloc(sift_r3_current_mcxt(), bytes, false, false)? }.cast()
        } else {
            unsafe { r3_realloc(vec.v.cast(), bytes, false)? }.cast()
        };
        vec.max = new_max;
    }
    unsafe {
        *vec.v.add(vec.n) = SiftFsmExtent {
            start,
            nblocks,
            fence,
        };
    }
    vec.n += 1;
    Ok(())
}

struct PgRepackHost {
    ctx: *mut c_void,
    rel: *mut c_void,
    standby_lag: u64,
}

impl RepackHost for PgRepackHost {
    fn check_interrupts(&self) -> Result<(), SiftError> {
        if CAbiHost.interrupt_pending() {
            CAbiHost.check_interrupts_slow()?;
        }
        Ok(())
    }

    fn high_water(&self) -> Result<u32, SiftError> {
        // SAFETY: `ctx` is a valid `FsmCtx *`.
        Ok(unsafe { repack_op_rs(self.ctx, self.rel, 0, 0, 0)? } as u32)
    }

    fn read_root(&self) -> Result<[u8; BLCKSZ], SiftError> {
        let mut buf = [0u8; BLCKSZ];
        root_snapshot_copy(self.rel, &mut buf)?;
        Ok(buf)
    }

    fn read_chain_page(&self, blk: u32) -> Result<[u8; BLCKSZ], SiftError> {
        let mut buf = [0u8; BLCKSZ];
        CAbiHost.read_page(
            sift_host::RelHandle::from_raw(self.rel.cast::<sift_abi::HostRel>()),
            blk,
            &mut buf,
        )?;
        Ok(buf)
    }

    fn read_list_page(&self, blk: u32, cls: u16) -> Result<[u8; BLCKSZ], SiftError> {
        let mut buf = [0u8; BLCKSZ];
        read_list_page_copy(self.rel, blk, c_int::from(cls), &mut buf)?;
        Ok(buf)
    }

    fn quarantine_lag(&self, held: u64) -> Result<u64, SiftError> {
        let nblocks = rel_nblocks(self.rel)?;
        Ok(quarantine_lag(nblocks, held, self.standby_lag))
    }

    fn bridge_fenced(&self, start: u32, nblocks: u32, safexid: u64) -> Result<bool, SiftError> {
        let packed = u64::from(start) | (u64::from(nblocks) << 32);
        // SAFETY: `rel` is valid.
        Ok(unsafe { repack_op_rs(self.ctx, self.rel, 1, packed, safexid)? } != 0)
    }

    fn wal_snapshot_conflict(&self, max_matured: u64) -> Result<(), SiftError> {
        // SAFETY: `rel` is valid.
        unsafe { repack_op_rs(self.ctx, self.rel, 2, max_matured, 0)? };
        Ok(())
    }

    fn claim_slab(&self) -> Result<(), SiftError> {
        // SAFETY: `ctx` is a valid `FsmCtx *`.
        claim_slab_inner(unsafe { &mut *self.ctx.cast::<CFsmCtx>() })
    }

    fn recycle_tail_slabs(&self) -> Result<(), SiftError> {
        // SAFETY: `ctx` is valid.
        unsafe { repack_op_rs(self.ctx, self.rel, 3, 0, 0)? };
        Ok(())
    }

    fn commit_repack(&self, commit: &RepackCommit) -> Result<(), SiftError> {
        let (set_hw, cut) = match commit.new_hw {
            Some(c) => (true, c),
            None => (false, u32::MAX),
        };
        // SAFETY: all slice pointers and lengths come from owned `Vec`s in `commit`.
        unsafe {
            repack_commit_rs(
                self.ctx,
                commit.take_chain.as_ptr(),
                commit.take_chain.len() as u32,
                commit.new_blks.as_ptr(),
                commit.new_imgs.as_ptr(),
                commit.new_blks.len() as u32,
                commit.new_root.as_ptr(),
                set_hw,
                cut,
                commit.put_chain.as_ptr(),
                commit.put_chain.len() as u32,
            )
        }
    }

    fn phase_visit(&self, visit: RepackVisit) {
        let code = match visit {
            RepackVisit::RepackLists => 0,
            RepackVisit::PlanSlabMove => 1,
            RepackVisit::FinishRun => 2,
            RepackVisit::MergeRuns => 3,
            RepackVisit::SplitRuns => 4,
            RepackVisit::QueueSummarize => 5,
            RepackVisit::NewlogWrite => 6,
            RepackVisit::RootWrite => 7,
        };
        // SAFETY: pure counter increment callback in C.
        unsafe { sift_fsm_repack_phase_visit(code) };
    }
}

/// Live `repack_lists` entrypoint backed by `#![forbid(unsafe_code)]` `sift_f2_fsm::repack`.
///
/// # Safety
/// `ctx` and `rel` must be valid PG `FsmCtx *` and `Relation`; `env`, `out_freed`, and `err`
/// must be valid pointers; `new_hw` may be null or writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fsm_repack_lists(
    ctx: *mut c_void,
    rel: *mut c_void,
    env: *const CRsRepackEnv,
    new_hw: *mut u32,
    mode: u8,
    out_freed: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid `env` and `out_freed` pointers.
        let (Some(env_ref), Some(freed_dst)) =
            (unsafe { env.as_ref() }, unsafe { out_freed.as_mut() })
        else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_repack_lists: null env or out_freed".to_owned(),
            });
        };
        let host = PgRepackHost {
            ctx,
            rel,
            standby_lag: env_ref.standby_lag,
        };
        let want_hw = !new_hw.is_null();
        let (freed, hw) = repack_lists(
            &host,
            &RepackEnv::from(*env_ref),
            want_hw,
            RepackMode::from_u8(mode),
        )?;
        *freed_dst = freed;
        // SAFETY: `new_hw` is writable when non-null.
        if let Some(hw_dst) = unsafe { new_hw.as_mut() } {
            *hw_dst = hw;
        }
        Ok(())
    })
}

/// Live `sift_fsm_walk_list` backed by `sift_f2_fsm::repack::walk_list_pages`.
///
/// # Safety
/// `rel`, `out_ext`, and `out_pages` must be valid PG pointers; `out_tail` writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fsm_walk_list(
    rel: *mut c_void,
    head: u32,
    size_class: u16,
    rel_nblocks: u32,
    out_ext: *mut c_void,
    out_pages: *mut c_void,
    out_tail: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes a valid writable `out_tail`.
        let Some(tail_dst) = (unsafe { out_tail.as_mut() }) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_walk_list: out_tail must not be null".to_owned(),
            });
        };
        let (tail, entries, pages) = walk_list_pages(
            head,
            size_class,
            rel_nblocks as usize,
            |blk| {
                let mut buf = [0u8; BLCKSZ];
                read_list_page_copy(rel, blk, c_int::from(size_class), &mut buf)?;
                Ok(buf)
            },
            || {
                if CAbiHost.interrupt_pending() {
                    CAbiHost.check_interrupts_slow()?;
                }
                Ok(())
            },
        )?;
        for e in entries {
            extvec_push(out_ext.cast::<CFsmExtVec>(), e.start, e.nblocks, e.fence)?;
        }
        for blk in pages {
            extvec_push(out_pages.cast::<CFsmExtVec>(), blk, 1, 0)?;
        }
        *tail_dst = tail;
        Ok(())
    })
}

/// Live `queue_head_with_room` page check backed by `sift_f2_fsm::repack::queue_head_has_room`.
///
/// # Safety
/// `page` points to `BLCKSZ` readable bytes; `out_room` and `err` are writable.
pub unsafe extern "C" fn sift_rs_fsm_queue_head_has_room(
    page: *const u8,
    n: i32,
    out_room: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides a readable BLCKSZ page and writable `out_room`.
        let (buf, dst) =
            unsafe { page_ref_and_out(page, out_room, "sift_rs_fsm_queue_head_has_room") }?;
        *dst = n >= 0 && queue_head_has_room(buf, n as usize)?;
        Ok(())
    })
}

/// Live `sift_fsm_reclaim_maintenance` idle check backed by `root_is_maintenance_idle`.
///
/// # Safety
/// `root_page` points to `BLCKSZ` readable bytes; `out_idle` and `err` are writable.
pub unsafe extern "C" fn sift_rs_fsm_root_is_maint_idle(
    root_page: *const u8,
    out_idle: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides a readable BLCKSZ root page and writable `out_idle`.
        let (buf, dst) =
            unsafe { page_ref_and_out(root_page, out_idle, "sift_rs_fsm_root_is_maint_idle") }?;
        *dst = root_is_maintenance_idle(buf)?;
        Ok(())
    })
}

/// Live `sift_fsm_coalesce_lists` small-repack decision backed by `coalesce_lists_should_repack`.
///
/// # Safety
/// `root_page` points to `BLCKSZ` readable bytes; `out_small` and `err` are writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fsm_coalesce_lists_should_repack(
    root_page: *const u8,
    exclusive: bool,
    standby_horizon: u64,
    horizon: u64,
    lag: u64,
    vacuum_reading: bool,
    out_small: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides a readable BLCKSZ root page and writable `out_small`.
        let (buf, dst) = unsafe {
            page_ref_and_out(
                root_page,
                out_small,
                "sift_rs_fsm_coalesce_lists_should_repack",
            )
        }?;
        *dst = coalesce_lists_should_repack(
            buf,
            exclusive,
            standby_horizon,
            horizon,
            lag,
            vacuum_reading,
        )?;
        Ok(())
    })
}

/// Live `reclaim_head` eligibility evaluation backed by `eval_quarantine_head_eligible`.
///
/// # Safety
/// `rel` is a valid PG `Relation`; `page` points to `BLCKSZ` readable bytes;
/// `eligible_out` holds `eligible_cap` writable bools; `out_conflict` and `err` are writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fsm_eval_quarantine_head(
    rel: *mut c_void,
    page: *const u8,
    exclusive: bool,
    standby_horizon: u64,
    horizon: u64,
    lag: u64,
    vacuum_reading: bool,
    eligible_out: *mut bool,
    eligible_cap: usize,
    out_conflict: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides a readable BLCKSZ page and writable `out_conflict`.
        let (buf, conflict_dst) =
            unsafe { page_ref_and_out(page, out_conflict, "sift_rs_fsm_eval_quarantine_head") }?;
        let (elig, conflict) = eval_quarantine_head_eligible(
            buf,
            exclusive,
            standby_horizon,
            horizon,
            lag,
            vacuum_reading,
            |start, nblocks, safexid| {
                let packed = u64::from(start) | (u64::from(nblocks) << 32);
                // SAFETY: `rel` is a valid `Relation`.
                Ok(unsafe { repack_op_rs(core::ptr::null_mut(), rel, 1, packed, safexid)? } != 0)
            },
        )?;
        // SAFETY: `eligible_out` has capacity `eligible_cap`.
        let out_slice = unsafe { opt_slice_mut(eligible_out, eligible_cap) };
        if elig.len() > out_slice.len() {
            return Err(SiftError::Range {
                msg: format!(
                    "sift_rs_fsm_eval_quarantine_head: {} > cap {}",
                    elig.len(),
                    out_slice.len()
                ),
            });
        }
        out_slice[..elig.len()].copy_from_slice(&elig);
        *conflict_dst = conflict;
        Ok(())
    })
}
