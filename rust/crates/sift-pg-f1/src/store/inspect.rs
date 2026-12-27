//! Live C-ABI cutover for `src/core/f1/inspect.c` (deleted), backed by `sift-f1-store`.

use crate::store::shims::sift_f1i_verify_run_try;
use core::ffi::c_void;
use core::slice;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f1_store::dir_substrate::wire::SiftSegKind;

use crate::consts::SIFT_BLCKSZ;
use crate::store::types::CSiftSegEntry;

use crate::abi::consts::SIFT_META_FAILURES_MASK;
use crate::consts::SIFT_TBL_SEG_TOMB;

/// Summary of directory segments computed in Rust for `space_directory` / `fill_f1`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1DirSummary {
    pub data_bytes: i64,
    pub l0_open: i32,
    pub l0_sealed: i32,
    pub l1_parts: i32,
    pub maint_failures: u32,
}

/// Computes `CF1DirSummary` over `segs[0..nsegs]` for `sift_directory_inspect_ops` / `sift_f1_table_inspect_ops`.
///
/// # Safety
/// When `nsegs > 0`, `segs` must point to `nsegs` readable `CSiftSegEntry` elements; `out` must be writable.
pub unsafe extern "C" fn sift_rs_f1_inspect_dir_summary(
    segs: *const CSiftSegEntry,
    nsegs: i32,
    meta_flags: u32,
    is_table: bool,
    out: *mut CF1DirSummary,
) {
    let mut sum = CF1DirSummary {
        maint_failures: if is_table {
            0
        } else {
            meta_flags & SIFT_META_FAILURES_MASK
        },
        ..CF1DirSummary::default()
    };
    if nsegs > 0 && !segs.is_null() {
        // SAFETY: `segs` holds `nsegs` readable entries.
        let slice = unsafe { slice::from_raw_parts(segs, nsegs as usize) };
        for e in slice {
            if is_table && (e.flags & SIFT_TBL_SEG_TOMB) != 0 {
                continue;
            }
            if e.kind == SiftSegKind::Immutable as u8 {
                sum.data_bytes += e.bytes as i64;
                sum.l1_parts += 1;
            } else if e.kind == SiftSegKind::WbufSealed as u8 {
                sum.l0_sealed += 1;
            } else if e.kind == SiftSegKind::WbufOpen as u8 {
                sum.l0_open += 1;
            }
        }
    }
    // SAFETY: `out` is writable.
    unsafe { *out = sum };
}

/// Computes `progress_total` count of `SIFT_SEG_WBUF_SEALED` or `SIFT_SEG_IMMUTABLE` entries.
///
/// # Safety
/// When `nsegs > 0`, `segs` must point to `nsegs` readable `CSiftSegEntry` elements.
pub unsafe extern "C" fn sift_rs_f1_inspect_progress_total(
    segs: *const CSiftSegEntry,
    nsegs: i32,
    promote: bool,
) -> i64 {
    if nsegs <= 0 || segs.is_null() {
        return 0;
    }
    let want = if promote {
        SiftSegKind::WbufSealed as u8
    } else {
        SiftSegKind::Immutable as u8
    };
    // SAFETY: `segs` holds `nsegs` readable entries.
    let slice = unsafe { slice::from_raw_parts(segs, nsegs as usize) };
    slice.iter().filter(|e| e.kind == want).count() as i64
}

/// Computes `status` byte totals (`size`, `free_bytes`, `meta_bytes`) for `fill_f1`.
///
/// # Safety
/// Output pointers must be null or valid writable pointers.
pub unsafe extern "C" fn sift_rs_f1_inspect_status_bytes(
    relation_blocks: i64,
    free_blocks: i64,
    data_bytes: i64,
    size_out: *mut i64,
    meta_out: *mut i64,
    used_out: *mut i64,
) {
    let size = relation_blocks * (SIFT_BLCKSZ as i64);
    let free = free_blocks * (SIFT_BLCKSZ as i64);
    let meta = (size - data_bytes - free).max(0);
    let used = size - free;
    // SAFETY: caller passes valid stack output pointers.
    unsafe {
        if !size_out.is_null() {
            *size_out = size;
        }
        if !meta_out.is_null() {
            *meta_out = meta;
        }
        if !used_out.is_null() {
            *used_out = used;
        }
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f1_verify_run`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_verify_run(
    ck: *mut c_void,
    index: *mut HostRel,
    heapallindexed: bool,
    ops: *const c_void,
    ctx: *mut c_void,
    snap_p: *mut *mut c_void,
    seg_p: *mut *const CSiftSegEntry,
    cxt_out: *mut *mut c_void,
    snap_out: *mut *mut sift_abi::HostSnap,
    errctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs diagnostic verify pipeline under SIFT_HOST_TRY.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f1i_verify_run_try(
                ck,
                index,
                heapallindexed,
                ops,
                ctx,
                snap_p,
                seg_p,
                cxt_out,
                snap_out,
                errctx,
                eb,
            )
        })
    }
}
