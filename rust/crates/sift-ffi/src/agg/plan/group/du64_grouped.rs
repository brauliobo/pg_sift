//! Thin C-ABI FFI bridge for grouped `SiftDu64G` (`src/agg/distinct/u64.h`),
//! backed by `#![forbid(unsafe_code)]` `sift_planner::distinct_du64g::Du64GCore`.

use core::ffi::c_void;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::check_interrupts;
use sift_planner::distinct_du64g::Du64GCore;
use sift_planner::distinct_u64::{SiftDuStats, du64_pair_hash};

use crate::agg::plan::common::c_slice;
use crate::agg::plan::common::req_mut;
use crate::c_host::CAbiHost;
use crate::ffi_guard;

/// Opaque FFI handle wrapping `Du64GCore`.
#[derive(Debug)]
pub struct SiftRsDu64G(pub(crate) Du64GCore);

/// Creates a new `SiftRsDu64G`.
pub extern "C" fn sift_rs_du64g_create(budget_bytes: u64, radix_cap: u64) -> *mut SiftRsDu64G {
    Box::into_raw(Box::new(SiftRsDu64G(Du64GCore::new(
        budget_bytes,
        radix_cap,
    ))))
}

/// Drops a `SiftRsDu64G`.
///
/// # Safety
/// `d` must be null or returned by `sift_rs_du64g_create` and not yet dropped.
pub unsafe extern "C" fn sift_rs_du64g_drop(d: *mut c_void) {
    if !d.is_null() {
        // SAFETY: `d` was allocated via `Box::into_raw`.
        unsafe { drop(Box::from_raw(d.cast::<SiftRsDu64G>())) };
    }
}

/// Updates the byte budget of `d` (`sift_du64g_set_budget`).
///
/// # Safety
/// `d` must be a valid mutable `SiftRsDu64G`.
pub unsafe extern "C" fn sift_rs_du64g_set_budget(d: *mut SiftRsDu64G, budget_bytes: u64) {
    // SAFETY: caller passes valid handle.
    if let Some(set) = unsafe { d.as_mut() } {
        set.0.set_budget(budget_bytes);
    }
}

/// Returns resident bytes tracked by `d` (`sift_du64g_bytes`).
///
/// # Safety
/// `d` must be a valid readable `SiftRsDu64G`.
pub unsafe extern "C" fn sift_rs_du64g_bytes(d: *const SiftRsDu64G) -> u64 {
    // SAFETY: caller passes valid handle.
    unsafe { d.as_ref() }.map_or(0, |s| s.0.bytes())
}

/// Adds one `(gid, value)` pair (`sift_du64g_add`).
///
/// # Safety
/// `d` must be valid; `stats` must be null or a valid writable `SiftDuStats`.
pub unsafe extern "C" fn sift_rs_du64g_add(
    d: *mut SiftRsDu64G,
    gid: u32,
    value: u64,
    stats: *mut SiftDuStats,
) -> bool {
    // SAFETY: caller passes valid `d` and optional `stats`.
    let (Some(set), st) = (unsafe { d.as_mut() }, unsafe { stats.as_mut() }) else {
        return false;
    };
    set.0.put_one(gid, value, du64_pair_hash(value, gid), st)
}

/// Adds a batch of `n` `(gids[i], vals[i])` pairs, checking interrupts every 256 pairs.
///
/// # Safety
/// `d`, `done_out` valid; `gids`/`vals` hold `n` elements when `n > 0`;
/// `stats` null or writable; `err` null or writable `SiftErrBuf`.
pub unsafe extern "C" fn sift_rs_du64g_add_batch(
    d: *mut SiftRsDu64G,
    gids: *const u32,
    vals: *const u64,
    n: u32,
    stats: *mut SiftDuStats,
    done_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid handles and slices for `n` items.
        let (set, done_slot, gs, vs, mut st) = unsafe {
            (
                req_mut(d, "sift_rs_du64g_add_batch")?,
                req_mut(done_out, "sift_rs_du64g_add_batch: done_out")?,
                c_slice(gids, n as usize),
                c_slice(vals, n as usize),
                stats.as_mut(),
            )
        };
        if gs.is_empty() || vs.is_empty() {
            *done_slot = 0;
            return Ok(());
        }
        let host = CAbiHost;
        for (i, (&g, &v)) in gs.iter().zip(vs.iter()).enumerate() {
            if (i & 255) == 0 {
                check_interrupts(&host)?;
            }
            if !set.0.put_one(g, v, du64_pair_hash(v, g), st.as_deref_mut()) {
                *done_slot = i as u32;
                return Ok(());
            }
        }
        *done_slot = n;
        Ok(())
    })
}

