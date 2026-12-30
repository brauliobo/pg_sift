use core::sync::atomic::{AtomicU64, Ordering};
use sift_pg_base::abi::sift_types::CAdmitLedger;
use sift_shm::budget::{ADMIT_SOFT_PCT, AdmitState};
pub fn sift_rs_admit_limit_bytes(max_kb: i32) -> usize {
    if max_kb > 0 { (max_kb as usize).saturating_mul(1024) } else { 0 }
}
pub fn sift_rs_admit_pressure(limit: u64, used: u64, extra: u64) -> u8 {
    if limit == 0 {
        return AdmitState::Ok as u8;
    }
    if extra > limit || used > limit - extra {
        return AdmitState::Deny as u8;
    }
    let soft = (limit / 100).saturating_mul(ADMIT_SOFT_PCT);
    if used.saturating_add(extra) >= soft { AdmitState::Spill as u8 } else { AdmitState::Ok as u8 }
}
/// Lowers `counter` by up to `bytes`, not below zero, and returns by how much.
pub fn sift_rs_admit_lower(counter: &AtomicU64, bytes: u64) -> u64 {
    let mut value = counter.load(Ordering::Acquire);
    loop {
        let less = bytes.min(value);
        match counter.compare_exchange_weak(value, value - less, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return less,
            Err(now) => value = now,
        }
    }
}
/// Gives `bytes` back to the ledger of the server.
pub fn sift_rs_admit_give(ledger: &CAdmitLedger, bytes: u64) {
    sift_rs_admit_lower(&ledger.committed, bytes);
}
/// Takes `bytes` from the ledger of the server unless its limit is reached.
pub fn sift_rs_admit_take(ledger: &CAdmitLedger, bytes: u64, limit: u64, count_denial: bool) -> bool {
    let mut used = ledger.committed.load(Ordering::Acquire);
    loop {
        if bytes > limit || used > limit - bytes {
            if count_denial {
                ledger.admit_denials.fetch_add(1, Ordering::Relaxed);
            }
            return false;
        }
        let after = used + bytes;
        match ledger.committed.compare_exchange_weak(used, after, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => {
                if after >= (limit / 100).saturating_mul(ADMIT_SOFT_PCT) {
                    ledger.admit_spills.fetch_add(1, Ordering::Relaxed);
                }
                return true;
            }
            Err(now) => used = now,
        }
    }
}
