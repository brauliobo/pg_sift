//! Pure & in-memory C-ABI FFI exports backed by `sift-f2-fsm` for FSM root/list
//! codecs, slab bitmaps, quarantine summaries, coalescing, release guards, and
//! tail shrink policy.

use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_fsm::coalesce::{coalesce_extents, cut_into_classes, release_guard_check_batch};
use sift_f2_fsm::pages::{FsmListPage, FsmRootPage};
use sift_f2_fsm::quarantine::{TailCoarse, quarantine_note, summarize_queue_extents, tail_enough};
use sift_f2_fsm::slab::{slab_init, slab_used_count};
use sift_f2_fsm::wire::{
    INVALID_FULL_XID, SIFT_FSM_PAGE_DIRECTORY, SiftFsmExtent, SiftFsmRootV2, SiftFsmSlab,
    SiftQueueDirectory, class_floor,
};
use sift_host::{BlockNo, ExtentRange, SiftError};

use crate::ffi_guard;

use super::{CSiftExtent, CSiftFsmSlabTableHdr, CSiftTailCoarse, page_mut, page_ref};

/// Direct C-ABI export replacing `sift_fsm_class_floor` (`src/core/f2/fsm/fsm.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_fsm_class_floor(nblocks: u64) -> i32 {
    class_floor(nblocks.max(1)) as i32
}

/// Direct C-ABI export replacing `sift_fsm_build_root` (`src/core/f2/fsm/fsm.c`).
///
/// # Safety
/// `page` must point to a writable `SIFT_RS_BLCKSZ`-byte page buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_build_root(page: *mut u8, slab_start: u32) {
    // SAFETY: caller provides a writable BLCKSZ buffer.
    if let Ok(buf) = unsafe { page_mut(page, "sift_fsm_build_root") } {
        let root = FsmRootPage::build_initial(BlockNo::new(slab_start));
        let _ = root.encode_into(buf, true);
    }
}

/// Direct C-ABI export replacing `sift_fsm_list_page_ok` (`src/core/f2/fsm/lists.c`).
///
/// # Safety
/// `page` must point to a readable `SIFT_RS_BLCKSZ`-byte page buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_list_page_ok(page: *const u8, size_class: u16) -> bool {
    // SAFETY: caller provides a readable BLCKSZ page buffer.
    let Ok(buf) = (unsafe { page_ref(page, "sift_fsm_list_page_ok") }) else {
        return false;
    };
    FsmListPage::decode(buf, size_class).is_ok()
}

/// Direct C-ABI export replacing `sift_fsm_slab_insert` (`src/core/f2/fsm/slab.c`).
///
/// # Safety
/// `t` must have room for `t.nslabs + 1` `SiftFsmSlab` entries following the header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_slab_insert(
    t: *mut CSiftFsmSlabTableHdr,
    start: u32,
    nblocks: u32,
) -> *mut SiftFsmSlab {
    if t.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `t` has capacity for `nslabs + 1` slabs.
    unsafe {
        let n = (*t).nslabs as usize;
        let base = t.add(1).cast::<SiftFsmSlab>();
        let mut at = n;
        while at > 1 && (*base.add(at - 1)).start > start {
            at -= 1;
        }
        if n > at {
            ptr::copy(base.add(at), base.add(at + 1), n - at);
        }
        let Ok(init) = slab_init(BlockNo::new(start), nblocks) else {
            return ptr::null_mut();
        };
        *base.add(at) = init;
        (*t).nslabs = (n + 1) as u32;
        base.add(at)
    }
}

/// Direct C-ABI export replacing `sift_fsm_slab_used` (`src/core/f2/fsm/slab.c`).
///
/// # Safety
/// `s` must point to a valid `SiftFsmSlab`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_slab_used(s: *const SiftFsmSlab) -> u32 {
    // SAFETY: caller passes a valid `SiftFsmSlab` (or null).
    match unsafe { s.as_ref() } {
        Some(slab) => slab_used_count(slab),
        None => 0,
    }
}

/// Direct C-ABI export replacing `sift_fsm_quarantine_note` (`src/core/f2/fsm/quarantine.c`).
///
/// # Safety
/// `v2` must point to a writable `SiftFsmRootV2`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_quarantine_note(v2: *mut SiftFsmRootV2, xid: u64) {
    // SAFETY: caller passes a valid writable `SiftFsmRootV2`.
    if let Some(root_v2) = unsafe { v2.as_mut() } {
        quarantine_note(root_v2, xid);
    }
}

/// Direct C-ABI export replacing `sift_fsm_queue_summarize` (`src/core/f2/fsm/quarantine.c`).
///
/// # Safety
/// `p` must point to a valid `SiftFsmPageData` with `nentries` trailing extents
/// (and trailing `SiftQueueDirectory` if `SIFT_FSM_PAGE_DIRECTORY` is set).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_queue_summarize(p: *mut u8) {
    if p.is_null() {
        return;
    }
    // SAFETY: `p` points to a valid `SiftFsmPageData` inside an 8 KiB page payload.
    unsafe {
        let flags = ptr::read_unaligned(p.add(4).cast::<u16>());
        let nentries = ptr::read_unaligned(p.add(12).cast::<u32>()) as usize;
        let ext_base = p.add(24).cast::<SiftFsmExtent>();
        let exts = slice::from_raw_parts(ext_base, nentries);
        let (pad, min_xid) = summarize_queue_extents(exts);
        ptr::write_unaligned(p.add(20).cast::<u32>(), pad);
        if (flags & SIFT_FSM_PAGE_DIRECTORY) != 0 {
            let dir_ptr = ext_base.add(nentries).cast::<SiftQueueDirectory>();
            ptr::write_unaligned(dir_ptr.cast::<u64>(), min_xid);
        }
    }
}

