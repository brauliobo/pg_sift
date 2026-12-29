use crate::plan::consts::{
    SAGG_P_RADIX_GROUPED_INT as SAGG_P_RADIX_GROUPED,
    SAGG_P_RADIX_UNGROUPED_DIST_INT as SAGG_P_RADIX_UNGROUPED_DIST, SAGG_P_ROWS_INT as SAGG_P_ROWS,
    SAGG_P_TWO_STAGE_INT as SAGG_P_TWO_STAGE,
};
use core::ffi::{c_char, c_int};
use sift_abi::agg::{
    SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_C_F64, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR,
    SAGG_MAX, SAGG_MIN, SAGG_SUM, SAGG_SUM_DISTINCT,
};
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_ht::hash::hash1;
use sift_pg_agg_exec::consts::{CALL_OFF_KIND, SIFT_AGG_CALL_SIZE, SPEC_OFF_AGG, SPEC_OFF_NAGGS};
use sift_pg_base::abi::consts::SIFT_PAR_MIN_SHARE_BYTES;
const SIFT_PAR_LOCAL_BYTES: u64 = 32 << 20;
use crate::plan::consts::{
    SIFT_RADIX_CHUNK_SIZE_COST as SIFT_RADIX_CHUNK_SIZE,
    SIFT_RADIX_DSM_POOL_MAX_BYTES_COST as SIFT_RADIX_DSM_POOL_MAX_BYTES,
};
use sift_pg_base::abi::consts::SIFT_PAR_SCAN_BYTES;
const SIFT_PAR_POOL_BIG_GROUPS: f64 = 400_000.0;
const SIFT_PAR_POOL_BIG: f64 = 1.5;
const SIFT_PAR_POOL_SAFETY: f64 = 1.25;
const SIFT_PAR_DIST_FLAT_SHARE: f64 = 0.3;
use crate::plan::consts::{
    SIFT_HT_MIN_SLOTS_WORD as SIFT_HT_MIN_SLOTS, SIFT_MEM_EXACT_BLOCK_WORD as SIFT_MEM_EXACT_BLOCK,
};
use sift_pg_agg_exec::abi::vec::{SIFT_HT_MAX_LOAD_DEN, SIFT_HT_MAX_LOAD_NUM};
pub fn sift_agg_par_strategy_name(strategy: c_int) -> *const c_char {
    match strategy {
        SAGG_P_TWO_STAGE => c"two-stage".as_ptr(),
        SAGG_P_RADIX_GROUPED => c"radix".as_ptr(),
        SAGG_P_RADIX_UNGROUPED_DIST => c"radix distinct".as_ptr(),
        SAGG_P_ROWS => c"row Top-N".as_ptr(),
        _ => c"serial".as_ptr(),
    }
}
pub unsafe extern "C" fn sift_agg_par_count_distinct(
    spec: *const sift_abi::handles::SiftAggSpec,
) -> u32 {
    unsafe {
        let base = spec.cast::<u8>();
        let (naggs, agg_ptr) = (
            core::ptr::read_unaligned(base.add(SPEC_OFF_NAGGS).cast::<i32>()),
            core::ptr::read_unaligned(base.add(SPEC_OFF_AGG).cast::<*const u8>()),
        );
        if agg_ptr.is_null() || naggs <= 0 {
            return 0;
        }
        let mut n = 0u32;
        for j in 0..naggs as usize {
            let kind = core::ptr::read_unaligned(
                agg_ptr
                    .add(j * SIFT_AGG_CALL_SIZE + CALL_OFF_KIND)
                    .cast::<u32>(),
            );
            if matches!(
                kind,
                SAGG_COUNT_DISTINCT | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT
            ) {
                n += 1;
            }
        }
        n
    }
}
pub fn sift_rs_par_share(
    slot_bytes: u64,
    stage_cap: u32,
    n_parts: u32,
    is_ungrouped_dist: bool,
) -> u64 {
    let staging = u64::from(stage_cap) * u64::from(n_parts);
    let avail = slot_bytes.saturating_sub(staging);
    let owners = if is_ungrouped_dist { 2u64 } else { 1u64 };
    (avail / owners).clamp(SIFT_PAR_MIN_SHARE_BYTES, SIFT_PAR_LOCAL_BYTES)
}
pub fn sift_rs_par_local_cap(
    slot_bytes: u64,
    budget: u64,
    direct_bytes: usize,
    scan_bytes: usize,
    is_ungrouped_dist: bool,
) -> u64 {
    if slot_bytes == 0 {
        return budget;
    }
    let fixed = direct_bytes as u64 + (scan_bytes as u64).min(SIFT_PAR_SCAN_BYTES);
    let owners = if is_ungrouped_dist { 2u64 } else { 1u64 };
    let rem = slot_bytes.saturating_sub(fixed) / owners;
    budget.min(rem.max(SIFT_PAR_MIN_SHARE_BYTES))
}
#[derive(Debug)]
pub struct SiftRsParChunkBudgetArgs {
    pub rows: f64,
    pub groups_est: f64,
    pub nparticipants: c_int,
    pub radix_nparts: u32,
    pub naggs: c_int,
    pub nkeys: c_int,
    pub ndist: u32,
    pub lean_dist: bool,
    pub rec_hdr_size: usize,
    pub dist_rec_size: usize,
    pub agg_acc_size: usize,
    pub hash_mem_limit: u64,
}
pub fn sift_rs_par_chunk_budget(
    SiftRsParChunkBudgetArgs {
        rows,
        groups_est,
        nparticipants,
        radix_nparts,
        naggs,
        nkeys,
        ndist,
        lean_dist,
        rec_hdr_size,
        dist_rec_size,
        agg_acc_size,
        hash_mem_limit,
    }: SiftRsParChunkBudgetArgs,
) -> f64 {
    let groups = groups_est.max(1.0);
    let np = f64::from(nparticipants);
    let rec_size = rec_hdr_size as f64 + (naggs as f64) * (agg_acc_size as f64) + 32.0;
    let group_recs = np * groups * (1.0 - (-rows / np / groups).exp());
    let mut bytes = if ndist == 0 {
        group_recs * rec_size
    } else if !lean_dist {
        rows * (rec_hdr_size as f64 + 32.0)
    } else if nkeys == 0 {
        rows * SIFT_PAR_DIST_FLAT_SHARE * (dist_rec_size as f64 + 8.0)
    } else {
        rows * (dist_rec_size as f64 + 8.0 * f64::from(nkeys + 2)) + group_recs * rec_size
    };
    let mult = if groups >= SIFT_PAR_POOL_BIG_GROUPS {
        SIFT_PAR_POOL_BIG
    } else {
        SIFT_PAR_POOL_SAFETY
    };
    bytes = bytes * mult + f64::from(radix_nparts) * SIFT_RADIX_CHUNK_SIZE;
    let cap = (hash_mem_limit as f64 * 0.50).min(SIFT_RADIX_DSM_POOL_MAX_BYTES);
    cap.min(bytes)
}
pub unsafe fn sift_rs_par_add_u64s(dst: *mut u64, src: *const u64, n: usize) {
    for i in 0..n {
        unsafe { *dst.add(i) = (*dst.add(i)).wrapping_add(*src.add(i)) };
    }
}
#[derive(Debug)]
pub struct SiftRsParUnitExcludedArgs {
    pub active: bool,
    pub known: bool,
    pub worst_null: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub desc: bool,
    pub best_val: i64,
    pub bound_val: i64,
    pub zone_ordered: bool,
    pub stop_out: *mut bool,
}
pub unsafe fn sift_rs_par_unit_excluded(
    SiftRsParUnitExcludedArgs {
        active,
        known,
        worst_null,
        nulls_first,
        ties,
        desc,
        best_val,
        bound_val,
        zone_ordered,
        stop_out,
    }: SiftRsParUnitExcludedArgs,
) -> bool {
    unsafe {
        *stop_out = false;
        if !active || !known {
            return false;
        }
        if worst_null {
            if !nulls_first {
                return false;
            }
        } else {
            let keep = if ties {
                if desc {
                    best_val >= bound_val
                } else {
                    best_val <= bound_val
                }
            } else if desc {
                best_val > bound_val
            } else {
                best_val < bound_val
            };
            if keep {
                return false;
            }
        }
        *stop_out = zone_ordered;
        true
    }
}
pub fn sift_rs_par_ht_growth(
    count: u32,
    capacity: u32,
    grow_at: u32,
    inline_ext: bool,
    ext_cap: u32,
    ext_stride: u32,
    rows: u32,
) -> u64 {
    let (groups, mut growth) = (u64::from(count) + u64::from(rows), 0u64);
    if groups > u64::from(grow_at) {
        let mut cap = u64::from(capacity).max(SIFT_HT_MIN_SLOTS);
        while groups > cap * SIFT_HT_MAX_LOAD_NUM / SIFT_HT_MAX_LOAD_DEN {
            cap *= 2;
        }
        growth += cap * 65 + 2 * SIFT_MEM_EXACT_BLOCK;
    }
    if !inline_ext && groups > u64::from(ext_cap) {
        let mut cap = u64::from(ext_cap).max(SIFT_HT_MIN_SLOTS);
        while cap < groups {
            cap *= 2;
        }
        let prev = u64::from(ext_cap).min(cap / 2);
        growth += (cap + cap / 2 - prev) * u64::from(ext_stride) + SIFT_MEM_EXACT_BLOCK;
    }
    growth
}
pub fn sift_rs_par_scope_mergeable(kind: u32, arg_class: u32, exact_float: bool) -> bool {
    match kind {
        SAGG_COUNT_STAR | SAGG_COUNT | SAGG_COUNT_DISTINCT | SAGG_MIN | SAGG_MAX => true,
        SAGG_SUM | SAGG_AVG => !exact_float || arg_class != SAGG_C_F64,
        _ => false,
    }
}
pub fn sift_rs_par_zone_bound_type(typid: u32) -> bool {
    matches!(
        typid,
        INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
    )
}
pub fn sift_rs_par_plain_set_hash(set_idx: u32) -> u64 {
    hash1(u64::from(set_idx))
}
