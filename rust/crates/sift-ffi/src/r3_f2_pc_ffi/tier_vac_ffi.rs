//! Thin C-ABI shims bridging `src/col/f2/tier/{curl.c, cache.c, cache_io.c}` and
//! `src/col/f2/vacuum/{plan.c, seal.c, run.c}` to `#![forbid(unsafe_code)]`
//! `sift-f2-tier` and `sift-f2-compact::vacuum`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::vacuum::{
    VacCompactReqClass, vac_classify_compact_request, vac_defer_l2_tiered, vac_fsm_reusable_total,
    vac_index_fold_due, vac_rewrite_output_budget,
};
use sift_f2_tier::cache::{fc_key_hash, fc_shard_and_home};
use sift_f2_tier::policy::validate_tier_cache_dir;

use crate::ffi_guard;
use crate::guard::opt_slice;

/// C-ABI mirror of `SiftTierReadReq` (`src/col/f2/tier/tier.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierReadReq {
    pub off: u64,
    pub len: u64,
    pub dst: *mut c_void,
}

const _: () = assert!(size_of::<CTierReadReq>() == 24);

/// C-ABI mirror of `SiftVacSealable` (`src/col/f2/vacuum/run.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CVacSealable {
    pub part_gen: u64,
    pub header_blk: u32,
    pub _pad: u32,
}

const _: () = assert!(size_of::<CVacSealable>() == 16);

/* ---- Tier curl / cache shims ---- */

/* ---- Vacuum plan / seal / run shims ---- */

/// Evaluates paced L2 tiered deferral heuristic (`sift_f2_vac_plan_partition` in `vacuum/plan.c`).
///
/// # Safety
/// `defer_out` and `err` must be valid.
pub(crate) unsafe fn sift_rs_vac_defer_l2_tiered(
    total_bytes: u64,
    total_rows: u64,
    total_dead: u64,
    now_us: i64,
    built_us: i64,
    defer_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let defer = vac_defer_l2_tiered(total_bytes, total_rows, total_dead, now_us, built_us);
        // SAFETY: `defer_out` is writable.
        unsafe { defer_out.write(defer) };
        Ok(())
    })
}

/// Computes remaining rewrite output byte budget (`rewrite_output_budget` in `vacuum/run.c`).
///
/// # Safety
/// `out_bytes` and `err` must be valid.
pub(crate) unsafe fn sift_rs_vac_rewrite_output_budget(
    budget: u64,
    spent: u64,
    page_cost: u64,
    out_bytes: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_bytes` is writable.
        unsafe { out_bytes.write(vac_rewrite_output_budget(budget, spent, page_cost)) };
        Ok(())
    })
}

/// Evaluates index column-delta fold eligibility (`sift_f2_fold_due` in `vacuum/run.c`).
///
/// # Safety
/// `due_out` and `err` must be valid.
pub(crate) unsafe fn sift_rs_vac_index_fold_due(
    npages: u32,
    anchor_flags: u16,
    bytes: u64,
    ceiling: u32,
    min_pages: u32,
    due_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `due_out` is writable.
        unsafe {
            due_out.write(vac_index_fold_due(
                npages,
                anchor_flags,
                bytes,
                ceiling,
                min_pages,
            ));
        }
        Ok(())
    })
}

/// Sums reusable FSM blocks across size classes (`fsm_reusable_from_stats` in `vacuum/run.c`).
///
/// # Safety
/// `class_blocks` holds `nclasses` valid `u64`s; `total_out` and `err` are valid.
pub(crate) unsafe fn sift_rs_vac_fsm_reusable(
    class_blocks: *const u64,
    nclasses: c_int,
    total_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `class_blocks` holds `nclasses` readable elements.
        let s = unsafe { opt_slice(class_blocks, nclasses.max(0) as usize) };
        // SAFETY: `total_out` is writable.
        unsafe { total_out.write(vac_fsm_reusable_total(s)) };
        Ok(())
    })
}

/// Validates `sift.tier_cache_dir` (`check_tier_cache_dir`).
/// Returns null if valid, or a static NUL-terminated error detail string.
///
/// # Safety
/// `dir` and `data_dir` are nullable NUL-terminated C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_validate_cache_dir_raw(
    dir: *const c_char,
    data_dir: *const c_char,
) -> *const c_char {
    let d = if dir.is_null() {
        ""
    } else {
        // SAFETY: `dir` is a valid C string.
        unsafe { CStr::from_ptr(dir) }.to_str().unwrap_or("")
    };
    let dd = if data_dir.is_null() {
        None
    } else {
        // SAFETY: `data_dir` is a valid C string.
        unsafe { CStr::from_ptr(data_dir) }.to_str().ok()
    };
    match validate_tier_cache_dir(d, dd) {
        Ok(()) => core::ptr::null(),
        Err(e) if e.msg.contains("..") => {
            c"sift.tier_cache_dir must not contain \"..\" path components.".as_ptr()
        }
        Err(e) if e.msg.contains("outside") => {
            c"sift.tier_cache_dir must be outside the PostgreSQL data directory so base backups do not include it.".as_ptr()
        }
        Err(_) => {
            c"sift.tier_cache_dir must be empty or an absolute path shorter than 400 bytes."
                .as_ptr()
        }
    }
}

/// Computes SHM FileCache key hash, shard index, and home slot (`filecache.c`).
///
/// # Safety
/// Out pointers and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_fc_key_route(
    dir_hash: u64,
    hi: u64,
    lo: u64,
    idx: u32,
    hash_out: *mut u64,
    shard_out: *mut u32,
    home_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let h = fc_key_hash(dir_hash, hi, lo, idx);
        let (sh, home) = fc_shard_and_home(h);
        // SAFETY: out pointers are writable.
        unsafe {
            if !hash_out.is_null() {
                hash_out.write(h);
            }
            if !shard_out.is_null() {
                shard_out.write(sh);
            }
            if !home_out.is_null() {
                home_out.write(home);
            }
        }
        Ok(())
    })
}

/// Classifies a partition compaction maintenance request (`sift_f2_vac_request_compact`).
/// `class_out`: 0 = none, 1 = L0 P0, 2 = L0 P1, 3 = dead/cd P1, 4 = L2 P2.
///
/// # Safety
/// `class_out`, `urgency_out`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_vac_classify_compact_req(
    l0_count: u32,
    l0_threshold: u32,
    keep_dead: bool,
    single_dead_l0: bool,
    partition_dead_due: bool,
    cdpages: u32,
    cd_fold_max_pages: u32,
    planned: bool,
    class_out: *mut c_int,
    urgency_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (cls, urg) = match vac_classify_compact_request(
            l0_count,
            l0_threshold,
            keep_dead,
            single_dead_l0,
            partition_dead_due,
            cdpages,
            cd_fold_max_pages,
            planned,
        ) {
            VacCompactReqClass::None => (0, 0),
            VacCompactReqClass::L0UrgentP0 { urgency } => (1, urgency),
            VacCompactReqClass::L0ThresholdP1 { urgency } => (2, urgency),
            VacCompactReqClass::DeadOrCdP1 => (3, 0),
            VacCompactReqClass::L2P2 => (4, 0),
        };
        // SAFETY: out pointers are writable.
        unsafe {
            class_out.write(cls);
            urgency_out.write(urg);
        }
        Ok(())
    })
}
