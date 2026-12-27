//! Safe-Rust analytical planner tail engines (`#![forbid(unsafe_code)]`) backing
//! `src/agg/plan/{adaptive_keys,all_rewrite,date_shift,filter,having_filter,key_push,lineage,mark_join,order,path_build,pg_hooks,placeholder,prednorm,rows_out,shared_reduce,shared_reduce_build,topn_rows,union_buckets}.c`.

pub mod adaptive_keys;
pub mod all_rewrite;
pub mod date_shift;
pub mod filter_plan;
pub mod having_filter;
pub mod host;
pub mod key_push;
pub mod lineage;
pub mod mark_join;
pub mod order_plan;
pub mod path_hooks;
pub mod placeholder;
pub mod prednorm;
pub mod rows_topn;
pub mod shared_reduce;
pub mod shared_reduce_build;
pub mod union_buckets;

use host::PlanTailHost;

/// Unified dispatch entry codes for `sift_rs_pt_run`.
pub(crate) const PT_ENTRY_ALL_SUBLINK_REWRITE: u32 = 1;
pub(crate) const PT_ENTRY_HAVING_TO_WHERE: u32 = 2;
pub(crate) const PT_ENTRY_HAVING_FILTER_PUSH: u32 = 3;
pub(crate) const PT_ENTRY_CTE_PRUNE_RESTATED: u32 = 4;
pub(crate) const PT_ENTRY_CTE_LINEAGE_REWRITE: u32 = 5;
pub const PT_ENTRY_DATE_SHIFT_DAY: u32 = 6;
pub(crate) const PT_ENTRY_DATE_DAY_SHIFTS: u32 = 7;
pub(crate) const PT_ENTRY_PLACE_DATE_SHIFT: u32 = 8;
pub(crate) const PT_ENTRY_KEY_PUSH: u32 = 9;
pub(crate) const PT_ENTRY_MARK_JOIN_UNNEST: u32 = 10;
pub(crate) const PT_ENTRY_IMPLIED_QUAL: u32 = 11;
pub(crate) const PT_ENTRY_DISTINCT_TESTS: u32 = 12;
pub(crate) const PT_ENTRY_NORMALIZE_OR: u32 = 13;
pub(crate) const PT_ENTRY_UNION_BUCKETS: u32 = 14;
pub(crate) const PT_ENTRY_ADAPTIVE_KEY_PLAN: u32 = 15;
pub(crate) const PT_ENTRY_SHARED_FLATTEN_VARS: u32 = 16;
pub(crate) const PT_ENTRY_SHARED_FACT_REDUCE: u32 = 17;
pub(crate) const PT_ENTRY_FILTER_TESTS_BOOL: u32 = 18;
pub(crate) const PT_ENTRY_FILTER_NATIVE_QUALS: u32 = 19;
pub const PT_ENTRY_PH_NULLED: u32 = 20;
pub(crate) const PT_ENTRY_PH_UNWRAP: u32 = 21;
pub(crate) const PT_ENTRY_PH_VALUES: u32 = 22;
pub(crate) const PT_ENTRY_PH_KEY: u32 = 23;
pub(crate) const PT_ENTRY_PH_ABOVE_JOIN: u32 = 24;
pub(crate) const PT_ENTRY_ORDER_PATHS: u32 = 25;
pub(crate) const PT_ENTRY_ORDER_PUSH_PATHS: u32 = 26;
pub(crate) const PT_ENTRY_ORDER_PATHLIST: u32 = 27;
pub(crate) const PT_ENTRY_ROWS_WINDOW_AGGS: u32 = 28;
pub(crate) const PT_ENTRY_ROWS_OUTPUTS: u32 = 29;
pub(crate) const PT_ENTRY_ROWS_QUIET: u32 = 30;
pub const PT_ENTRY_SUBPATH_HAS_GATHER: u32 = 31;
pub(crate) const PT_ENTRY_SERIAL_INPUT_PATH: u32 = 32;
pub(crate) const PT_ENTRY_PG_GSETS_PATH: u32 = 33;
pub(crate) const PT_ENTRY_PRICE_DISTINCT_SORTS: u32 = 34;
pub(crate) const PT_ENTRY_INVERT_PARENTS: u32 = 35;
pub(crate) const PT_ENTRY_DISTINCT_KEY_PRESENCE: u32 = 36;
pub(crate) const PT_ENTRY_SUBQUERY_ORDERED: u32 = 37;

