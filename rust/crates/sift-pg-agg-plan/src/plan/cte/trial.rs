#[derive(Debug)]
pub struct SiftRsRankSortEligibleArgs {
    pub bound: bool,
    pub parallel: bool,
    pub plan_rows: f64,
    pub min_rows: f64,
    pub num_cols: i32,
    pub max_keys: i32,
    pub all_keys_ok: bool,
    pub single_int_cmp: bool,
}
pub fn sift_rs_rank_sort_eligible(
    SiftRsRankSortEligibleArgs {
        bound,
        parallel,
        plan_rows,
        min_rows,
        num_cols,
        max_keys,
        all_keys_ok,
        single_int_cmp,
    }: SiftRsRankSortEligibleArgs,
) -> bool {
    if bound || parallel || plan_rows < min_rows || num_cols < 1 || num_cols > max_keys {
        return false;
    }
    if !all_keys_ok {
        return false;
    }
    num_cols > 1 || !single_int_cmp
}
pub unsafe fn sift_rs_cte_copy_cap(
    copies: i32,
    body_copies: *const i32,
    body_expanded: *const i32,
    n_body: u32,
    max_copies: i32,
    max_nested: i32,
) -> i32 {
    let cap = if copies > 1 { max_nested } else { max_copies };
    let mut limit = (cap / copies.max(1)).max(1);
    if !body_copies.is_null() && !body_expanded.is_null() && n_body > 0 {
        let (bc, be) = unsafe {
            (
                crate::guard::opt_slice(body_copies, n_body as usize),
                crate::guard::opt_slice(body_expanded, n_body as usize),
            )
        };
        for (&c, &exp) in bc.iter().zip(be.iter()) {
            if c > 0 {
                let bound = 1 + (max_copies - exp) / c;
                if bound < limit {
                    limit = bound;
                }
            }
        }
    }
    limit
}
