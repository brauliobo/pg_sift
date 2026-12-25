//! Live C-ABI exports for `src/agg/par/par.h`, replacing `src/agg/par/dsm.c` (318 LOC).
//!
//! Pure Rust DSM offset layout, radix partition/chunk sizing, worker admission sizing,
//! and budget admission math.

use crate::r3_core_ffi::memtrack::sift_mem_raw_bytes;
use crate::r3_csys_ffi::par_morsel::sift_morsel_size;
use core::ffi::{c_int, c_void};
use core::mem::{align_of, offset_of, size_of};

use sift_abi::{SiftErrBuf, SiftStatus};

use super::set_err;

const BLOCK_ALIGN: usize = 256;
const SIFT_RADIX_CHUNK_SIZE: usize = 65_536;
const SIFT_RADIX_DSM_POOL_MAX_BYTES: u64 = 67_108_864;
const SIFT_RADIX_DSM_POOL_MAX_CHUNKS: u32 = 1024;
const SIFT_RADIX_STAGE_MIN: u64 = 512;
const SIFT_MIN_RADIX_PARTS: u32 = 4;
const SIFT_MAX_RADIX_PARTS: u32 = 256;
const SIFT_PAR_WIDE_WORKERS: i32 = 4;
const SIFT_PAR_RADIX_PARTS_WIDE: u32 = 256;
const SIFT_PAR_RADIX_PARTS: u32 = 64;
const SIFT_PAR_SCAN_BYTES: u64 = 229_376;
const SIFT_PAR_MIN_SHARE_BYTES: u64 = 65_536;
const SIFT_PAR_LOCAL_GROUPS: usize = 65_536;
const SIFT_RADIX_STAGE: usize = 8192;
const SIFT_AGG_REC_HDR_SIZE: usize = 32;
const SIFT_AGG_PAR_DIST_TOTAL_SIZE: usize = 128;
const SIFT_AGG_PAR_WORKER_STATS_SIZE: usize = 512;
const SIFT_AGG_PAR_DSM_HDR_SIZE: usize = 1536;

const SAGG_P_TWO_STAGE: u32 = 1;
const SAGG_P_RADIX_GROUPED: u32 = 2;
const SAGG_P_RADIX_UNGROUPED_DIST: u32 = 3;
const SAGG_P_ROWS: u32 = 4;

const SIFT_BUDGET_WORK_MEM: u32 = 0;
const SIFT_BUDGET_HASH_MEM: u32 = 1;

/// C-ABI mirror of `SiftAggParShape` (`src/agg/par/par.h`, size 104).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct CSiftAggParShape {
    strategy: u32,
    nworkers: i32,
    n_parts: u32,
    _pad0: u32,
    part_ref_bytes: usize,
    n_children: u32,
    n_staged_dead: u32,
    n_aggs: u32,
    n_dist: u32,
    granules_total: u32,
    max_chunks: u32,
    radix_nparts: u32,
    plain_slot_bytes: u32,
    lookup_bytes: usize,
    mem_budget: u64,
    prefix_bytes: usize,
    leader_bytes: usize,
    shared_bytes: usize,
    consumers: u32,
    _pad1: u32,
}

/// C-ABI mirror of `SiftAggParDsmHdr` (`src/agg/par/par.h`, size 1536, align 128).
#[repr(C, align(128))]
struct CSiftAggParDsmHdr {
    _pad0: [u8; 56],
    part_ref_bytes: usize,
    parts_off: usize,
    staged_dead_off: usize,
    morsel_off: usize,
    coord_off: usize,
    plain_off: usize,
    dist_off: usize,
    stats_off: usize,
    lookup_off: usize,
    lookup_bytes: usize,
    total_bytes: usize,
    _pad1: [u8; 1392],
}

impl CSiftAggParDsmHdr {
    fn zeroed() -> Self {
        Self {
            _pad0: [0; 56],
            part_ref_bytes: 0,
            parts_off: 0,
            staged_dead_off: 0,
            morsel_off: 0,
            coord_off: 0,
            plain_off: 0,
            dist_off: 0,
            stats_off: 0,
            lookup_off: 0,
            lookup_bytes: 0,
            total_bytes: 0,
            _pad1: [0; 1392],
        }
    }
}