#[inline]
fn arg(args: &[u64], i: usize) -> u64 {
    args.get(i).copied().unwrap_or(0)
}

#[inline]
fn set_out(out: &mut [u64], i: usize, val: u64) {
    if let Some(slot) = out.get_mut(i) {
        *slot = val;
    }
}

fn dispatch_single<H: PlanTailHost>(
    entry: u32,
    h: &H,
    args: &[u64],
) -> Result<Option<u64>, H::Error> {
    let (a0, a1, a2) = (arg(args, 0), arg(args, 1), arg(args, 2));
    let v = match entry {
        PT_ENTRY_ALL_SUBLINK_REWRITE => u64::from(all_rewrite::run_all_sublink_rewrite(h, a0)?),
        PT_ENTRY_HAVING_TO_WHERE => u64::from(all_rewrite::run_having_to_where(h, a0)?),
        PT_ENTRY_HAVING_FILTER_PUSH => u64::from(having_filter::run_having_filter_push(h, a0)?),
        PT_ENTRY_CTE_PRUNE_RESTATED => u64::from(lineage::run_cte_drop_restated_at(
            h,
            a0,
            a1,
            a2 as i64 as i32,
        )?),
        PT_ENTRY_CTE_LINEAGE_REWRITE => u64::from(lineage::run_cte_lineage_rewrite(h, a0)?),
        PT_ENTRY_PLACE_DATE_SHIFT => u64::from(date_shift::run_place_date_shift_key(h, a0, a1)?),
        PT_ENTRY_KEY_PUSH => u64::from(key_push::run_key_push(h, a0)?),
        PT_ENTRY_MARK_JOIN_UNNEST => u64::from(mark_join::run_mark_join_unnest(h, a0, a1 != 0)?),
        PT_ENTRY_IMPLIED_QUAL => prednorm::run_implied_qual(h, a0, a1)?,
        PT_ENTRY_DISTINCT_TESTS => prednorm::run_distinct_tests(h, a0)?,
        PT_ENTRY_ADAPTIVE_KEY_PLAN => {
            adaptive_keys::run_try_adaptive_key_plan(h, a0, a1, a2, arg(args, 3))?
        }
        PT_ENTRY_SHARED_FLATTEN_VARS => shared_reduce::flatten_join_vars(h, a0, a1)?,
        PT_ENTRY_SHARED_FACT_REDUCE => u64::from(shared_reduce::run_shared_fact_reduce(h, a0)?),
        PT_ENTRY_FILTER_TESTS_BOOL => filter_plan::run_tests_bool_qual(h, a0)?,
        PT_ENTRY_FILTER_NATIVE_QUALS => filter_plan::run_native_filter_quals(h, a0)?,
        PT_ENTRY_PH_NULLED => u64::from(placeholder::run_nulled_placeholder(h, a0, a1)?),
        PT_ENTRY_PH_UNWRAP => placeholder::run_placeholder_unwrap(h, a0, a1)?,
        PT_ENTRY_PH_ABOVE_JOIN => placeholder::below_join_as_null(h, a0)?,
        PT_ENTRY_ORDER_PATHLIST => {
            order_plan::run_order_pathlist(h, a0, a1, a2, arg(args, 3), arg(args, 4))?
        }
        PT_ENTRY_ROWS_WINDOW_AGGS => rows_topn::run_rows_window_aggs(h, a0)?,
        PT_ENTRY_ROWS_OUTPUTS => u64::from(rows_topn::run_rows_outputs(h)?),
        PT_ENTRY_SUBPATH_HAS_GATHER => u64::from(path_hooks::subpath_has_gather(h, a0)?),
        PT_ENTRY_SERIAL_INPUT_PATH => path_hooks::serial_input_path(h, a0, a1)?,
        PT_ENTRY_PG_GSETS_PATH => path_hooks::run_postgres_groupingsets_path(
            h,
            a0,
            a1,
            a2,
            arg(args, 3),
            arg(args, 4),
            arg(args, 5),
            arg(args, 6),
            arg(args, 7),
            arg(args, 8) != 0,
        )?,
        PT_ENTRY_PRICE_DISTINCT_SORTS => {
            u64::from(path_hooks::run_price_distinct_sorts(h, a0, a1)?)
        }
        PT_ENTRY_INVERT_PARENTS => u64::from(path_hooks::run_invert_parents(h, a0)?),
        PT_ENTRY_DISTINCT_KEY_PRESENCE => u64::from(path_hooks::run_distinct_key_presence(h, a0)?),
        _ => return Ok(None),
    };
    Ok(Some(v))
}

