pub use crate::f2::storage::abi::CTierReadReq;
use core::ffi::{CStr, c_char, c_int};
use sift_f2_compact::vacuum::{
    VacClassifyCompactRequestArgs, VacCompactReqClass, vac_classify_compact_request,
    vac_defer_l2_tiered, vac_fsm_reusable_total, vac_index_fold_due, vac_rewrite_output_budget,
};
use sift_f2_tier::cache::{fc_key_hash, fc_shard_and_home};
use sift_f2_tier::policy::validate_tier_cache_dir;
/* ---- Tier curl / cache shims ---- */
/* ---- Vacuum plan / seal / run shims ---- */
pub(crate) unsafe fn sift_rs_vac_defer_l2_tiered(
    total_bytes: u64,
    total_rows: u64,
    total_dead: u64,
    now_us: i64,
    built_us: i64,
    defer_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let defer = vac_defer_l2_tiered(total_bytes, total_rows, total_dead, now_us, built_us);
    unsafe { defer_out.write(defer) };
    Ok(())
}
pub(crate) unsafe fn sift_rs_vac_rewrite_output_budget(
    budget: u64,
    spent: u64,
    page_cost: u64,
    out_bytes: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe { out_bytes.write(vac_rewrite_output_budget(budget, spent, page_cost)) };
    Ok(())
}
pub(crate) unsafe fn sift_rs_vac_index_fold_due(
    npages: u32,
    anchor_flags: u16,
    bytes: u64,
    ceiling: u32,
    min_pages: u32,
    due_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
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
}
pub(crate) unsafe fn sift_rs_vac_fsm_reusable(
    class_blocks: &[u64],

    total_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = class_blocks;
        total_out.write(vac_fsm_reusable_total(s));
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_tier_validate_cache_dir_raw(
    dir: *const c_char,
    data_dir: *const c_char,
) -> *const c_char {
    unsafe {
        let d = if dir.is_null() {
            ""
        } else {
            CStr::from_ptr(dir).to_str().unwrap_or("")
        };
        let dd = if data_dir.is_null() {
            None
        } else {
            CStr::from_ptr(data_dir).to_str().ok()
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
}
pub(crate) unsafe fn sift_rs_fc_key_route(
    dir_hash: u64,
    hi: u64,
    lo: u64,
    idx: u32,
    hash_out: *mut u64,
    shard_out: *mut u32,
    home_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    let h = fc_key_hash(dir_hash, hi, lo, idx);
    let (sh, home) = fc_shard_and_home(h);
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
}
pub(crate) struct SiftRsVacClassifyCompactReqArgs {
    pub(crate) l0_count: u32,
    pub(crate) l0_threshold: u32,
    pub(crate) keep_dead: bool,
    pub(crate) single_dead_l0: bool,
    pub(crate) partition_dead_due: bool,
    pub(crate) cdpages: u32,
    pub(crate) cd_fold_max_pages: u32,
    pub(crate) planned: bool,
    pub(crate) class_out: *mut c_int,
    pub(crate) urgency_out: *mut u32,
}
pub(crate) unsafe fn sift_rs_vac_classify_compact_req(
    SiftRsVacClassifyCompactReqArgs {
        l0_count,
        l0_threshold,
        keep_dead,
        single_dead_l0,
        partition_dead_due,
        cdpages,
        cd_fold_max_pages,
        planned,
        class_out,
        urgency_out,
    }: SiftRsVacClassifyCompactReqArgs,
) -> Result<(), sift_host::SiftError> {
    let (cls, urg) = match vac_classify_compact_request(VacClassifyCompactRequestArgs {
        l0_count,
        l0_threshold,
        keep_dead,
        single_dead_l0,
        partition_dead_due,
        cdpages,
        cd_fold_max_pages,
        planned,
    }) {
        VacCompactReqClass::None => (0, 0),
        VacCompactReqClass::L0UrgentP0 { urgency } => (1, urgency),
        VacCompactReqClass::L0ThresholdP1 { urgency } => (2, urgency),
        VacCompactReqClass::DeadOrCdP1 => (3, 0),
        VacCompactReqClass::L2P2 => (4, 0),
    };
    unsafe {
        class_out.write(cls);
        urgency_out.write(urg);
    }
    Ok(())
}
