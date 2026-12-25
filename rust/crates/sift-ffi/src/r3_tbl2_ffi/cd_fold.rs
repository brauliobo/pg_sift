//! Live C-ABI cutover for `src/table/f2/col_delta/fold.c`.

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_tbl2_ffi::cd_gc_orch::{cdfo_fold_gens_collect_rs, cdfo_gc_run_rs, cdfo_min_xid_rs};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CFoldDensity {
    pub part_gen: u64,
    pub bytes: u64,
    pub patches: u64,
    pub remaps: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaGc {
    pub gone: bool,
    pub bytes_written: u64,
}

/// Sorts `CFoldDensity` entries in descending patch-density order (`denser_first`).
///
/// # Safety
/// `rank` must hold `n` valid entries when `n > 0`.
pub(crate) unsafe fn sift_rs_cdfo_sort_density(rank: *mut CFoldDensity, n: c_int) {
    if rank.is_null() || n <= 1 {
        return;
    }
    // SAFETY: `rank` has `n` valid elements.
    let slice = unsafe { core::slice::from_raw_parts_mut(rank, n as usize) };
    slice.sort_unstable_by(|x, y| {
        let left = (x.patches as f64) * (y.bytes as f64);
        let right = (y.patches as f64) * (x.bytes as f64);
        if left != right {
            if left > right {
                core::cmp::Ordering::Less
            } else {
                core::cmp::Ordering::Greater
            }
        } else if x.remaps != y.remaps {
            y.remaps.cmp(&x.remaps)
        } else {
            x.part_gen.cmp(&y.part_gen)
        }
    });
}

/// Entrypoint for `sift_col_delta_gc`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_col_delta_gc(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    oldest_fx: u64,
    out: *mut CSiftColDeltaGc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: runs GC orchestration directly in Rust.
        host_try(|eb| unsafe { cdfo_gc_run_rs(rel, part_id, key_lo, oldest_fx, out, eb) })?;
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_min_xid`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_col_delta_min_xid(
    rel: *mut c_void,
    entry: *const c_void,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads trail min_xid directly in Rust.
        host_try(|eb| unsafe { cdfo_min_xid_rs(rel, entry, out, eb) })?;
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_fold_gens`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_col_delta_fold_gens(
    rel: *mut c_void,
    entry: *const c_void,
    parts: *const c_void,
    nparts: c_int,
    horizon: u64,
    fold_short: bool,
    gens: *mut u64,
    ngens: c_int,
    out_ngens: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut rank: *mut CFoldDensity = core::ptr::null_mut();
        let mut nrank: c_int = 0;
        // SAFETY: collects per-part fold densities directly in Rust.
        host_try(|eb| unsafe {
            cdfo_fold_gens_collect_rs(
                rel, entry, parts, nparts, horizon, fold_short, &mut rank, &mut nrank, eb,
            )
        })?;
        let mut cur_n = ngens;
        if !rank.is_null() && nrank > 0 {
            // SAFETY: sorts `rank[0..nrank)` by patch density.
            unsafe { sift_rs_cdfo_sort_density(rank, nrank) };
            // SAFETY: `rank` has `nrank` entries.
            let slice = unsafe { core::slice::from_raw_parts(rank, nrank as usize) };
            let mut listed: std::collections::HashSet<u64> = std::collections::HashSet::new();
            for k in 0..ngens.max(0) {
                // SAFETY: `gens` has `ngens` entries.
                listed.insert(unsafe { *gens.add(k as usize) });
            }
            for d in slice {
                if (d.patches != 0 || d.remaps != 0) && listed.insert(d.part_gen) {
                    // SAFETY: `gens` has capacity for existing + `nparts`.
                    unsafe { *gens.add(cur_n as usize) = d.part_gen };
                    cur_n += 1;
                }
            }
            // SAFETY: frees temporary PG array.
            unsafe { crate::c_host::sift_host_free(rank.cast()) };
        }
        // SAFETY: caller provides writable `out_ngens`.
        unsafe { *out_ngens = cur_n };
        Ok(())
    })
}
