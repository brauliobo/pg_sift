use core::sync::atomic::{AtomicU64, Ordering};
use sift_shm::budget::{ADMIT_SOFT_PCT, AdmitState};
pub extern "C" fn sift_rs_admit_limit_bytes(max_kb: i32) -> usize {
    if max_kb > 0 {
        (max_kb as usize).saturating_mul(1024)
    } else {
        0
    }
}
pub extern "C" fn sift_rs_admit_pressure(limit: u64, used: u64, extra: u64) -> u8 {
    if limit == 0 {
        return AdmitState::Ok as u8;
    }
    if extra > limit || used > limit - extra {
        return AdmitState::Deny as u8;
    }
    let soft = (limit / 100).saturating_mul(ADMIT_SOFT_PCT);
    if used.saturating_add(extra) >= soft {
        AdmitState::Spill as u8
    } else {
        AdmitState::Ok as u8
    }
}
pub unsafe extern "C" fn sift_rs_admit_sub_sat(counter: *mut u64, bytes: u64) {
    if counter.is_null() || bytes == 0 {
        return;
    }
    let atom = unsafe { &*counter.cast::<AtomicU64>() };
    let mut cur = atom.load(Ordering::Acquire);
    while let Err(actual) = atom.compare_exchange_weak(
        cur,
        cur.saturating_sub(bytes),
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        cur = actual;
    }
}
pub unsafe extern "C" fn sift_rs_admit_take_bytes(
    committed: *mut u64,
    spills: *mut u64,
    denials: *mut u64,
    bytes: u64,
    limit: u64,
    count_denial: bool,
) -> bool {
    unsafe {
        if committed.is_null() || spills.is_null() || denials.is_null() {
            return false;
        }
        let comm_a = &*committed.cast::<AtomicU64>();
        let spill_a = &*spills.cast::<AtomicU64>();
        let deny_a = &*denials.cast::<AtomicU64>();
        let mut used = comm_a.load(Ordering::Acquire);
        loop {
            if bytes > limit || used > limit - bytes {
                if count_denial {
                    deny_a.fetch_add(1, Ordering::Relaxed);
                }
                return false;
            }
            let after = used + bytes;
            match comm_a.compare_exchange_weak(used, after, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => {
                    let soft = (limit / 100).saturating_mul(ADMIT_SOFT_PCT);
                    if after >= soft {
                        spill_a.fetch_add(1, Ordering::Relaxed);
                    }
                    return true;
                }
                Err(actual) => used = actual,
            }
        }
    }
}
