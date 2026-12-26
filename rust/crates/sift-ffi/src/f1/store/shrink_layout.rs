//! Online shrink execution and `SiftShrinkLayout` simulation (`src/core/f1/relocate.c`, deleted),
//! backed by `core_relocate` and `sift-f1-store`.

use core::ffi::c_void;
use core::ptr;
use core::slice;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::dir_substrate::wire::SiftSegKind;

use crate::f1::consts::SIFT_BLCKSZ;
use crate::f1::consts::SIFT_MAX_EXTENTS;
use crate::f1::store::relocate::{
    RsShrinkLayout, SPACE_MIN_RUN_BLOCKS, ShiftPiece, ShrinkSeg, load_free_extents,
    load_shift_pieces, pack_shift_pieces, relocation_leaves_spare, relocation_pick, shift_finish,
    sift_f1s_dir_snap_chain_segs, sift_f1s_imm_extents_try, sift_f1s_test_shrink_gate_try,
    sift_f1s_wt_release_try, sift_f1s_wt_reserve_below_try,
};
use crate::f1::store::types::CSiftExtent;
use crate::f1::store::types::CSiftFreeExtent;
use crate::f1::store::types::CSiftSegEntry;
use crate::ffi_guard;

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_store_shrink`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_store_shrink(
    rel: *mut c_void,
    wt: *mut c_void,
    entry_ptr: *const CSiftSegEntry,
    keep: u32,
    budget: u64,
    entry_new_out: *mut CSiftSegEntry,
    release_out: *mut *mut CSiftExtent,
    nrelease_out: *mut i32,
    written_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `entry_ptr` is valid.
        let entry = unsafe { &*entry_ptr };
        let mut hdrcopy = [0u8; SIFT_BLCKSZ];
        let (nextents, orig_ext, pieces) = load_shift_pieces(rel, entry, keep, &mut hdrcopy)?;
        let maxblocks = (budget / (SIFT_BLCKSZ as u64)).saturating_sub(1);
        let mut newhdr = INVALID_BLOCK_NUMBER;
        if !pieces.is_empty() && maxblocks > 0 {
            let mut got = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: reserves 1 block below `keep` from `wt`.
                unsafe { sift_f1s_wt_reserve_below_try(wt, 1, 1, keep, &mut got, &mut newhdr, eb) }
            })?;
        }
        crate::guard::host_try(|eb_g| {
            // SAFETY: invokes `SIFT_TEST_GATE(sift_test_shrink_gate, 3)`.
            unsafe { sift_f1s_test_shrink_gate_try(eb_g) }
        })?;
        let mut parts = if newhdr != INVALID_BLOCK_NUMBER {
            let (p, _) =
                pack_shift_pieces(nextents, &pieces, keep, maxblocks, |want, min_b, limit| {
                    let mut got = 0u32;
                    let mut blk = INVALID_BLOCK_NUMBER;
                    crate::guard::host_try(|eb| {
                        // SAFETY: reserves blocks below `limit` from `wt`.
                        unsafe {
                            sift_f1s_wt_reserve_below_try(
                                wt, want, min_b, limit, &mut got, &mut blk, eb,
                            )
                        }
                    })?;
                    if blk == INVALID_BLOCK_NUMBER {
                        Ok(None)
                    } else {
                        Ok(Some((blk, got)))
                    }
                })?;
            p
        } else {
            Vec::new()
        };
        if parts.is_empty() {
            if newhdr != INVALID_BLOCK_NUMBER {
                crate::guard::host_try(|eb| {
                    // SAFETY: returns unused `newhdr` to `wt`.
                    unsafe { sift_f1s_wt_release_try(wt, newhdr, 1, eb) }
                })?;
            }
            // SAFETY: `written_out` is writable.
            unsafe { *written_out = 0 };
            return Ok(());
        }
        let bytes = shift_finish(
            rel,
            wt,
            entry,
            &orig_ext,
            &mut hdrcopy,
            &mut parts,
            newhdr,
            entry_new_out,
            release_out,
            nrelease_out,
        )?;
        // SAFETY: `written_out` is writable.
        unsafe { *written_out = bytes };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_store_shrink_layout`.
