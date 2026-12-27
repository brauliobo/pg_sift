/// Computes the budgeted dead-TID limit for a maintenance vacuum step (`vacuum_index.c`).
pub const fn tbl_vacuum_tid_limit(
    step_active: bool,
    step_spent: bool,
    used_bytes: u64,
    cap: u64,
    nindexes: i32,
) -> u64 {
    if !step_active {
        return u64::MAX;
    }
    if step_spent {
        return 0;
    }
    let remaining = cap.saturating_sub(used_bytes);
    let idx = if nindexes < 1 { 1u64 } else { nindexes as u64 };
    let tid_cost = 2u64 * (sift_abi::SIFT_RS_BLCKSZ as u64) * idx;
    remaining / tid_cost
}
