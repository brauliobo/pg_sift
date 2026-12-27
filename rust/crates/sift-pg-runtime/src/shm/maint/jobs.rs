//! Live C-ABI cutover for `src/core/maint/jobs.c` (deleted).

use core::ffi::{CStr, c_char};

use crate::shm::maint::types::CMaintReq;
use crate::shm::maint::types::SIFT_MAINT_AGE_QUANTUM_US;
use crate::shm::maint::types::SIFT_MAINT_AGE_STEP;
use crate::shm::maint::types::SIFT_MAINT_AGED_MAX;
use crate::shm::maint::types::SIFT_MAINT_BACKOFF_MAX_MS;
use crate::shm::maint::types::SIFT_MAINT_L0_BACKOFF_MAX_MS;
use crate::shm::maint::types::SIFT_MAINT_TIER_DEFAULT;
use crate::shm::maint::types::SIFT_MK_DERIVED_REFRESH;
use crate::shm::maint::types::SIFT_MK_N;
use crate::shm::maint::types::SIFT_TIER_P0;
use crate::shm::maint::types::SIFT_TIER_P1;
use crate::shm::maint::types::SIFT_TIER_P2;
use crate::shm::maint::types::SIFT_TIER_P3;
use crate::shm::maint::types::fetch_full_view;
use crate::shm::maint::types::is_l0_drain;
use crate::shm::maint::types::refresh_merge;
use crate::shm::maint::types::refresh_ready;
use crate::shm::maint::types::sift_maint_heat;

struct TierRange {
    floor: u32,
    width: u32,
}

const TIER_RANGE: [TierRange; 4] = [
    TierRange {
        floor: 10000,
        width: 20000,
    },
    TierRange {
        floor: 1000,
        width: 9000,
    },
    TierRange {
        floor: 200,
        width: 800,
    },
    TierRange {
        floor: 50,
        width: 150,
    },
];

struct KindSpec {
    name: &'static CStr,
    tier: u32,
    urgency: u32,
}

const JOB_KINDS: [KindSpec; 14] = [
    KindSpec {
        name: c"quarantine",
        tier: SIFT_TIER_P0,
        urgency: 19999,
    },
    KindSpec {
        name: c"slab_flush",
        tier: SIFT_TIER_P0,
        urgency: 0,
    },
    KindSpec {
        name: c"pend_del",
        tier: SIFT_TIER_P0,
        urgency: 0,
    },
    KindSpec {
        name: c"compact_l1",
        tier: SIFT_TIER_P1,
        urgency: 0,
    },
    KindSpec {
        name: c"scope_refresh",
        tier: SIFT_TIER_P2,
        urgency: 0,
    },
    KindSpec {
        name: c"bm25_merge",
        tier: SIFT_TIER_P1,
        urgency: 0,
    },
    KindSpec {
        name: c"split",
        tier: SIFT_TIER_P2,
        urgency: 0,
    },
    KindSpec {
        name: c"merge",
        tier: SIFT_TIER_P2,
        urgency: 0,
    },
    KindSpec {
        name: c"tail_shrink",
        tier: SIFT_TIER_P3,
        urgency: 0,
    },
    KindSpec {
        name: c"track_seal",
        tier: SIFT_TIER_P0,
        urgency: 0,
    },
    KindSpec {
        name: c"derived_refresh",
        tier: SIFT_TIER_P2,
        urgency: 0,
    },
    KindSpec {
        name: c"compact_l2",
        tier: SIFT_TIER_P2,
        urgency: 0,
    },
    KindSpec {
        name: c"track_probe",
        tier: SIFT_TIER_P2,
        urgency: 0,
    },
    KindSpec {
        name: c"l0_settle",
        tier: SIFT_TIER_P2,
        urgency: 0,
    },
];

const PHASE_NAMES: [&CStr; 16] = [
    c"queued",
    c"scan",
    c"compact_write",
    c"relocate",
    c"truncate",
    c"waiting_pace",
    c"lookup",
    c"preagg",
    c"merge_neighbours",
    c"proj_refresh",
    c"pack_tails",
    c"scope_refresh",
    c"track_seal",
    c"plan",
    c"finish",
    c"publish",
];

pub extern "C" fn sift_maint_kind_tier(kind: u32) -> u32 {
    JOB_KINDS
        .get(kind as usize)
        .map_or(SIFT_TIER_P2, |k| k.tier)
}

/// # Safety
/// `r` must point to a valid `SiftMaintReq`.
pub(crate) unsafe fn sift_maint_request_tier(r: *const CMaintReq) -> u32 {
    // SAFETY: caller passes a valid `SiftMaintReq`.
    let req = unsafe { &*r };
    if req.tier == SIFT_MAINT_TIER_DEFAULT {
        sift_maint_kind_tier(req.kind)
    } else {
        req.tier as u32
    }
}