pub(crate) unsafe fn sift_rs_f1_shrink_layout(
    rel: *mut c_void,
    snap: *const c_void,
    out: *mut *mut RsShrinkLayout,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (mut segs_ptr, mut nsegs) = (ptr::null(), 0i32);
        let (mut chain_ptr, mut nchain) = (ptr::null(), 0i32);
        // SAFETY: extracts segments and chain block array from `snap`.
        unsafe {
            sift_f1s_dir_snap_chain_segs(
                snap,
                &mut segs_ptr,
                &mut nsegs,
                &mut chain_ptr,
                &mut nchain,
            );
        }
        // SAFETY: caller guarantees `segs_ptr` holds `nsegs as usize` readable elements when non-null.
        let segs_slice = unsafe { crate::guard::opt_slice(segs_ptr, nsegs as usize) };
        let mut segs = Vec::new();
        for s in segs_slice {
            if s.kind != SiftSegKind::Immutable as u8 {
                continue;
            }
            let mut ext_p: *mut CSiftExtent = ptr::null_mut();
            let mut n = 0i32;
            crate::guard::host_try(|eb| {
                // SAFETY: fetches extents of immutable segment under SIFT_HOST_TRY.
                unsafe { sift_f1s_imm_extents_try(rel, s, &mut ext_p, &mut n, eb) }
            })?;
            let ext_vec = if n > 0 && !ext_p.is_null() {
                // SAFETY: `ext_p` holds `n` entries.
                let v = unsafe { slice::from_raw_parts(ext_p, n as usize) }.to_vec();
                // SAFETY: frees PG-allocated extent array.
                unsafe { crate::f1::common::pg_free(ext_p.cast::<c_void>()) };
                v
            } else {
                Vec::new()
            };
            let ndata = ext_vec.len()
                - if ext_vec.last().is_some_and(|e| e.start == s.header_blk) {
                    1
                } else {
                    2
                };
            let end = ext_vec
                .iter()
                .map(|e| e.start + e.nblocks)
                .max()
                .unwrap_or(0);
            segs.push(ShrinkSeg {
                ext: ext_vec,
                ndata,
                end,
            });
        }
        segs.sort_unstable_by_key(|b| core::cmp::Reverse(b.end));
        let chain = if nchain > 0 && !chain_ptr.is_null() {
            // SAFETY: `chain_ptr` holds `nchain` block numbers.
            unsafe { slice::from_raw_parts(chain_ptr, nchain as usize) }.to_vec()
        } else {
            Vec::new()
        };
        let all_free = load_free_extents(rel)?;
        let free: Vec<CSiftFreeExtent> = all_free.into_iter().filter(|e| e.safexid == 0).collect();
        let boxed = Box::into_raw(Box::new(RsShrinkLayout { segs, chain, free }));
        // SAFETY: `out` is writable.
        unsafe { *out = boxed };
        Ok(())
    })
}

/// Direct C export: `sift_store_shrink_layout_free`.
///
/// # Safety
/// `l` must be null or returned by `sift_store_shrink_layout`.
pub(crate) unsafe fn sift_store_shrink_layout_free(l: *mut RsShrinkLayout) {
    if !l.is_null() {
        // SAFETY: `l` was created via `Box::into_raw`.
        drop(unsafe { Box::from_raw(l) });
    }
}

/// Direct C export: `sift_store_shrink_above`.
///
/// # Safety
/// `l` must point to a valid `RsShrinkLayout`.
pub(crate) unsafe fn sift_store_shrink_above(l: *const RsShrinkLayout, keep: u32) -> i64 {
    // SAFETY: `l` is valid.
    let lay = unsafe { &*l };
    let mut blocks: i64 = lay.chain.iter().filter(|&&b| b >= keep).count() as i64;
    for s in &lay.segs {
        for e in &s.ext {
            if e.start + e.nblocks > keep {
                blocks += i64::from(e.start + e.nblocks - e.start.max(keep));
            }
        }
    }
    blocks
}

fn shrink_take(free: &mut [CSiftFreeExtent], want: u32, min: u32, keep: u32) -> Option<u32> {
    let best = relocation_pick(free, min, keep)?;
    let got = want.min(free[best].nblocks.min(keep - free[best].start));
    free[best].start += got;
    free[best].nblocks -= got;
    Some(got)
}

fn shrink_seg_fits(free: &mut [CSiftFreeExtent], s: &ShrinkSeg, keep: u32) -> bool {
    let mut pieces = Vec::new();
    for (x, &e) in s.ext.iter().enumerate() {
        if x != s.ndata && e.start + e.nblocks > keep {
            pieces.push(ShiftPiece {
                run: e,
                ext: if x < s.ndata { x as i32 } else { -1 },
            });
        }
    }
    pieces.sort_unstable_by(|a, b| {
        let ea = u64::from(a.run.start) + u64::from(a.run.nblocks);
        let eb = u64::from(b.run.start) + u64::from(b.run.nblocks);
        eb.cmp(&ea)
    });
    if pieces.is_empty() || shrink_take(free, 1, 1, keep).is_none() {
        return false;
    }
    let mut nparts = 0usize;
    let mut ndata = 0usize;
    for p in &pieces {
        let mut left = p.run.start + p.run.nblocks - p.run.start.max(keep);
        if p.ext < 0 {
            if left != p.run.nblocks || shrink_take(free, left, left, keep).is_none() {
                return false;
            }
            nparts += 1;
            continue;
        }
        while left > 0 {
            if s.ndata + ndata >= SIFT_MAX_EXTENTS {
                return false;
            }
            let Some(got) = shrink_take(free, left, left.min(SPACE_MIN_RUN_BLOCKS), keep) else {
                return false;
            };
            left -= got;
            ndata += 1;
            nparts += 1;
        }
    }
    relocation_leaves_spare(free, nparts + 1, 0)
}

/// Direct C export: `sift_store_shrink_fits`.
///
/// # Safety
/// `l` must point to a valid `RsShrinkLayout`.
pub(crate) unsafe fn sift_store_shrink_fits(
    l: *const RsShrinkLayout,
    keep: u32,
    chain_spare: u32,
) -> bool {
    // SAFETY: `l` is valid.
    let lay = unsafe { &*l };
    let mut free = lay.free.clone();
    for s in &lay.segs {
        if s.end <= keep {
            break;
        }
        if !shrink_seg_fits(&mut free, s, keep) {
            return false;
        }
    }
    let chain = lay.chain.iter().filter(|&&b| b >= keep).count();
    let need = if chain > 0 {
        (chain * 2 + chain_spare as usize).min(lay.chain.len() + 1)
    } else {
        0
    };
    for _ in 0..need {
        if shrink_take(&mut free, 1, 1, keep).is_none() {
            return false;
        }
    }
    true
}