use crate::agg_pwt_ffi::par_radix::sift_par_coord_size_custom;

unsafe extern "C" {
    static parallel_leader_participation: bool;
    fn get_hash_memory_limit() -> usize;
}

#[inline]
const fn line_align(n: usize) -> usize {
    (n + (BLOCK_ALIGN - 1)) & !(BLOCK_ALIGN - 1)
}

#[inline]
const fn prev_pow2_u32(v: u32) -> u32 {
    if v <= 1 {
        1
    } else {
        1u32 << (31 - v.leading_zeros())
    }
}

#[inline]
const fn dsm_chunks(max_chunks: u32) -> u32 {
    let clamped = if max_chunks < 1 { 1 } else { max_chunks };
    if clamped > SIFT_RADIX_DSM_POOL_MAX_CHUNKS {
        SIFT_RADIX_DSM_POOL_MAX_CHUNKS
    } else {
        clamped
    }
}

#[inline]
const fn window_bytes(rows: bool, distinct: bool) -> u64 {
    if rows {
        return SIFT_PAR_MIN_SHARE_BYTES;
    }
    let states = if distinct { 2u64 } else { 1u64 };
    let input = SIFT_PAR_SCAN_BYTES + states * 2 * SIFT_PAR_MIN_SHARE_BYTES;
    input + input.div_ceil(15)
}

/// Computes radix partition count for parallel aggregation (`sift_agg_par_radix_parts`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_par_radix_parts(strategy: u32, nworkers: c_int) -> u32 {
    // SAFETY: reads PG hash memory limit and GUC.
    let hash_lim = unsafe { get_hash_memory_limit() } as u64;
    // SAFETY: reads PG `parallel_leader_participation` bool GUC.
    let leader = i32::from(unsafe { parallel_leader_participation });
    let pool_bytes = (hash_lim / 2).min(SIFT_RADIX_DSM_POOL_MAX_BYTES);
    let pool_chunks = (pool_bytes / SIFT_RADIX_CHUNK_SIZE as u64).max(1) as u32;
    let participants = (nworkers + leader).max(1) as u64;
    let stage_budget = hash_lim / 2 / participants / 16;
    let stage_parts = (stage_budget / SIFT_RADIX_STAGE_MIN).max(1) as u32;
    let cap = pool_chunks.min(stage_parts);

    let mut desired = if strategy == SAGG_P_RADIX_UNGROUPED_DIST {
        let raw = ((nworkers + 1) * 4)
            .max(SIFT_MIN_RADIX_PARTS as i32)
            .min(SIFT_MAX_RADIX_PARTS as i32) as u32;
        raw.next_power_of_two()
    } else if nworkers >= SIFT_PAR_WIDE_WORKERS {
        SIFT_PAR_RADIX_PARTS_WIDE
    } else {
        SIFT_PAR_RADIX_PARTS
    };
    if cap < desired {
        desired = prev_pow2_u32(cap.max(SIFT_MIN_RADIX_PARTS));
    }
    desired.max(SIFT_MIN_RADIX_PARTS)
}

/// Computes DSM chunk pool size (`sift_agg_par_chunks`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_par_chunks(strategy: u32, expected_bytes: f64) -> u32 {
    let share = if strategy == SAGG_P_TWO_STAGE {
        0.5
    } else {
        1.0
    };
    // SAFETY: reads PG hash memory limit.
    let pool_cap =
        (unsafe { get_hash_memory_limit() } as f64).min(SIFT_RADIX_DSM_POOL_MAX_BYTES as f64);
    let capped = (expected_bytes * share).min(pool_cap);
    dsm_chunks((capped / SIFT_RADIX_CHUNK_SIZE as f64).max(1.0) as u32)
}