/// Executes one plan-tail entry in safe Rust.
pub fn run_plan_tail_entry<H: PlanTailHost>(
    entry: u32,
    h: &H,
    args: &[u64],
    out: &mut [u64],
) -> Result<(), H::Error> {
    if let Some(v) = dispatch_single(entry, h, args)? {
        set_out(out, 0, v);
        return Ok(());
    }
    let (a0, a1, a2) = (arg(args, 0), arg(args, 1), arg(args, 2));
    match entry {
        PT_ENTRY_DATE_SHIFT_DAY => {
            if let Some((base, days)) = date_shift::union_date_shift_day(h, a0)? {
                set_out(out, 0, 1);
                set_out(out, 1, base);
                set_out(out, 2, days as i64 as u64);
            }
        }
        PT_ENTRY_DATE_DAY_SHIFTS => {
            if let Some((base, shifts)) = date_shift::union_day_shifts(h, args)? {
                set_out(out, 0, 1);
                set_out(out, 1, base);
                for (i, s) in shifts.into_iter().enumerate() {
                    set_out(out, 2 + i, s);
                }
            }
        }
        PT_ENTRY_NORMALIZE_OR => prednorm::run_normalize_or_membership(h, a0)?,
        PT_ENTRY_UNION_BUCKETS => {
            let (changed, max_arms) = union_buckets::run_union_buckets_rewrite(h, a0)?;
            set_out(out, 0, u64::from(changed));
            set_out(out, 1, max_arms as u64);
        }
        PT_ENTRY_PH_VALUES => {
            let (ok, res) = placeholder::run_placeholder_values(h, a0)?;
            set_out(out, 0, u64::from(ok));
            set_out(out, 1, res);
        }
        PT_ENTRY_PH_KEY => {
            let (ok, res, unm) = placeholder::run_placeholder_key(h, a0)?;
            set_out(out, 0, u64::from(ok));
            set_out(out, 1, res);
            set_out(out, 2, u64::from(unm));
        }
        PT_ENTRY_ORDER_PATHS => order_plan::run_order_paths(h, a0, a1)?,
        PT_ENTRY_ORDER_PUSH_PATHS => order_plan::run_order_push_paths(h, a0, a1, a2)?,
        PT_ENTRY_ROWS_QUIET => {
            let (ok, unbounded) = rows_topn::run_rows_quiet(h)?;
            set_out(out, 0, u64::from(ok));
            set_out(out, 1, u64::from(unbounded));
        }
        PT_ENTRY_SUBQUERY_ORDERED => {
            path_hooks::run_subquery_ordered(h, a0, a1, a2 as u32, arg(args, 3), arg(args, 4))?;
        }
        _ => {}
    }
    Ok(())
}