/// Direct C-ABI export replacing `sift_fsm_tail_enough` (`src/core/f2/fsm/shrink.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_fsm_tail_enough(blocks: u64, total: u32, relocated: bool) -> bool {
    tail_enough(blocks, total, relocated)
}

/// Direct C-ABI export replacing `sift_fsm_tail_coarse_eligible` (`src/core/f2/fsm/shrink.c`).
///
/// # Safety
/// `coarse` must point to a valid `SiftTailCoarse`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_tail_coarse_eligible(
    coarse: *const CSiftTailCoarse,
    hw: u32,
    relocated: bool,
) -> bool {
    // SAFETY: caller passes a valid `SiftTailCoarse` (or null).
    let Some(c) = (unsafe { coarse.as_ref() }) else {
        return false;
    };
    let tc = TailCoarse {
        reusable: c.reusable,
        quarantine: c.quarantine,
        meta_free: c.meta_free,
        struct_pending: c.struct_pending,
        beyond_hw: c.beyond_hw,
        total: c.total,
    };
    tc.eligible(hw, relocated)
}

/// Live `release_guard_check_batch` backed by `sift-f2-fsm`.
///
/// # Safety
/// `ext` must point to `n` readable `CSiftExtent`s when `n > 0`; `err` null or writable.
pub unsafe extern "C" fn sift_rs_fsm_release_guard_check_batch(
    ext: *const CSiftExtent,
    n: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if n <= 0 {
            return Ok(());
        }
        if ext.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_release_guard_check_batch: ext pointer must not be null"
                    .to_owned(),
            });
        }
        // SAFETY: caller guarantees `ext` has `n` readable entries.
        let slice = unsafe { slice::from_raw_parts(ext, n as usize) };
        let mut ranges = Vec::with_capacity(slice.len());
        for e in slice {
            if e.nblocks == 0 {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "A release of {} blocks at block {} is not a range of blocks that can be freed.",
                        e.nblocks, e.start
                    ),
                    detail: String::new(),
                });
            }
            let r = ExtentRange::new(BlockNo::new(e.start), e.nblocks).map_err(|_| {
                SiftError::CorruptIndex {
                    msg: format!(
                        "A release of {} blocks at block {} is not a range of blocks that can be freed.",
                        e.nblocks, e.start
                    ),
                    detail: String::new(),
                }
            })?;
            ranges.push(r);
        }
        release_guard_check_batch(&ranges)
    })
}

/// Coalesces `in_ext[0..n]` into sorted non-overlapping runs and cuts them into
/// power-of-two size-class extents written into `out_ext[0..out_cap]`.
///
/// # Safety
/// `in_ext` holds `n` readable `SiftFsmExtent`s; `out_ext` holds `out_cap` writable slots;
/// `out_n` and `err` are valid output pointers.
pub unsafe extern "C" fn sift_rs_fsm_coalesce_and_cut(
    in_ext: *const SiftFsmExtent,
    n: usize,
    out_ext: *mut SiftFsmExtent,
    out_cap: usize,
    out_n: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_n.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_coalesce_and_cut: out_n must not be null".to_owned(),
            });
        }
        if n == 0 {
            // SAFETY: `out_n` is non-null and writable.
            unsafe { *out_n = 0 };
            return Ok(());
        }
        if in_ext.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_fsm_coalesce_and_cut: in_ext must not be null".to_owned(),
            });
        }
        // SAFETY: caller guarantees `in_ext` has `n` readable entries.
        let src = unsafe { slice::from_raw_parts(in_ext, n) };
        let mut ranges = Vec::with_capacity(n);
        for e in src {
            if e.nblocks > 0 {
                ranges.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
            }
        }
        let runs = coalesce_extents(ranges)?;
        let mut pieces: Vec<SiftFsmExtent> = Vec::new();
        for run in runs {
            for (cls, blk) in cut_into_classes(run) {
                pieces.push(SiftFsmExtent {
                    start: blk.start.as_u32(),
                    nblocks: 1u32 << cls,
                    fence: INVALID_FULL_XID,
                });
            }
        }
        // SAFETY: `out_n` is non-null and writable.
        unsafe { *out_n = pieces.len() };
        if pieces.len() > out_cap {
            return Err(SiftError::Range {
                msg: format!(
                    "coalesced piece count {} exceeds output capacity {}",
                    pieces.len(),
                    out_cap
                ),
            });
        }
        if !pieces.is_empty() {
            if out_ext.is_null() {
                return Err(SiftError::InvalidParam {
                    msg: "sift_rs_fsm_coalesce_and_cut: out_ext must not be null".to_owned(),
                });
            }
            // SAFETY: `out_ext` has capacity `out_cap >= pieces.len()`.
            unsafe {
                ptr::copy_nonoverlapping(pieces.as_ptr(), out_ext, pieces.len());
            }
        }
        Ok(())
    })
}