/// Computes all aligned section offsets inside `SiftAggParDsmHdr` (`sift_rs_agg_par_dsm_layout`).
///
/// # Safety
/// `sh_raw` and `h_raw` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_par_dsm_layout(sh_raw: *const c_void, h_raw: *mut c_void) {
    // SAFETY: caller guarantees `sh_raw` and `h_raw` point to valid structs.
    let (sh, h) = unsafe {
        (
            &*sh_raw.cast::<CSiftAggParShape>(),
            &mut *h_raw.cast::<CSiftAggParDsmHdr>(),
        )
    };
    let strategy = sh.strategy;
    let nworkers = sh.nworkers as usize;
    let n_parts = sh.n_parts;
    let part_ref_bytes = sh.part_ref_bytes;
    let n_children = sh.n_children as usize;
    let n_staged_dead = sh.n_staged_dead as usize;
    let n_dist = sh.n_dist as usize;
    let max_chunks = sh.max_chunks;
    let plain_slot_bytes = sh.plain_slot_bytes as usize;
    let lookup_bytes = sh.lookup_bytes;

    let participants = nworkers + 1;
    let mut at = line_align(SIFT_AGG_PAR_DSM_HDR_SIZE);

    h.part_ref_bytes = part_ref_bytes;
    h.parts_off = at;
    at = line_align(at + (n_parts as usize) * part_ref_bytes);
    h.staged_dead_off = at;
    at = line_align(at + (n_children + 1 + n_staged_dead) * 8);
    h.morsel_off = at;
    at = line_align(at + sift_morsel_size(n_parts));
    h.coord_off = at;
    if strategy != SAGG_P_ROWS {
        at = line_align(at + sift_par_coord_size_custom(dsm_chunks(max_chunks)));
    }
    h.plain_off = at;
    at = line_align(at + participants * plain_slot_bytes);
    h.dist_off = at;
    if strategy == SAGG_P_RADIX_UNGROUPED_DIST {
        at = line_align(at + n_dist * SIFT_AGG_PAR_DIST_TOTAL_SIZE);
    }
    h.stats_off = at;
    at = line_align(at + participants * SIFT_AGG_PAR_WORKER_STATS_SIZE);
    h.lookup_off = at;
    h.lookup_bytes = lookup_bytes;
    h.total_bytes = line_align(at + lookup_bytes);
}

/// Returns total DSM allocation size including alignment slack (`sift_agg_par_dsm_size`).
///
/// # Safety
/// `sh_raw` must be a valid `SiftAggParShape *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_dsm_size(sh_raw: *const c_void) -> usize {
    let mut hdr = CSiftAggParDsmHdr::zeroed();
    // SAFETY: writes layout offsets into local `hdr`.
    unsafe { sift_rs_agg_par_dsm_layout(sh_raw, core::ptr::from_mut(&mut hdr).cast()) };
    hdr.total_bytes + BLOCK_ALIGN
}

/// Computes maximum workers fitting budget (`sift_agg_par_fit_workers`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_par_fit_workers(workers: c_int, rows: bool, distinct: bool) -> c_int {
    let budget = sift_mem_raw_bytes(if rows {
        SIFT_BUDGET_WORK_MEM as i32
    } else {
        SIFT_BUDGET_HASH_MEM as i32
    }) as u64;
    let sh = CSiftAggParShape {
        strategy: if rows {
            SAGG_P_ROWS
        } else {
            SAGG_P_RADIX_GROUPED
        },
        ..CSiftAggParShape::default()
    };
    // SAFETY: computes fixed DSM size.
    let fixed = unsafe { sift_agg_par_dsm_size(core::ptr::from_ref(&sh).cast()) } as u64;
    let slots = if budget > fixed {
        (budget - fixed) / window_bytes(rows, distinct)
    } else {
        0
    };
    // SAFETY: reads `parallel_leader_participation`.
    let leader = u64::from(unsafe { parallel_leader_participation });
    if slots <= leader {
        return 0;
    }
    (workers as u64).min(slots - leader) as c_int
}

