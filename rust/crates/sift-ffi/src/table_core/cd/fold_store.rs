//! Thin C-ABI FFI shim backing `src/table/f2/col_delta/fold_store.h` with
//! `#![forbid(unsafe_code)]` `sift_table_f2::col_delta::fold_btree::FoldBTree`
//! and `c_host::sift_host_buffile_*`.

use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostBufFile, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_table_f2::col_delta::chain_ops::PlacedRow;
use sift_table_f2::col_delta::fold_btree::{FOLD_PAGE_WIRE_BYTES, FoldBTree, FoldSpillBackend};

use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact,
    sift_host_buffile_seek, sift_host_buffile_write, sift_host_mem_budget_bytes,
};
use crate::ffi_guard;

use crate::guard::{opt_slice, opt_slice_mut};
use crate::table_core::cd::bridge::CPlaced;
use crate::table_core::common::host_call;
use crate::table_core::common::host_err;

struct PgFoldSpill {
    file: *mut HostBufFile,
}

impl Drop for PgFoldSpill {
    fn drop(&mut self) {
        if !self.file.is_null() {
            // SAFETY: closes temp `BufFile` created by `sift_host_buffile_create_temp`.
            unsafe { sift_host_buffile_close(self.file) };
            self.file = ptr::null_mut();
        }
    }
}

impl PgFoldSpill {
    fn ensure_file(&mut self) -> Result<*mut HostBufFile, SiftError> {
        if self.file.is_null() {
            let mut f: *mut HostBufFile = ptr::null_mut();
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: creates PG temp BufFile under `SIFT_HOST_TRY`.
            let st = unsafe { sift_host_buffile_create_temp(false, &mut f, &mut eb) };
            if st != SiftStatus::Ok || f.is_null() {
                return Err(host_err(st, &eb));
            }
            self.file = f;
        }
        Ok(self.file)
    }

    fn seek(&mut self, f: *mut HostBufFile, spill_idx: u32) -> Result<(), SiftError> {
        let off = (spill_idx as i64) * (FOLD_PAGE_WIRE_BYTES as i64);
        // SAFETY: seeks PG BufFile under `SIFT_HOST_TRY`.
        host_call(|eb| unsafe { sift_host_buffile_seek(f, 0, off, 0, eb) })?;
        Ok(())
    }
}

impl FoldSpillBackend for PgFoldSpill {
    fn write_page(&mut self, spill_idx: u32, raw: &[u8]) -> Result<(), SiftError> {
        let f = self.ensure_file()?;
        self.seek(f, spill_idx)?;
        // SAFETY: writes `raw` bytes to PG BufFile under `SIFT_HOST_TRY`.
        host_call(|eb| unsafe { sift_host_buffile_write(f, raw.as_ptr(), raw.len(), eb) })?;
        Ok(())
    }

    fn read_page(&mut self, spill_idx: u32, raw: &mut [u8]) -> Result<(), SiftError> {
        let f = self.ensure_file()?;
        self.seek(f, spill_idx)?;
        // SAFETY: reads `raw.len()` bytes from PG BufFile under `SIFT_HOST_TRY`.
        host_call(|eb| unsafe {
            sift_host_buffile_read_exact(f, raw.as_mut_ptr(), raw.len(), eb)
        })?;
        Ok(())
    }
}

type PgFoldStore = FoldBTree<PgFoldSpill>;

/// Allocates a new Rust-backed `FoldBTree` handle sized from `SIFT_BUDGET_MAINT_MEM as u8`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_fold_store_new() -> *mut c_void {
    // SAFETY: queries maintenance memory budget.
    let slice = unsafe { sift_host_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM as u8, 1, 1) } / 16;
    let cap = (slice / SIFT_RS_BLCKSZ).clamp(1, 256) as u32;
    Box::into_raw(Box::new(PgFoldStore::new(
        cap,
        PgFoldSpill {
            file: ptr::null_mut(),
        },
    )))
    .cast::<c_void>()
}

/// Page searches and splits of a fold store since it was made.
///
/// # Safety
/// `ptr` must be null or a live fold store; the outputs must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_fold_store_visits(
    ptr: *const c_void,
    searches: *mut u64,
    splits: *mut u64,
) {
    // SAFETY: the caller's contract.
    let store = unsafe { ptr.cast::<PgFoldStore>().as_ref() };
    let (found, split) = store.map_or((0, 0), |s| (s.searches, s.splits));
    // SAFETY: the caller's contract.
    unsafe { (*searches, *splits) = (found, split) };
}

