//! C-ABI FFI exports for cluster-wide memory admission (`sift-shm::budget`),
//! backing `src/core/shm/budget.h` / `src/host_pg/shm_pg.c`.

use core::sync::atomic::{AtomicU64, Ordering};

use sift_shm::budget::{ADMIT_SOFT_PCT, AdmitState};

/// Convert `sift.max_server_memory_usage` (in KiB; `<= 0` means unbounded) to bytes.
pub(crate) extern "C" fn sift_rs_admit_limit_bytes(max_kb: i32) -> usize {
    if max_kb > 0 {
        (max_kb as usize).saturating_mul(1024)
    } else {
        0
    }
}

/// Evaluate `SiftMemAdmitState` (`0 = OK`, `1 = SPILL`, `2 = DENY`) against `limit`,
/// current `used`, and requested `extra` bytes, using `sift-shm::budget::ADMIT_SOFT_PCT`.
pub(crate) extern "C" fn sift_rs_admit_pressure(limit: u64, used: u64, extra: u64) -> u8 {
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

/// Saturating atomic subtraction on a DSM `pg_atomic_uint64` counter.
///
/// # Safety
/// `counter` must point to a valid 8-byte aligned `u64` atomic in DSM shared memory.
pub(crate) unsafe extern "C" fn sift_rs_admit_sub_sat(counter: *mut u64, bytes: u64) {
    if counter.is_null() || bytes == 0 {
        return;
    }
    // SAFETY: `pg_atomic_uint64` has identical size/alignment to `AtomicU64`.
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

/// Atomically reserve `bytes` from the DSM admission ledger (`committed`, `spills`, `denials`).
///
/// Returns `true` if admitted (bumping `spills` when post-admission usage crosses 80%),
/// or `false` if admitting would exceed `limit` (bumping `denials` when `count_denial`).
///
/// # Safety
/// `committed`, `spills`, and `denials` must point to valid 8-byte aligned DSM `u64` atomics.
pub(crate) unsafe extern "C" fn sift_rs_admit_take_bytes(
    committed: *mut u64,
    spills: *mut u64,
    denials: *mut u64,
    bytes: u64,
    limit: u64,
    count_denial: bool,
) -> bool {
    if committed.is_null() || spills.is_null() || denials.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid DSM `pg_atomic_uint64` pointers.
    let comm_a = unsafe { &*committed.cast::<AtomicU64>() };
    // SAFETY: caller guarantees valid DSM `pg_atomic_uint64` pointers.
    let spill_a = unsafe { &*spills.cast::<AtomicU64>() };
    // SAFETY: caller guarantees valid DSM `pg_atomic_uint64` pointers.
    let deny_a = unsafe { &*denials.cast::<AtomicU64>() };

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
