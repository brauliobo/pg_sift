//! Live C-ABI FFI exports backed by `sift-f2-fsm` + `CAbiHost` (`sift_host_buf_*`),
//! replacing `src/core/f2/fsm/check.c` and quarantine backpressure reads.

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_fsm::pages::FsmRootPage;
use sift_f2_fsm::quarantine::{FsmHorizons, TailCoarse, quarantine_backpressure_eval};
use sift_f2_fsm::slab::{
    SlabDirectory, meta_reserve, slab_ending_at, slab_used_count, slab_used_prefix,
};
use sift_f2_fsm::slab_reclaim::{
    effective_high_water, meta_move_short_below, meta_short_below, rehome_cut, slab_rehome_start,
    split_slabs,
};
use sift_f2_fsm::wire::{SIFT_FSM_KEEP_SLABS, SIFT_FSM_SLAB_FIRST, SIFT_TAIL_SHRINK_MIN_BLOCKS};
use sift_f2_fsm::{FsmEngine, NoopLifecycle};
use sift_host::{BlockNo, SiftError};

use crate::c_host::CAbiHost;
use crate::ffi_guard;

use super::{CSiftFsmStats, CSiftTailCoarse, require_rel};

fn fsm_engine_for(
    rel: *mut HostRel,
    fn_name: &str,
) -> Result<FsmEngine<'static, CAbiHost, NoopLifecycle>, SiftError> {
    let rel_h = require_rel(rel, fn_name)?;
    Ok(FsmEngine::new(&CAbiHost, rel_h))
}

unsafe fn query_fsm_engine<T, F>(
    rel: *mut HostRel,
    out: *mut T,
    err: *mut SiftErrBuf,
    fn_name: &str,
    f: F,
) -> SiftStatus
where
    F: FnOnce(&FsmEngine<'static, CAbiHost, NoopLifecycle>) -> Result<T, SiftError>,
{
    ffi_guard!(err, {
        if out.is_null() {
            return Err(SiftError::InvalidParam {
                msg: format!("{fn_name}: out pointer must not be null"),
            });
        }
        let eng = fsm_engine_for(rel, fn_name)?;
        let val = f(&eng)?;
        // SAFETY: `out` is non-null and writable per caller contract.
        unsafe { *out = val };
        Ok(())
    })
}

unsafe fn query_slab_dir<T, F>(
    rel: *mut HostRel,
    out: *mut T,
    err: *mut SiftErrBuf,
    fn_name: &str,
    f: F,
) -> SiftStatus
where
    F: FnOnce(&SlabDirectory, &FsmRootPage) -> T,
{
    // SAFETY: forwards validated caller contract to `query_fsm_engine`.
    unsafe {
        query_fsm_engine(rel, out, err, fn_name, |eng| {
            let root = eng.read_root()?;
            let dir = eng.load_slab_dir(&root)?;
            Ok(f(&dir, &root))
        })
    }
}

/// Live `sift_fsm_is_meta_block` backed by `FsmEngine::load_slab_dir`.
///
/// # Safety
/// `rel` must be a valid `HostRel`; `out` must be writable; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_is_meta_block(
    rel: *mut HostRel,
    blk: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards validated caller contract to `query_slab_dir`.
    unsafe {
        query_slab_dir(rel, out, err, "sift_rs_fsm_is_meta_block", |dir, root| {
            dir.find(root, BlockNo::new(blk)).is_some()
        })
    }
}

/// Live `sift_fsm_slab_rehome_start` backed by `sift_f2_fsm::slab_reclaim::slab_rehome_start`.
///
/// # Safety
/// `rel` must be a valid `HostRel`; `out` must be writable; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_slab_rehome_start(
    rel: *mut HostRel,
    end: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards validated caller contract to `query_slab_dir`.
    unsafe {
        query_slab_dir(
            rel,
            out,
            err,
            "sift_rs_fsm_slab_rehome_start",
            |dir, root| {
                slab_rehome_start(dir, root, BlockNo::new(end))
                    .map_or(BlockNo::INVALID.as_u32(), BlockNo::as_u32)
            },
        )
    }
}

/// Live `sift_fsm_rehome_cut` backed by `sift_f2_fsm::slab_reclaim::rehome_cut`.
///
/// # Safety
/// `rel` must be a valid `HostRel`; `out` must be writable; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_rehome_cut(
    rel: *mut HostRel,
    top: u32,
    end: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards validated caller contract to `query_slab_dir`.
    unsafe {
        query_slab_dir(rel, out, err, "sift_rs_fsm_rehome_cut", |dir, root| {
            rehome_cut(dir, root, BlockNo::new(top), BlockNo::new(end)).as_u32()
        })
    }
}

