//! C-ABI FFI exports for Format 2 row state verdicts & sysattr resolution
//! (`src/table/f2/row/state.h`), replacing `src/table/f2/row/state.c`.
//! Backed by `sift-table-f2::row`.

use core::ffi::c_int;
use sift_abi::xid::xid_is_normal;

use sift_table_f2::row::SIFT_MOVED_PARTITIONS_TID;

/// C-ABI mirror of `SiftRowState` in `src/table/f2/row/state.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftRowStateC {
    pub found: bool,
    pub xmin: u32,
    pub cmin: u32,
    pub xmax: u32,
    pub cmax: u32,
    pub has_succ: bool,
    pub succ: u64,
    pub part_id: u64,
}

/// PostgreSQL `TM_Result` discriminant constants (`access/tableam.h`).
pub const PG_TM_OK: c_int = 0;
pub const PG_TM_INVISIBLE: c_int = 1;
pub const PG_TM_SELF_MODIFIED: c_int = 2;
pub const PG_TM_UPDATED: c_int = 3;
pub const PG_TM_DELETED: c_int = 4;
pub const PG_TM_BEING_MODIFIED: c_int = 5;

#[inline]
const fn xid_is_valid(xid: u32) -> bool {
    xid != 0
}

/// Pure MVCC verdict matching `sift_row_state_result` (`src/table/f2/row/state.c`).
///
/// The C host evaluates PG's transaction-status predicates (`xmin_is_cur`,
/// `xmin_in_prog`, `xmin_committed`, `xmax_is_cur`, `xmax_in_prog`) before calling
/// in so ZERO PostgreSQL `longjmp` ever crosses a Rust stack frame.
///
/// # Safety
/// `rs`, `out_xmax`, `out_cmax`, `out_ctid` must be valid pointers.
pub(crate) unsafe fn sift_rs_row_state_judge(
    rs: *const SiftRowStateC,
    cid: u32,
    tid: u64,
    xmin_is_cur: bool,
    xmin_in_prog: bool,
    xmin_committed: bool,
    xmax_is_cur: bool,
    xmax_in_prog: bool,
    out_xmax: *mut u32,
    out_cmax: *mut u32,
    out_ctid: *mut u64,
) -> c_int {
    if rs.is_null() {
        return PG_TM_DELETED;
    }
    // SAFETY: caller guarantees valid `rs`.
    let s = unsafe { *rs };
    if !s.found {
        return PG_TM_DELETED;
    }
    if xid_is_normal(s.xmin) {
        let invisible = if xmin_is_cur {
            s.cmin >= cid
        } else {
            xmin_in_prog || !xmin_committed
        };
        if invisible {
            return PG_TM_INVISIBLE;
        }
    }
    if !xid_is_valid(s.xmax) {
        return PG_TM_OK;
    }
    if !out_xmax.is_null() {
        // SAFETY: caller guarantees writable pointer.
        unsafe { *out_xmax = s.xmax };
    }
    if !out_cmax.is_null() {
        // SAFETY: caller guarantees writable pointer.
        unsafe { *out_cmax = s.cmax };
    }
    if xmax_is_cur {
        return if s.cmax >= cid {
            PG_TM_SELF_MODIFIED
        } else {
            PG_TM_INVISIBLE
        };
    }
    if xmax_in_prog {
        return PG_TM_BEING_MODIFIED;
    }
    if s.has_succ {
        if !out_ctid.is_null() {
            // SAFETY: caller guarantees writable pointer.
            unsafe { *out_ctid = s.succ };
        }
        return PG_TM_UPDATED;
    }
    if !out_ctid.is_null() {
        // SAFETY: caller guarantees writable pointer.
        unsafe { *out_ctid = tid };
    }
    PG_TM_DELETED
}

/// Finalizes system attributes (`xmin`/`cmin`/`xmax`/`cmax`) from base row state,
/// active row-lock peek, and column-delta writer summary (`sift_row_sysattr_read`).
///
/// # Safety
/// `rs` must be a valid writable pointer to `SiftRowStateC`.
pub(crate) unsafe fn sift_rs_row_sysattr_finalize(
    rs: *mut SiftRowStateC,
    held_locker: u32,
    seen_found: bool,
    seen_xid: u32,
    seen_cid: u32,
    newest_found: bool,
    newest_xid: u32,
    newest_cid: u32,
) {
    if rs.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid writable `rs`.
    let s = unsafe { &mut *rs };
    if seen_found {
        s.xmin = seen_xid;
        s.cmin = seen_cid;
    }
    if xid_is_valid(s.xmax) {
        return;
    }
    if !newest_found {
        s.xmax = held_locker;
    } else if !seen_found || seen_xid != newest_xid || seen_cid != newest_cid {
        s.xmax = newest_xid;
        s.cmax = newest_cid;
    }
}

/// Applies the visible column-delta writer onto `base` (`sift_row_version_at`).
///
/// # Safety
/// `rs` must be a valid writable pointer to `SiftRowStateC`.
pub(crate) unsafe fn sift_rs_row_version_apply(
    rs: *mut SiftRowStateC,
    seen_found: bool,
    seen_xid: u32,
    seen_cid: u32,
) {
    if rs.is_null() || !seen_found {
        return;
    }
    // SAFETY: caller guarantees valid writable `rs`.
    let s = unsafe { &mut *rs };
    s.xmin = seen_xid;
    s.cmin = seen_cid;
}

/// Returns true when `succ` is a followable successor TID (not `SIFT_MOVED_PARTITIONS_TID`).
pub(crate) fn sift_rs_row_succ_followable(has_succ: bool, succ: u64) -> bool {
    has_succ && succ != SIFT_MOVED_PARTITIONS_TID
}