/// Finalizes radix buckets and builds per-group counts before `sift_rs_du64g_groups_next`.
///
/// # Safety
/// `d` valid; `stats` null or writable; `err` null or writable `SiftErrBuf`.
pub unsafe extern "C" fn sift_rs_du64g_groups_prepare(
    d: *mut SiftRsDu64G,
    final_scratch_limit: u64,
    stats: *mut SiftDuStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid handle and optional stats.
        let (set, st) = unsafe { (req_mut(d, "sift_rs_du64g_groups_prepare")?, stats.as_mut()) };
        let host = CAbiHost;
        set.0
            .prepare_groups(final_scratch_limit, st, || check_interrupts(&host))
    })
}

/// Shared cursor-next helper for `(gid, val_or_cnt)` FFI iterators.
///
/// # Safety
/// All four pointers must be null or valid for their respective types.
unsafe fn cursor_next_pair(
    d: *const SiftRsDu64G,
    cursor: *mut u64,
    gid_out: *mut u32,
    second_out: *mut u64,
    next_fn: impl FnOnce(&Du64GCore, &mut u64) -> Option<(u32, u64)>,
) -> bool {
    // SAFETY: caller passes valid pointers (or null, guarded here).
    let (Some(set), Some(cur), Some(gout), Some(sout)) = (unsafe {
        (
            d.as_ref(),
            cursor.as_mut(),
            gid_out.as_mut(),
            second_out.as_mut(),
        )
    }) else {
        return false;
    };
    if let Some((g, v)) = next_fn(&set.0, cur) {
        *gout = g;
        *sout = v;
        true
    } else {
        false
    }
}

/// Cursor iteration yielding non-zero `(gid, count)` pairs (`sift_du64g_groups`).
///
/// # Safety
/// `d`, `cursor`, `gid_out`, `cnt_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_du64g_groups_next(
    d: *const SiftRsDu64G,
    cursor: *mut u64,
    gid_out: *mut u32,
    cnt_out: *mut u64,
) -> bool {
    // SAFETY: caller guarantees valid pointers.
    unsafe { cursor_next_pair(d, cursor, gid_out, cnt_out, Du64GCore::groups_next) }
}

/// Finalizes radix buckets before `sift_rs_du64g_pairs_next`.
///
/// # Safety
/// `d` valid; `stats` null or writable; `err` null or writable `SiftErrBuf`.
pub unsafe extern "C" fn sift_rs_du64g_pairs_prepare(
    d: *mut SiftRsDu64G,
    final_scratch_limit: u64,
    stats: *mut SiftDuStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid handle and optional stats.
        let (set, st) = unsafe { (req_mut(d, "sift_rs_du64g_pairs_prepare")?, stats.as_mut()) };
        let host = CAbiHost;
        set.0
            .prepare_pairs(final_scratch_limit, st, || check_interrupts(&host))
    })
}

/// Cursor iteration yielding `(gid, val)` pairs (`sift_du64g_pairs`).
///
/// # Safety
/// `d`, `cursor`, `gid_out`, `val_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_du64g_pairs_next(
    d: *const SiftRsDu64G,
    cursor: *mut u64,
    gid_out: *mut u32,
    val_out: *mut u64,
) -> bool {
    // SAFETY: caller guarantees valid pointers.
    unsafe { cursor_next_pair(d, cursor, gid_out, val_out, Du64GCore::pairs_next) }
}
