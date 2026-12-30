//! Row-state sentinel constants and MVCC row-state judgment (`src/table/f2/row/state.h`).

use core::ffi::c_int;
use sift_abi::xid::xid_is_normal;

/// Sentinel successor TID meaning a row moved to another partition (`SIFT_MOVED_PARTITIONS_TID`).
pub const SIFT_MOVED_PARTITIONS_TID: u64 = (0xFFFF_FFFF_u64 << 16) | 0xFFFD;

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

#[derive(Debug)]
pub struct SiftRsRowStateJudgeArgs<'a0, 'a1, 'a2, 'a3> {
    pub rs: &'a0 SiftRowStateC,
    pub cid: u32,
    pub tid: u64,
    pub xmin_is_cur: bool,
    pub xmin_in_prog: bool,
    pub xmin_committed: bool,
    pub xmax_is_cur: bool,
    pub xmax_in_prog: bool,
    pub out_xmax: &'a1 mut u32,
    pub out_cmax: &'a2 mut u32,
    pub out_ctid: &'a3 mut u64,
}

pub fn sift_rs_row_state_judge(
    SiftRsRowStateJudgeArgs {
        rs,
        cid,
        tid,
        xmin_is_cur,
        xmin_in_prog,
        xmin_committed,
        xmax_is_cur,
        xmax_in_prog,
        out_xmax,
        out_cmax,
        out_ctid,
    }: SiftRsRowStateJudgeArgs<'_, '_, '_, '_>,
) -> c_int {
    let s = *rs;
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
    *out_xmax = s.xmax;
    *out_cmax = s.cmax;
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
        *out_ctid = s.succ;
        return PG_TM_UPDATED;
    }
    *out_ctid = tid;
    PG_TM_DELETED
}

#[derive(Debug)]
pub struct SiftRsRowSysattrFinalizeArgs<'a0> {
    pub s: &'a0 mut SiftRowStateC,
    pub held_locker: u32,
    pub seen_found: bool,
    pub seen_xid: u32,
    pub seen_cid: u32,
    pub newest_found: bool,
    pub newest_xid: u32,
    pub newest_cid: u32,
}

pub fn sift_rs_row_sysattr_finalize(
    SiftRsRowSysattrFinalizeArgs {
        s,
        held_locker,
        seen_found,
        seen_xid,
        seen_cid,
        newest_found,
        newest_xid,
        newest_cid,
    }: SiftRsRowSysattrFinalizeArgs<'_>,
) {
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

pub fn sift_rs_row_version_apply(
    s: &mut SiftRowStateC,
    seen_found: bool,
    seen_xid: u32,
    seen_cid: u32,
) {
    if !seen_found {
        return;
    }
    s.xmin = seen_xid;
    s.cmin = seen_cid;
}

pub fn sift_rs_row_succ_followable(has_succ: bool, succ: u64) -> bool {
    has_succ && succ != SIFT_MOVED_PARTITIONS_TID
}