unsafe fn admit_bounds(
    sh: &CSiftAggParShape,
    plan_window: usize,
) -> (usize, usize, usize, usize, usize, u32) {
    let strategy = sh.strategy;
    let nworkers = sh.nworkers as u32;
    let max_chunks = sh.max_chunks;
    let n_dist = sh.n_dist;
    let prefix_bytes = sh.prefix_bytes;
    let shared_bytes = sh.shared_bytes;
    let leader_bytes = sh.leader_bytes;

    let rows = strategy == SAGG_P_ROWS;
    // SAFETY: computes DSM size.
    let bytes = prefix_bytes
        .saturating_add(unsafe { sift_agg_par_dsm_size(core::ptr::from_ref(sh).cast()) });
    let pool = if rows {
        0
    } else {
        (dsm_chunks(max_chunks) as usize) * SIFT_RADIX_CHUNK_SIZE
    };
    let fixed = (bytes - pool).saturating_add(shared_bytes.saturating_add(leader_bytes));
    // SAFETY: reads `parallel_leader_participation`.
    let consumers = nworkers + u32::from(unsafe { parallel_leader_participation });
    let priv_b =
        ((consumers as usize) * (window_bytes(rows, n_dist != 0) as usize)).max(plan_window);
    let min_pool = if rows { 0 } else { SIFT_RADIX_CHUNK_SIZE };
    (bytes, pool, fixed, min_pool, priv_b, consumers)
}

/// Checks whether a parallel aggregate shape fits its memory budget (`sift_agg_par_admit_fits`).
///
/// # Safety
/// `sh_raw` must be a valid `SiftAggParShape *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_admit_fits(
    sh_raw: *const c_void,
    plan_window: usize,
) -> bool {
    // SAFETY: caller guarantees `sh_raw` points to a valid `SiftAggParShape`.
    let sh = unsafe { &*sh_raw.cast::<CSiftAggParShape>() };
    if sh.nworkers <= 0 {
        return false;
    }
    // SAFETY: computes admission bounds.
    let (_, _, fixed, min_pool, priv_b, _) = unsafe { admit_bounds(sh, plan_window) };
    let mem_budget = sh.mem_budget as usize;
    let available = mem_budget.saturating_sub(fixed);
    available >= min_pool && available - min_pool >= priv_b
}

/// Admits and sizes a parallel aggregate DSM layout (`sift_rs_agg_par_admit`).
///
/// # Safety
/// `sh_raw`, `dsm_bytes_out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_par_admit(
    sh_raw: *mut c_void,
    plan_window: usize,
    dsm_bytes_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `sh_raw` points to a valid `SiftAggParShape`.
    let sh = unsafe { &mut *sh_raw.cast::<CSiftAggParShape>() };
    // SAFETY: computes admission bounds.
    let (bytes, pool, fixed, min_pool, mut private_bytes, consumers) =
        unsafe { admit_bounds(sh, plan_window) };
    sh.consumers = consumers;
    let mem_budget = sh.mem_budget as usize;
    let available = mem_budget.saturating_sub(fixed);
    if available < min_pool || available - min_pool < private_bytes {
        set_err(
            err,
            SiftStatus::ErrLimit,
            "parallel aggregate cannot fit its shared state and participants in memory budget",
        );
        return SiftStatus::ErrLimit;
    }
    let strategy = sh.strategy;
    let n_aggs = sh.n_aggs;
    let mut radix_nparts = sh.radix_nparts;

    if strategy == SAGG_P_RADIX_GROUPED {
        let stride = (n_aggs.max(1) as usize) * 32;
        let table = SIFT_PAR_LOCAL_GROUPS * (64 + 1 + stride + stride / 2);
        let local = table
            + SIFT_PAR_SCAN_BYTES as usize
            + 2 * (SIFT_PAR_MIN_SHARE_BYTES as usize)
            + (radix_nparts as usize) * SIFT_RADIX_STAGE;
        let complete = (consumers as usize).saturating_mul(local);
        let output = (consumers as usize)
            .saturating_mul(SIFT_PAR_LOCAL_GROUPS * (stride + SIFT_AGG_REC_HDR_SIZE));
        if complete <= available && available - complete >= min_pool.max(output) {
            private_bytes = private_bytes.max(complete);
        } else {
            let pool_reserve = min_pool.max(available / 2);
            let share = available.saturating_sub(pool_reserve);
            private_bytes = private_bytes.max(complete.min(share));
        }
    }
    let max_chunks = (pool.min(available - private_bytes) / SIFT_RADIX_CHUNK_SIZE) as u32;
    if strategy != SAGG_P_ROWS && radix_nparts > max_chunks {
        radix_nparts = prev_pow2_u32(max_chunks.max(SIFT_MIN_RADIX_PARTS));
    }
    sh.max_chunks = max_chunks;
    sh.radix_nparts = radix_nparts;
    // SAFETY: `dsm_bytes_out` is writable.
    unsafe {
        *dsm_bytes_out = bytes - pool + (max_chunks as usize) * SIFT_RADIX_CHUNK_SIZE;
    }
    SiftStatus::Ok
}