/// Live `sift_fsm_rehome_ready` backed by `sift_f2_fsm::slab_reclaim::split_slabs`.
///
/// # Safety
/// `rel` must be a valid `HostRel`; `out` must be writable; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_rehome_ready(
    rel: *mut HostRel,
    top: u32,
    cut: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards validated caller contract to `query_slab_dir`.
    unsafe {
        query_slab_dir(rel, out, err, "sift_rs_fsm_rehome_ready", |dir, root| {
            let s = split_slabs(dir, root, BlockNo::new(cut));
            s.boundary && s.top >= top
        })
    }
}

/// Live `sift_fsm_meta_used_from` backed by `sift_f2_fsm::slab_reclaim::split_slabs`.
///
/// # Safety
/// `rel` must be a valid `HostRel`; `out` must be writable; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_meta_used_from(
    rel: *mut HostRel,
    from: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards validated caller contract to `query_slab_dir`.
    unsafe {
        query_slab_dir(rel, out, err, "sift_rs_fsm_meta_used_from", |dir, root| {
            split_slabs(dir, root, BlockNo::new(from)).used
        })
    }
}

/// Live `sift_fsm_meta_short_below` backed by `sift_f2_fsm::slab_reclaim::meta_short_below`.
///
/// # Safety
/// `rel` must be a valid `HostRel`; `out` must be writable; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_meta_short_below(
    rel: *mut HostRel,
    from: u32,
    for_move: bool,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards validated caller contract to `query_slab_dir`.
    unsafe {
        query_slab_dir(
            rel,
            out,
            err,
            "sift_rs_fsm_meta_short_below",
            |dir, root| meta_short_below(dir, root, BlockNo::new(from), for_move),
        )
    }
}

/// Live `sift_fsm_meta_move_short_below` backed by `meta_move_short_below`.
///
/// # Safety
/// `rel` must be a valid `HostRel`; `out` must be writable; `err` null or writable.
pub(crate) unsafe extern "C" fn sift_rs_fsm_meta_move_short_below(
    rel: *mut HostRel,
    cut: u32,
    pages: u32,
    exclusive: bool,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards validated caller contract to `query_slab_dir`.
    unsafe {
        query_slab_dir(
            rel,
            out,
            err,
            "sift_rs_fsm_meta_move_short_below",
            |dir, root| meta_move_short_below(dir, root, BlockNo::new(cut), pages, exclusive),
        )
    }
}

/// Live `sift_fsm_check` backed by `FsmEngine::check()`.
///
/// # Safety
/// `rel` must be a valid `HostRel`; `out` must be writable; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_check(
    rel: *mut HostRel,
    is_index: bool,
    out: *mut CSiftFsmStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_check: out pointer must not be null".to_owned(),
            });
        }
        let eng = fsm_engine_for(rel, "sift_rs_fsm_check")?;
        let mut st = eng.check()?;
        if !is_index {
            let meta = eng.read_meta()?;
            let root = eng.read_root()?;
            st.meta_idle = sift_f2_fsm::slab_reclaim::slabs_idle(
                &root,
                BlockNo::new(meta.high_water),
                false,
                false,
            )
            .into_iter()
            .map(|idle| u64::from(idle.nblocks))
            .sum();
        }
        // SAFETY: `out` is non-null and writable per caller contract.
        unsafe { *out = CSiftFsmStats::from(st) };
        Ok(())
    })
}

/// Live `sift_fsm_stats_fast` backed by `FsmEngine::stats_fast()`.
///
/// # Safety
/// `rel` must be a valid `HostRel`; `out` must be writable; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_stats_fast(
    rel: *mut HostRel,
    out: *mut CSiftFsmStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_stats_fast: out pointer must not be null".to_owned(),
            });
        }
        let eng = fsm_engine_for(rel, "sift_rs_fsm_stats_fast")?;
        let st = eng.stats_fast()?;
        // SAFETY: `out` is non-null and writable per caller contract.
        unsafe { *out = CSiftFsmStats::from(st) };
        Ok(())
    })
}