/// Drops a `FoldBTree` handle and closes any spill `BufFile`.
///
/// # Safety
/// `ptr` must be null or returned by `sift_rs_fold_store_new` and not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_fold_store_free(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was allocated by `Box::into_raw` in `sift_rs_fold_store_new`.
        let _ = unsafe { Box::from_raw(ptr.cast::<PgFoldStore>()) };
    }
}

/// Inserts `tid` into the fold store want-set; sets `*added_out = true` if new.
///
/// # Safety
/// `ptr` and `added_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_fold_store_want_add(
    ptr: *mut c_void,
    tid: u64,
    added_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `ptr` is a valid `PgFoldStore` handle.
        let Some(store) = (unsafe { ptr.cast::<PgFoldStore>().as_mut() }) else {
            return Ok(());
        };
        let added = store.want_add(tid)?;
        if !added_out.is_null() {
            // SAFETY: `added_out` is writable.
            unsafe { *added_out = added };
        }
        Ok(())
    })
}

/// Looks up the placed `(part_gen, granule_id, row)` for `tid`.
///
/// # Safety
/// `ptr` and output pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_fold_store_lookup(
    ptr: *mut c_void,
    tid: u64,
    pg_out: *mut u64,
    g_out: *mut u32,
    r_out: *mut u16,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `ptr` and output pointers are valid.
        let Some(store) = (unsafe { ptr.cast::<PgFoldStore>().as_mut() }) else {
            if !found_out.is_null() {
                // SAFETY: `found_out` is writable when non-null.
                unsafe { *found_out = false };
            }
            return Ok(());
        };
        let res = store.lookup_placed(tid)?;
        // SAFETY: output pointers are writable per caller contract.
        unsafe {
            match res {
                Some((pg, g, r)) => {
                    *pg_out = pg;
                    *g_out = g;
                    *r_out = r;
                    *found_out = true;
                }
                None => *found_out = false,
            }
        }
        Ok(())
    })
}

/// Copies sorted `want` keys of leaf `leaf_id` into `want_out[0..cap]` and writes `*n_out` and `*next_out`.
///
/// # Safety
/// `ptr`, `want_out`, `n_out`, and `next_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_fold_store_leaf_keys(
    ptr: *mut c_void,
    leaf_id: u32,
    want_out: *mut u64,
    cap: c_int,
    n_out: *mut c_int,
    next_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `ptr` is valid and `want_out` has `cap` writable elements.
        let (Some(store), dst) = (unsafe {
            (
                ptr.cast::<PgFoldStore>().as_mut(),
                opt_slice_mut(want_out, cap.max(0) as usize),
            )
        }) else {
            return Ok(());
        };
        let (keys, next) = store.leaf_keys(leaf_id)?;
        let n = keys.len().min(dst.len());
        dst[..n].copy_from_slice(&keys[..n]);
        // SAFETY: `n_out` and `next_out` are writable.
        unsafe {
            *n_out = n as c_int;
            *next_out = next;
        }
        Ok(())
    })
}

fn placed_row(p: &CPlaced) -> PlacedRow {
    PlacedRow {
        tid: p.tid,
        part_gen: p.part_gen,
        granule_id: p.granule_id,
        row: p.row,
    }
}

/// Resolves `placed[0..nplaced]` against leaf `leaf_id`, updates leaf entries, and sets `*twice_out`.
///
/// # Safety
/// `ptr`, `placed`, and `twice_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_fold_store_leaf_apply(
    ptr: *mut c_void,
    leaf_id: u32,
    placed: *const CPlaced,
    nplaced: c_int,
    twice_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `ptr` is valid and `placed` has `nplaced` readable elements.
        let (Some(store), raw) = (unsafe {
            (
                ptr.cast::<PgFoldStore>().as_mut(),
                opt_slice(placed, nplaced.max(0) as usize),
            )
        }) else {
            return Ok(());
        };
        let mut rows: Vec<PlacedRow> = raw.iter().map(placed_row).collect();
        let twice = store.leaf_apply_placed(leaf_id, &mut rows)?;
        // SAFETY: `twice_out` is writable.
        unsafe { *twice_out = twice };
        Ok(())
    })
}
