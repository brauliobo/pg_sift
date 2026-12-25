//! Safe Rust planner & join-analysis engines for `src/agg/join/`.
//!
//! All modules here are `#![forbid(unsafe_code)]` and interact with PostgreSQL AST/Path
//! structures exclusively through the [`host::JoinHost`] callback trait.

pub mod common_ops;
pub mod cut_param_ops;
pub mod dim_guard_ops;
pub mod dim_guard_tree;
pub mod empty_reads_ops;
pub mod host;
pub mod host_ops;
pub mod join_path_ops;
pub mod pairs_ops;
pub mod period_ops;
pub mod raise_order_cut;
pub mod raise_order_ops;
pub mod rels_ops;
pub mod seed_ops;
pub mod td_order_ops;

use host::JoinHost;

fn unpack7(args: &[u64]) -> [u64; 7] {
    let mut a = [0u64; 7];
    let n = args.len().min(7);
    a[..n].copy_from_slice(&args[..n]);
    a
}

fn put(out: &mut [u64], vals: &[u64]) {
    for (dst, &v) in out.iter_mut().zip(vals.iter()) {
        *dst = v;
    }
}

macro_rules! run_arms {
    ($entry:expr, $out:expr, $( $id:literal => $kind:ident : $expr:expr ),* $(,)?) => {
        match $entry {
            $( $id => run_arms!(@set $out, $kind, $expr), )*
            _ => {}
        }
    };
    (@set $out:expr, b, $expr:expr) => { put($out, &[u64::from($expr)]) };
    (@set $out:expr, u, $expr:expr) => { put($out, &[$expr]) };
    (@set $out:expr, f, $expr:expr) => { put($out, &[($expr).to_bits()]) };
    (@set $out:expr, v, $expr:expr) => { $expr };
    (@set $out:expr, s, $expr:expr) => { put($out, &$expr) };
}

