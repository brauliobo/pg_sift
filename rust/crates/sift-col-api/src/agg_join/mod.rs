//! Safe Rust planner & join-analysis engines for `src/agg/join/`.
//!
//! All modules here are `#![forbid(unsafe_code)]` and interact with PostgreSQL AST/Path
//! structures exclusively through the [`host::JoinHost`] callback trait.

pub mod common;
pub mod cut_param;
pub mod dim_guard;
pub mod dim_guard_tree;
pub mod empty_reads;
pub mod host;
pub mod host_ops;
pub mod join_path;
pub mod pairs;
pub mod period;
pub mod raise_order;
pub mod raise_order_cut;
pub mod rels;
pub mod seed;
pub mod td_order;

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
        1 => b: crate::agg_join::common::key_types_agree(h, a0 as u32, a1 as u32, a2 as u32)?,
        2 => b: crate::agg_join::common::key_type_ok(h, a0 as u32)?,
        3 => b: crate::agg_join::common::ec_equates(h, a0)?,
        4 => b: crate::agg_join::common::std_ec_ops(h, a0)?,
        5 => b: crate::agg_join::common::join_for_clauses(h, a0, a1)?,
        6 => s: { let (op, ns) = crate::agg_join::common::join_key_op(h, a0, a1 != 0)?; [op, u64::from(ns)] },
        7 => s: { let mut l = a2 != 0; let ok = crate::agg_join::common::dim_rel_readable_lim(h, a0, a1, &mut l)?; [u64::from(ok), u64::from(l)] },
        8 => s: { let (b, sp, sr) = crate::agg_join::common::dim_dense_bytes(h, a0, a1, a2 as u32, a3 as i32, a4, a5 as u32, a6)?; [b.to_bits(), sp.to_bits(), u64::from(sr)] },
        9 => b: crate::agg_join::common::dim_rel_ok(h, a0, a1, a2 as i32)?,
        10 => b: crate::agg_join::common::dim_rel_passes(h, a0, a1, a2 as i32, a3 as u32, a4 != 0)?,
        11 => b: crate::agg_join::common::in_target(h, a0, a1)?,
        12 => f: crate::agg_join::common::charge_and_lift(h, a0, a1, f64::from_bits(a2), f64::from_bits(a3), f64::from_bits(a4), a5)?,
        20 => b: crate::agg_join::rels::search_quals_raise(h, a0)?,
        21 => s: match crate::agg_join::rels::path_raises_lookup(h, a0, a1, a2)? { Some(v) => [1, u64::from(v)], None => [0, 0] },
        22 => v: crate::agg_join::rels::path_raises_store(h, a0, a1, a2, a3 != 0)?,
        23 => b: crate::agg_join::rels::rels_have_index(h, a0, a1)?,
        24 => b: crate::agg_join::rels::query_touches_sift(h, a0)?,
        25 => u: crate::agg_join::rels::child_resno(h, a0, a1 as u32, a2 as i32)? as u64,
        26 => b: crate::agg_join::rels::target_has(h, a0, a1 as u32, a2 as i32)?,
        27 => b: crate::agg_join::rels::relids_have_volatile_rte(h, a0, a1)?,
        28 => b: crate::agg_join::rels::relids_have_volatile_quals(h, a0, a1)?,
        29 => b: crate::agg_join::rels::join_expr_in_targets(h, a0, a1, a2, a3 != 0)?,
        30 => f: crate::agg_join::rels::batch_path_rows(h, a0)?,
        31 => s: { let (f, ns) = crate::agg_join::rels::collect_lateral(h, a0, a1, a2 != 0)?; [f, ns] },
        32 => b: crate::agg_join::rels::fact_needs_elem(h, a0, a1, a2 as u32)?,
        40 => b: { let sf = h.bms_read(a3)?; crate::agg_join::cut_param::param_scan_covers_sf_rels(h, a0, a1, a2, &sf, args.get(4..).unwrap_or(&[]))? },
        50 => b: crate::agg_join::period::place_period(h, a0, a1)?,
        51 => b: crate::agg_join::period::place_bound(h, a0, a1, a2)?,
        52 => b: crate::agg_join::period::make_periods(h, a0, a1, a2)?,
        60 => s: { let (act, repl) = crate::agg_join::pairs::pair_var_step(h, a0, a1, a2, a3 as i32, a4 as i32)?; [act as u64, repl] },
        61 => b: crate::agg_join::pairs::placeholder_is_expr(h, a0, a1)?,
        62 => b: crate::agg_join::pairs::join_placeholder_in_quals(h, a0, a1)?,
        63 => b: crate::agg_join::pairs::seed_resid(h, a0, a1, a2)?,
        64 => b: crate::agg_join::pairs::has_custom_path(h, a0, a1 != 0)?,
        65 => b: crate::agg_join::pairs::path_raises(h, a0, a1, a2)?,
        66 => b: crate::agg_join::pairs::search_paths_raise(h, a0, a1, a2, a3, a4)?,
        67 => b: crate::agg_join::pairs::need_block(h, a0)?,
        68 => b: crate::agg_join::pairs::whole_input_block(h, a0, a1, a2 != 0)?,
        69 => b: crate::agg_join::pairs::subquery_blocking(h, a0, a1)?,
        70 => b: crate::agg_join::pairs::rel_index_key(h, a0, a1, a2)?,
        80 => b: crate::agg_join::seed::seed_dims(h, a0, a1, a2, a3, a4 != 0)?,
        81 => u: crate::agg_join::seed::spec_ext(h, a0, a1)?,
        90 => s: { let (ok, sp) = crate::agg_join::td_order::prep_test_dim(h, a0, a1, a2, a3)?; [u64::from(ok), u64::from(sp)] },
        91 => b: crate::agg_join::td_order::preserved_exists_reads(h, a0, a1, a2 != 0)?,
        100 => u: { let set = raise_order_cut::join_cut_rels(h, a0, a1)?; h.bms_build(&set)? },
        101 => s: { let (r, nr, eq) = crate::agg_join::raise_order::fact_empty_reads(h, a0, a1, a2, a3, a4)?; [r as u64, nr, u64::from(eq)] },
        102 => b: crate::agg_join::raise_order::raise_order_ok(h, a0, a1, a2, a3, a4)?,
        103 => b: crate::agg_join::raise_order::rows_quiet(h, a0, a1, a2)?,
        110 => v: crate::agg_join::join_path::materialize_inner(h, a0, a1, a2, a3, a4 as i32, a5)?,
        111 => v: crate::agg_join::join_path::join_paths(h, a0, a1, a2, a3, a4 as i32, a5)?,
        120 => u: crate::agg_join::dim_guard::guard_paths(h, a0, a1)?,
        121 => b: crate::agg_join::dim_guard::dim_provably_non_empty(h, a0, a1, a2 != 0)?,
        122 => b: { let dr = h.bms_read(a2)?; crate::agg_join::dim_guard::dim_expr_non_null(h, a0, a1, &dr)? },
        123 => b: crate::agg_join::dim_guard::eq_builtin_nonraising(h, a0, a1, a2)?,
        124 => b: crate::agg_join::dim_guard::join_dim_provably_non_empty(h, a0, a1, a2)?,
        125 => b: crate::agg_join::dim_guard::shape_dim_provably_non_empty(h, a0, a1)?,
        126 => b: dim_guard_tree::shape_strict_clauses_cover(h, a0, a1, a2, a3 != 0)?,
        127 => s: { let (ok, g, ar) = dim_guard_tree::raw_dim_guards(h, a0, a1, a2, a3, a4 as usize, a5 as usize)?; [u64::from(ok), g as u64, ar as u64] },
        128 => s: { let (ok, g, ar) = dim_guard_tree::shape_dim_guards(h, a0, a1, a2, a3 as usize)?; [u64::from(ok), g as u64, ar as u64] },
        130 => u: crate::agg_join::empty_reads::own_paths(h, a0, a1)?,
        131 => s: { let (r, nr, pr) = crate::agg_join::empty_reads::empty_reads_of(h, a0, a1, a2, a3 as u32, a4, (a5 & 1) != 0, ((a5 >> 1) & 1) != 0, ((a5 >> 2) & 1) != 0, ((a5 >> 3) & 1) != 0)?; [r as u64, nr, pr] },
        132 => b: crate::agg_join::empty_reads::probe_key_first(h, a0, a1, a2 as u32, a3)?,
        133 => b: crate::agg_join::empty_reads::arm_case_covered(h, a0, a1, a2)?,
        134 => b: crate::agg_join::empty_reads::lateral_arm_post_join_safe(h, a0, a1, a2)?,
        135 => s: { let (ok, m) = crate::agg_join::empty_reads::dim_mask_eval(h, a0, a1, true)?; [u64::from(ok), m as u64] },
        136 => u: crate::agg_join::empty_reads::dim_null_skip_mask(h, a0, a1, a2)? as u64,
        137 => b: crate::agg_join::empty_reads::dim_null_skip_supported(h, a0, a1 as u32)?,
    );
    Ok(())
}
