//! Rust cutover of `src/core/xid_cache.c`.

pub(crate) use crate::sys::crt::host::runtime::{
    sift_r3_host_has_own_xid, sift_r3_host_snap_is_mvcc, sift_r3_host_xid_foreign_status,
    sift_r3_host_xid_mvcc_status,
};
use core::ffi::c_void;

use super::{CFullTransactionId, INVALID_TXID, txid_is_normal, txid_precedes};
use crate::pg::externs::sift_r3_host_read_next_fxid;

pub const SIFT_XID_CACHE_SIZE: usize = 64;
const SIFT_XID_CACHE_PROBES: usize = 4;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_XSTAT_COMMITTED;
const SIFT_XSTAT_RUNNING: i32 = 5;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_H_ABORTED;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_H_COMMITTED_NEW;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_H_COMMITTED_OLD;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_H_RUNNING;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CXidSlot {
    pub xid: u32,
    pub status: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CXidCache {
    pub snap: *mut c_void,
    pub is_mvcc: bool,
    pub has_own_xid: bool,
    pub last_xid: u32,
    pub last_status: u8,
    pub slots: [CXidSlot; SIFT_XID_CACHE_SIZE],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CXidHorizonCache {
    pub next: CFullTransactionId,
    pub horizon: CFullTransactionId,
    pub slots: [CXidSlot; SIFT_XID_CACHE_SIZE],
}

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

/// Replaces `sift_xid_cache_init` from `src/core/xid_cache.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xid_cache_init(c: *mut CXidCache, snap: *mut c_void) {
    // SAFETY: caller provides a valid writable `SiftXidCache`.
    unsafe {
        core::ptr::write_bytes(c, 0, 1);
        (*c).snap = snap;
        (*c).is_mvcc = !snap.is_null() && sift_r3_host_snap_is_mvcc(snap);
        (*c).has_own_xid = sift_r3_host_has_own_xid();
    }
}

/// Replaces `sift_xid_cache_status` from `src/core/xid_cache.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xid_cache_status(c: *mut CXidCache, xid: u32) -> i32 {
    // SAFETY: caller provides a valid `SiftXidCache` initialized for an MVCC snapshot.
    let c = unsafe { &mut *c };
    if xid != c.last_xid {
        let idx = slot_of(&mut c.slots, xid);
        if c.slots[idx].xid != xid {
            // SAFETY: host helper probes PG clog/snapshot state without longjmp.
            let st = unsafe { sift_r3_host_xid_mvcc_status(xid, c.snap, c.has_own_xid) };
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

/// Replaces `sift_xid_horizon_init` from `src/core/xid_cache.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xid_horizon_init(
    c: *mut CXidHorizonCache,
    horizon: CFullTransactionId,
) {
    // SAFETY: caller provides a valid writable `SiftXidHorizonCache`.
    unsafe {
        core::ptr::write_bytes(c, 0, 1);
        (*c).next = CFullTransactionId {
            value: sift_r3_host_read_next_fxid(),
        };
        (*c).horizon = horizon;
    }
}

/// Replaces `sift_xid_horizon_status` from `src/core/xid_cache.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xid_horizon_status(c: *mut CXidHorizonCache, xid: u32) -> i32 {
    if !txid_is_normal(xid) {
        return SIFT_H_COMMITTED_OLD;
    }
    // SAFETY: caller provides a valid `SiftXidHorizonCache`.
    let c = unsafe { &mut *c };
    let idx = slot_of(&mut c.slots, xid);
    if c.slots[idx].xid != xid {
        // SAFETY: host helper queries TransactionIdIsInProgress / TransactionIdDidCommit.
        let status = unsafe { sift_r3_host_xid_foreign_status(xid) };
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
