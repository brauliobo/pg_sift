//! Per-row MVCC state (`SiftRowState`) and modification verdicts (`src/table/f2/row/state.{h,c}`).

use sift_f2_l0::{FROZEN_XID, INVALID_XID, MvccSnapshot, XidOracle, XidStatus, xid_is_valid};

/// Sentinel successor TID meaning a row moved to another partition (`SIFT_MOVED_PARTITIONS_TID`).
pub const SIFT_MOVED_PARTITIONS_TID: u64 = (0xFFFF_FFFF_u64 << 16) | 0xFFFD;

/// PostgreSQL-compatible tuple modification outcome (`TM_Result`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum TmResult {
    Ok,
    Invisible,
    SelfModified,
    Updated,
    Deleted,
    BeingModified,
    WouldBlock,
}

/// PostgreSQL-compatible failure metadata (`TM_FailureData`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TmFailureData {
    pub ctid: u64,
    pub xmax: u32,
    pub cmax: u32,
    pub traversed: bool,
}

/// Authoritative row transaction state (`SiftRowState`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftRowState {
    pub found: bool,
    pub xmin: u32,
    pub cmin: u32,
    pub xmax: u32,
    pub cmax: u32,
    pub has_succ: bool,
    pub succ: u64,
    pub part_id: u64,
}

/// Judges whether a statement `(cur_xid, cid)` may lock/modify a row whose
/// current on-disk/staged state is `rs` (`sift_row_state_result`).
pub fn row_state_result<O: XidOracle + ?Sized>(
    rs: &SiftRowState,
    cur_xid: u32,
    cid: u32,
    tid: u64,
    oracle: &O,
) -> (TmResult, TmFailureData) {
    let mut tmfd = TmFailureData {
        ctid: tid,
        ..TmFailureData::default()
    };
    if !rs.found {
        return (TmResult::Invisible, tmfd);
    }
    if xid_is_valid(rs.xmin) && rs.xmin != FROZEN_XID {
        if rs.xmin == cur_xid {
            if rs.cmin >= cid {
                tmfd.xmax = rs.xmin;
                tmfd.cmax = rs.cmin;
                return (TmResult::SelfModified, tmfd);
            }
        } else if !oracle.is_committed(rs.xmin) {
            return (TmResult::Invisible, tmfd);
        }
    }

    if !xid_is_valid(rs.xmax) {
        return (TmResult::Ok, tmfd);
    }
    if rs.xmax == cur_xid {
        if rs.cmax >= cid {
            tmfd.xmax = rs.xmax;
            tmfd.cmax = rs.cmax;
            if rs.has_succ {
                tmfd.ctid = rs.succ;
            }
            return (TmResult::SelfModified, tmfd);
        }
        return (TmResult::Ok, tmfd);
    }

    match oracle.status(rs.xmax) {
        XidStatus::Aborted => (TmResult::Ok, tmfd),
        XidStatus::InProgress => {
            tmfd.xmax = rs.xmax;
            tmfd.cmax = rs.cmax;
            (TmResult::BeingModified, tmfd)
        }
        XidStatus::Committed => {
            tmfd.xmax = rs.xmax;
            tmfd.cmax = rs.cmax;
            if rs.has_succ {
                tmfd.ctid = rs.succ;
                (TmResult::Updated, tmfd)
            } else {
                (TmResult::Deleted, tmfd)
            }
        }
    }
}

/// Applies visible column-delta writers `(xmin, cid)` on top of `base` to yield
/// the effective `SiftRowState` seen by `snap` (`sift_row_version_at`).
pub fn row_version_with_deltas<O: XidOracle + ?Sized>(
    mut base: SiftRowState,
    deltas: &[(u32, u32)],
    snap: &MvccSnapshot,
    oracle: &O,
) -> SiftRowState {
    for &(dxid, dcid) in deltas {
        if snap.sees_xid(dxid, dcid, oracle) {
            base.xmin = dxid;
            base.cmin = dcid;
        } else if !oracle.is_aborted(dxid) && base.xmax == INVALID_XID {
            base.xmax = dxid;
            base.cmax = dcid;
        }
    }
    base
}

/// Returns true if a row is dead to every active snapshot older than `oldest_fxid`
/// (`sift_row_dead_to_all`), returning its deleter XID when dead.
pub fn row_dead_to_all<O: XidOracle + ?Sized>(
    rs: &SiftRowState,
    oldest_fxid: u64,
    oracle: &O,
) -> Option<u32> {
    if !rs.found {
        return None;
    }
    if xid_is_valid(rs.xmin) && oracle.is_aborted(rs.xmin) {
        return Some(rs.xmin);
    }
    if xid_is_valid(rs.xmax) && oracle.is_committed(rs.xmax) {
        let fx = oracle.full_xid(rs.xmax);
        if fx != 0 && fx < oldest_fxid {
            return Some(rs.xmax);
        }
    }
    None
}