/// Dispatches a single `agg/join` entrypoint against `h`, writing outputs to `out`.
pub fn run_entry<H: JoinHost>(
    h: &H,
    entry: u32,
    args: &[u64],
    out: &mut [u64],
) -> Result<(), H::Error> {
    let [a0, a1, a2, a3, a4, a5, a6] = unpack7(args);
    run_arms!(entry, out,
        1 => b: common_ops::key_types_agree(h, a0 as u32, a1 as u32, a2 as u32)?,
        2 => b: common_ops::key_type_ok(h, a0 as u32)?,
        3 => b: common_ops::ec_equates(h, a0)?,
        4 => b: common_ops::std_ec_ops(h, a0)?,
        5 => b: common_ops::join_for_clauses(h, a0, a1)?,
        6 => s: { let (op, ns) = common_ops::join_key_op(h, a0, a1 != 0)?; [op, u64::from(ns)] },
        7 => s: { let mut l = a2 != 0; let ok = common_ops::dim_rel_readable_lim(h, a0, a1, &mut l)?; [u64::from(ok), u64::from(l)] },
        8 => s: { let (b, sp, sr) = common_ops::dim_dense_bytes(h, a0, a1, a2 as u32, a3 as i32, a4, a5 as u32, a6)?; [b.to_bits(), sp.to_bits(), u64::from(sr)] },
        9 => b: common_ops::dim_rel_ok(h, a0, a1, a2 as i32)?,
        10 => b: common_ops::dim_rel_passes(h, a0, a1, a2 as i32, a3 as u32, a4 != 0)?,
        11 => b: common_ops::in_target(h, a0, a1)?,
        12 => f: common_ops::charge_and_lift(h, a0, a1, f64::from_bits(a2), f64::from_bits(a3), f64::from_bits(a4), a5)?,
        20 => b: rels_ops::search_quals_raise(h, a0)?,
        21 => s: match rels_ops::path_raises_lookup(h, a0, a1, a2)? { Some(v) => [1, u64::from(v)], None => [0, 0] },
        22 => v: rels_ops::path_raises_store(h, a0, a1, a2, a3 != 0)?,
        23 => b: rels_ops::rels_have_index(h, a0, a1)?,
        24 => b: rels_ops::query_touches_sift(h, a0)?,
        25 => u: rels_ops::child_resno(h, a0, a1 as u32, a2 as i32)? as u64,
        26 => b: rels_ops::target_has(h, a0, a1 as u32, a2 as i32)?,
        27 => b: rels_ops::relids_have_volatile_rte(h, a0, a1)?,
        28 => b: rels_ops::relids_have_volatile_quals(h, a0, a1)?,
        29 => b: rels_ops::join_expr_in_targets(h, a0, a1, a2, a3 != 0)?,
        30 => f: rels_ops::batch_path_rows(h, a0)?,
        31 => s: { let (f, ns) = rels_ops::collect_lateral(h, a0, a1, a2 != 0)?; [f, ns] },
        32 => b: rels_ops::fact_needs_elem(h, a0, a1, a2 as u32)?,
        40 => b: { let sf = h.bms_read(a3)?; cut_param_ops::param_scan_covers_sf_rels(h, a0, a1, a2, &sf, args.get(4..).unwrap_or(&[]))? },
        50 => b: period_ops::place_period(h, a0, a1)?,
        51 => b: period_ops::place_bound(h, a0, a1, a2)?,
        52 => b: period_ops::make_periods(h, a0, a1, a2)?,
        60 => s: { let (act, repl) = pairs_ops::pair_var_step(h, a0, a1, a2, a3 as i32, a4 as i32)?; [act as u64, repl] },
        61 => b: pairs_ops::placeholder_is_expr(h, a0, a1)?,
        62 => b: pairs_ops::join_placeholder_in_quals(h, a0, a1)?,
        63 => b: pairs_ops::seed_resid(h, a0, a1, a2)?,
        64 => b: pairs_ops::has_custom_path(h, a0, a1 != 0)?,
        65 => b: pairs_ops::path_raises(h, a0, a1, a2)?,
        66 => b: pairs_ops::search_paths_raise(h, a0, a1, a2, a3, a4)?,
        67 => b: pairs_ops::need_block(h, a0)?,
        68 => b: pairs_ops::whole_input_block(h, a0, a1, a2 != 0)?,
        69 => b: pairs_ops::subquery_blocking(h, a0, a1)?,
        70 => b: pairs_ops::rel_index_key(h, a0, a1, a2)?,
        80 => b: seed_ops::seed_dims(h, a0, a1, a2, a3, a4 != 0)?,
        81 => u: seed_ops::spec_ext(h, a0, a1)?,
        90 => s: { let (ok, sp) = td_order_ops::prep_test_dim(h, a0, a1, a2, a3)?; [u64::from(ok), u64::from(sp)] },
        91 => b: td_order_ops::preserved_exists_reads(h, a0, a1, a2 != 0)?,
        100 => u: { let set = raise_order_cut::join_cut_rels(h, a0, a1)?; h.bms_build(&set)? },
        101 => s: { let (r, nr, eq) = raise_order_ops::fact_empty_reads(h, a0, a1, a2, a3, a4)?; [r as u64, nr, u64::from(eq)] },
        102 => b: raise_order_ops::raise_order_ok(h, a0, a1, a2, a3, a4)?,
        103 => b: raise_order_ops::rows_quiet(h, a0, a1, a2)?,
        110 => v: join_path_ops::materialize_inner(h, a0, a1, a2, a3, a4 as i32, a5)?,
        111 => v: join_path_ops::join_paths(h, a0, a1, a2, a3, a4 as i32, a5)?,
        120 => u: dim_guard_ops::guard_paths(h, a0, a1)?,
        121 => b: dim_guard_ops::dim_provably_non_empty(h, a0, a1, a2 != 0)?,
        122 => b: { let dr = h.bms_read(a2)?; dim_guard_ops::dim_expr_non_null(h, a0, a1, &dr)? },
        123 => b: dim_guard_ops::eq_builtin_nonraising(h, a0, a1, a2)?,
        124 => b: dim_guard_ops::join_dim_provably_non_empty(h, a0, a1, a2)?,
        125 => b: dim_guard_ops::shape_dim_provably_non_empty(h, a0, a1)?,
        126 => b: dim_guard_tree::shape_strict_clauses_cover(h, a0, a1, a2, a3 != 0)?,
        127 => s: { let (ok, g, ar) = dim_guard_tree::raw_dim_guards(h, a0, a1, a2, a3, a4 as usize, a5 as usize)?; [u64::from(ok), g as u64, ar as u64] },
        128 => s: { let (ok, g, ar) = dim_guard_tree::shape_dim_guards(h, a0, a1, a2, a3 as usize)?; [u64::from(ok), g as u64, ar as u64] },
        130 => u: empty_reads_ops::own_paths(h, a0, a1)?,
        131 => s: { let (r, nr, pr) = empty_reads_ops::empty_reads_of(h, a0, a1, a2, a3 as u32, a4, (a5 & 1) != 0, ((a5 >> 1) & 1) != 0, ((a5 >> 2) & 1) != 0, ((a5 >> 3) & 1) != 0)?; [r as u64, nr, pr] },
        132 => b: empty_reads_ops::probe_key_first(h, a0, a1, a2 as u32, a3)?,
        133 => b: empty_reads_ops::arm_case_covered(h, a0, a1, a2)?,
        134 => b: empty_reads_ops::lateral_arm_post_join_safe(h, a0, a1, a2)?,
        135 => s: { let (ok, m) = empty_reads_ops::dim_mask_eval(h, a0, a1, true)?; [u64::from(ok), m as u64] },
        136 => u: empty_reads_ops::dim_null_skip_mask(h, a0, a1, a2)? as u64,
        137 => b: empty_reads_ops::dim_null_skip_supported(h, a0, a1 as u32)?,
    );
    Ok(())
}