/// Aligns raw DSM chunk pointer to `SIFT_PAR_SHM_ALIGN` (`sift_agg_par_dsm_block`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_par_dsm_block(chunk: *mut c_void) -> *mut c_void {
    line_align(chunk as usize) as *mut c_void
}

const _: () = {
    assert!(size_of::<CSiftAggParShape>() == 104);
    assert!(offset_of!(CSiftAggParShape, strategy) == 0);
    assert!(offset_of!(CSiftAggParShape, nworkers) == 4);
    assert!(offset_of!(CSiftAggParShape, n_parts) == 8);
    assert!(offset_of!(CSiftAggParShape, part_ref_bytes) == 16);
    assert!(offset_of!(CSiftAggParShape, n_children) == 24);
    assert!(offset_of!(CSiftAggParShape, n_staged_dead) == 28);
    assert!(offset_of!(CSiftAggParShape, n_aggs) == 32);
    assert!(offset_of!(CSiftAggParShape, n_dist) == 36);
    assert!(offset_of!(CSiftAggParShape, max_chunks) == 44);
    assert!(offset_of!(CSiftAggParShape, radix_nparts) == 48);
    assert!(offset_of!(CSiftAggParShape, plain_slot_bytes) == 52);
    assert!(offset_of!(CSiftAggParShape, lookup_bytes) == 56);
    assert!(offset_of!(CSiftAggParShape, mem_budget) == 64);
    assert!(offset_of!(CSiftAggParShape, prefix_bytes) == 72);
    assert!(offset_of!(CSiftAggParShape, leader_bytes) == 80);
    assert!(offset_of!(CSiftAggParShape, shared_bytes) == 88);
    assert!(offset_of!(CSiftAggParShape, consumers) == 96);

    assert!(size_of::<CSiftAggParDsmHdr>() == 1536);
    assert!(align_of::<CSiftAggParDsmHdr>() == 128);
    assert!(offset_of!(CSiftAggParDsmHdr, part_ref_bytes) == 56);
    assert!(offset_of!(CSiftAggParDsmHdr, parts_off) == 64);
    assert!(offset_of!(CSiftAggParDsmHdr, staged_dead_off) == 72);
    assert!(offset_of!(CSiftAggParDsmHdr, morsel_off) == 80);
    assert!(offset_of!(CSiftAggParDsmHdr, coord_off) == 88);
    assert!(offset_of!(CSiftAggParDsmHdr, plain_off) == 96);
    assert!(offset_of!(CSiftAggParDsmHdr, dist_off) == 104);
    assert!(offset_of!(CSiftAggParDsmHdr, stats_off) == 112);
    assert!(offset_of!(CSiftAggParDsmHdr, lookup_off) == 120);
    assert!(offset_of!(CSiftAggParDsmHdr, lookup_bytes) == 128);
    assert!(offset_of!(CSiftAggParDsmHdr, total_bytes) == 136);
};