/// Live `sift_fsm_tail_blocks_and_slab` backed by `sift-f2-fsm`.
///
/// # Safety
/// `rel` must be valid; `has_end_slab` may be null; `out` must be writable; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_tail_blocks_and_slab(
    rel: *mut HostRel,
    hw: u32,
    nblocks: u32,
    has_end_slab: *mut bool,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_tail_blocks_and_slab: out pointer must not be null".to_owned(),
            });
        }
        let mut tail = u64::from(nblocks.saturating_sub(hw));
        let eng = fsm_engine_for(rel, "sift_rs_fsm_tail_blocks_and_slab")?;
        let root = eng.read_root()?;
        let end_slab = slab_ending_at(&root.slabs, BlockNo::new(hw));
        // SAFETY: `has_end_slab` is optional; checked for non-null before write.
        if let Some(flag_out) = unsafe { has_end_slab.as_mut() } {
            *flag_out = end_slab.is_some();
        }
        if let Some(s) = end_slab {
            let used = slab_used_count(s);
            let nslabs = root.slabs.len() as u32;
            if used == 0
                && nslabs > SIFT_FSM_KEEP_SLABS
                && root.meta.meta_free_count >= s.nblocks + meta_reserve(nslabs - 1)
            {
                tail += u64::from(s.nblocks);
            } else if used > 0 {
                let keep = slab_used_prefix(s).max(SIFT_FSM_SLAB_FIRST);
                if u64::from(s.nblocks) >= u64::from(keep) + SIFT_TAIL_SHRINK_MIN_BLOCKS
                    && root.meta.meta_free_count >= (s.nblocks - keep) + meta_reserve(nslabs)
                {
                    tail += u64::from(s.nblocks - keep);
                }
            }
        }
        // SAFETY: `out` is non-null and writable per caller contract.
        unsafe { *out = tail };
        Ok(())
    })
}

/// Live `sift_fsm_effective_high_water` backed by `sift_f2_fsm::slab_reclaim::effective_high_water`.
///
/// # Safety
/// `rel` must be valid; `out` must be writable; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_effective_high_water(
    rel: *mut HostRel,
    hw: u32,
    nblocks: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if hw <= nblocks && !out.is_null() {
        // SAFETY: `out` is non-null and writable per caller contract.
        unsafe { *out = hw };
        return SiftStatus::Ok;
    }
    // SAFETY: forwards validated caller contract to `query_slab_dir`.
    unsafe {
        query_slab_dir(
            rel,
            out,
            err,
            "sift_rs_fsm_effective_high_water",
            |dir, root| effective_high_water(dir, root, BlockNo::new(hw), nblocks).as_u32(),
        )
    }
}

/// Live `sift_fsm_reusable_blocks` backed by `FsmEngine::read_root`.
///
/// # Safety
/// `rel` must be valid; `out` must be writable; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_reusable_blocks(
    rel: *mut HostRel,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards validated caller contract to `query_fsm_engine`.
    unsafe {
        query_fsm_engine(rel, out, err, "sift_rs_fsm_reusable_blocks", |eng| {
            Ok(eng.read_root()?.meta.reusable_blocks())
        })
    }
}

/// Live `sift_fsm_tail_coarse` backed by `TailCoarse::from_root`.
///
/// # Safety
/// `rel` must be valid; `out` must be writable; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_tail_coarse(
    rel: *mut HostRel,
    hw: u32,
    nblocks: u32,
    out: *mut CSiftTailCoarse,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards validated caller contract to `query_fsm_engine`.
    unsafe {
        query_fsm_engine(rel, out, err, "sift_rs_fsm_tail_coarse", |eng| {
            let root = eng.read_root()?;
            let c = TailCoarse::from_root(&root, hw, nblocks);
            Ok(CSiftTailCoarse {
                reusable: c.reusable,
                quarantine: c.quarantine,
                meta_free: c.meta_free,
                struct_pending: c.struct_pending,
                beyond_hw: c.beyond_hw,
                total: c.total,
            })
        })
    }
}

/// Live quarantine backpressure read + evaluation backed by `sift-f2-fsm`.
///
/// # Safety
/// `rel` must be valid; `out` must be writable; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_quarantine_backpressure_eval(
    rel: *mut HostRel,
    nblocks: u32,
    min_blocks: u64,
    extra_blocks: u64,
    horizon_pinned: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards validated caller contract to `query_fsm_engine`.
    unsafe {
        query_fsm_engine(
            rel,
            out,
            err,
            "sift_rs_fsm_quarantine_backpressure_eval",
            |eng| {
                let meta = eng.read_meta()?;
                let root = eng.read_root()?;
                let mvcc_blocks = root.meta.quarantine_blocks;
                let not_live = mvcc_blocks + root.meta.reusable_blocks() + root.struct_queue.blocks;
                let horizons = FsmHorizons {
                    horizon_xid: if horizon_pinned { 1 } else { 2 },
                    next_xid: 2,
                    ..FsmHorizons::default()
                };
                Ok(quarantine_backpressure_eval(
                    meta.high_water,
                    nblocks,
                    mvcc_blocks,
                    not_live,
                    min_blocks,
                    extra_blocks,
                    &horizons,
                ))
            },
        )
    }
}