pub extern "C" fn sift_maint_score(tier: u32, urgency: u32) -> u32 {
    let tr = &TIER_RANGE[(tier as usize).min(TIER_RANGE.len() - 1)];
    tr.floor + urgency.min(tr.width - 1)
}

/// # Safety
/// `m` and `r` must point to valid `SiftMaintShmem` and `SiftMaintReq`.
pub(crate) unsafe fn sift_maint_request_score(
    m: *mut sift_abi::HostMaintTable,
    r: *const CMaintReq,
    tier: u32,
) -> u32 {
    // SAFETY: caller passes valid pointers.
    let req = unsafe { &*r };
    let kind_urg = JOB_KINDS.get(req.kind as usize).map_or(0, |k| k.urgency);
    let mut urgency = req.urgency.wrapping_add(kind_urg);
    if req.kind == SIFT_MK_DERIVED_REFRESH {
        urgency = if refresh_ready(req.part_key.refresh()) {
            1000
        } else {
            urgency.max(1)
        };
    }
    if tier == SIFT_TIER_P1 {
        // SAFETY: `m` is a valid `SiftMaintShmem`.
        let heat = unsafe { sift_maint_heat(m, req.rel) };
        let v = heat.wrapping_add(1);
        let leftmost = 31u32 - v.leading_zeros();
        urgency = urgency
            .wrapping_add(1)
            .wrapping_mul(2u32.wrapping_add(leftmost))
            .wrapping_sub(1);
    }
    sift_maint_score(tier, urgency)
}

/// # Safety
/// `prev` and `req` must point to valid `SiftMaintReq` structs.
pub unsafe fn sift_maint_req_merge(prev: *mut CMaintReq, req: *const CMaintReq) {
    // SAFETY: caller passes valid mutable `prev` and immutable `req`.
    unsafe {
        let p = &mut *prev;
        let q = &*req;
        p.wake_backoff |= q.wake_backoff;
        if q.kind == SIFT_MK_DERIVED_REFRESH {
            let merged = refresh_merge(p.part_key.refresh(), q.part_key.refresh());
            p.part_key.set_refresh(merged);
        }
        p.urgency = p.urgency.max(q.urgency);
        p.horizon = p.horizon.max(q.horizon);
        let pt = sift_maint_request_tier(prev);
        let qt = sift_maint_request_tier(req);
        p.tier = pt.min(qt) as i32;
    }
}

pub fn sift_maint_job_name(kind: u32, _tier: u32) -> *const c_char {
    JOB_KINDS
        .get(kind as usize)
        .map_or(c"unknown".as_ptr(), |k| k.name.as_ptr())
}

pub fn sift_maint_phase_name(phase: u32) -> *const c_char {
    PHASE_NAMES
        .get(phase as usize)
        .map_or(c"unknown".as_ptr(), |p| p.as_ptr())
}

/// # Safety
/// `job` must point to a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_kind_of_name(job: *const c_char) -> u32 {
    if job.is_null() {
        return SIFT_MK_N;
    }
    // SAFETY: caller passes a NUL-terminated string.
    let s = unsafe { CStr::from_ptr(job) };
    for (i, k) in JOB_KINDS.iter().enumerate() {
        if k.name == s {
            return i as u32;
        }
    }
    SIFT_MK_N
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_aged_score(score: u32, tier: u32, enqueued_at: i64, now: i64) -> u32 {
    if tier == SIFT_TIER_P0 || now <= enqueued_at {
        return score;
    }
    let quanta = (now.wrapping_sub(enqueued_at) as u64) / SIFT_MAINT_AGE_QUANTUM_US;
    let boosted = u64::from(score)
        .saturating_add(quanta.saturating_mul(SIFT_MAINT_AGE_STEP))
        .min(SIFT_MAINT_AGED_MAX);
    u64::from(score).max(boosted) as u32
}

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_kind_backoff_us(
    m: *const sift_abi::HostMaintTable,
    kind: u32,
    failures: u32,
) -> i64 {
    // SAFETY: `m` is a valid `SiftMaintShmem`; view reads `naptime_ms`.
    let naptime_ms = unsafe {
        let v = fetch_full_view(m.cast_mut());
        *v.naptime_ms
    };
    let cap = if is_l0_drain(kind) {
        SIFT_MAINT_L0_BACKOFF_MAX_MS
    } else {
        SIFT_MAINT_BACKOFF_MAX_MS
    };
    let base = u64::from(naptime_ms.max(1));
    let ms = (base << failures.min(24)).min(cap);
    (ms as i64).wrapping_mul(1000)
}
