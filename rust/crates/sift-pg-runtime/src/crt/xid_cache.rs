use super::{CFullTransactionId, INVALID_TXID, txid_is_normal, txid_precedes};
pub(crate) use crate::crt::host::runtime::{
    sift_r3_host_has_own_xid, sift_r3_host_snap_is_mvcc, sift_r3_host_xid_foreign_status,
    sift_r3_host_xid_mvcc_status,
};
use crate::pg::externs::sift_r3_host_read_next_fxid;
pub use sift_pg_table::types::SIFT_XID_CACHE_SIZE;
const SIFT_XID_CACHE_PROBES: usize = 4;
use crate::abi::consts::{
    SIFT_H_ABORTED, SIFT_H_COMMITTED_NEW, SIFT_H_COMMITTED_OLD, SIFT_H_RUNNING,
    SIFT_XSTAT_COMMITTED,
};
use sift_abi::xid::XID_STATUS_RUNNING as SIFT_XSTAT_RUNNING;
pub use sift_pg_table::types::{CXidCache, CXidHorizonCache, CXidSlot};
#[inline]
fn slot_of(slots: &mut [CXidSlot; SIFT_XID_CACHE_SIZE], xid: u32) -> usize {
    let h = ((xid.wrapping_mul(2_654_435_761)) >> 26) as usize;
    for p in 0..SIFT_XID_CACHE_PROBES {
        let idx = (h + p) % SIFT_XID_CACHE_SIZE;
        let sx = slots[idx].xid;
        if sx == xid || sx == INVALID_TXID {
            return idx;
        }
    }
    h
}
#[inline]
fn fxid_from_allowable_at(next: u64, xid: u32) -> u64 {
    let next_xid = next as u32;
    let mut epoch = (next >> 32) as u32;
    if xid > next_xid {
        epoch = epoch.wrapping_sub(1);
    }
    (u64::from(epoch) << 32) | u64::from(xid)
}
#[inline]
fn xid_fxid_at(next: u64, xid: u32) -> u64 {
    let next_xid = next as u32;
    if !txid_is_normal(xid) {
        return 2; // FrozenTransactionId in epoch 0
    }
    if xid == next_xid || txid_precedes(xid, next_xid) {
        return fxid_from_allowable_at(next, xid);
    }
    let epoch = ((next >> 32) as u32).wrapping_add(u32::from(xid < next_xid));
    (u64::from(epoch) << 32) | u64::from(xid)
}
pub unsafe extern "C" fn sift_xid_cache_init(c: *mut CXidCache, snap: *mut sift_abi::HostSnap) {
    unsafe {
        sift_pg_base::zero::zero_slice(c, 1);
        let is_mvcc = !snap.is_null() && sift_r3_host_snap_is_mvcc(snap);
        let has_own_xid = sift_r3_host_has_own_xid();
        let cache = &mut *c;
        cache.snap = snap;
        cache.is_mvcc = is_mvcc;
        cache.has_own_xid = has_own_xid;
    }
}
pub unsafe extern "C" fn sift_xid_cache_status(c: *mut CXidCache, xid: u32) -> i32 {
    unsafe {
        let c = &mut *c;
        if xid != c.last_xid {
            let idx = slot_of(&mut c.slots, xid);
            if c.slots[idx].xid != xid {
                let st = sift_r3_host_xid_mvcc_status(xid, c.snap, c.has_own_xid);
                c.slots[idx] = CXidSlot {
                    xid,
                    status: st as u8,
                };
            }
            c.last_status = c.slots[idx].status;
            c.last_xid = xid;
        }
        i32::from(c.last_status)
    }
}
pub unsafe extern "C" fn sift_xid_horizon_init(
    c: *mut CXidHorizonCache,
    horizon: CFullTransactionId,
) {
    unsafe {
        sift_pg_base::zero::zero_slice(c, 1);
        let value = sift_r3_host_read_next_fxid();
        let cache = &mut *c;
        cache.next = CFullTransactionId { value };
        cache.horizon = horizon;
    }
}
pub unsafe extern "C" fn sift_xid_horizon_status(c: *mut CXidHorizonCache, xid: u32) -> i32 {
    if !txid_is_normal(xid) {
        return SIFT_H_COMMITTED_OLD;
    }
    let c = unsafe { &mut *c };
    let idx = slot_of(&mut c.slots, xid);
    if c.slots[idx].xid != xid {
        let status = sift_r3_host_xid_foreign_status(xid);
        let st = if status == SIFT_XSTAT_RUNNING {
            SIFT_H_RUNNING
        } else if status == SIFT_XSTAT_COMMITTED {
            if xid_fxid_at(c.next.value, xid) < c.horizon.value {
                SIFT_H_COMMITTED_OLD
            } else {
                SIFT_H_COMMITTED_NEW
            }
        } else {
            SIFT_H_ABORTED
        };
        c.slots[idx] = CXidSlot {
            xid,
            status: st as u8,
        };
    }
    i32::from(c.slots[idx].status)
}
