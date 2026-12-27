//! Throwing `pg_try` backend for `agg::plan::host::rewrite`.

#![cfg(feature = "host-pg")]

use crate::plan::host::pg_leaf;
use core::ffi::c_void;

use sift_host::SiftError;

use crate::plan::host::client as ap_host;
use crate::plan::host::client::{fd_set_batch, list_length, list_ptr};
use crate::plan::host::fields::*;

use super::u2p;

/// Sets `NodeTag(p) = T_DistinctExpr` without needing a separate C op.
pub fn set_distinct_tag(p: *mut c_void) {
    let t = sift_pg_sys::pg_layout().t_distinctexpr as u32;
    // SAFETY: `p` is a valid PG `Node *` whose first field is `NodeTag` (`u32`).
    unsafe { *p.cast::<u32>() = t };
}

/// Initializes `CustomPath` (`pathtype = T_CustomScan`, `methods = c`, `custom_paths = d`).
pub fn set_custom_path_init(p: *mut c_void, methods: u64, custom_paths: u64) {
    let t = sift_pg_sys::pg_layout().t_customscan as u32;
    fd_set_batch(
        p,
        [
            (FD_PATH_PATHTYPE, u64::from(t)),
            (FD_CUSTOMPATH_METHODS, methods),
            (FD_CUSTOMPATH_CUSTOM_PATHS, custom_paths),
        ],
    );
}

pub fn pg_try(op: u32, args: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| args.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    match op {
        22 => out[0] = pg_leaf::make_var(g(0), g(1) as i64, g(2), g(3) as i64, g(4), g(5))? as u64,
        24 => {
            out[0] =
                pg_leaf::make_const(g(0), g(1) as i64, g(2), g(3) as i64, g(4), g(5), g(6))? as u64
        }
        27 => out[0] = pg_leaf::make_op(g(0), g(1), 0, u2p(g(2)), u2p(g(3)), 0, g(4), 0)? as u64,
        28 => {
            out[0] = match g(4) {
                0 => pg_leaf::make_func(g(0), g(1), u2p(g(2)), 0, 0, 0)?,
                1 => pg_leaf::bool_expr(g(0).min(2) as i64, u2p(g(1)), -1)?,
                2 => pg_leaf::target_entry(u2p(g(0)), g(1) as i64, u2p(g(2)), 0, g(3) as i64)?,
                3 => pg_leaf::bool_const(g(0), g(1))?,
                4 => pg_leaf::null_const(g(0), g(1) as i64, g(2))?,
                5 => pg_leaf::var_from_entry(g(0), u2p(g(1)))?,
                6 => pg_leaf::make_alias(u2p(g(0)), 0, u2p(g(1)))?,
                7 => pg_leaf::from_expr(u2p(g(0)), u2p(g(1)))?,
                _ => pg_leaf::make_string(u2p(g(0)), 0)?,
            } as u64
        }
        34 | 41 => {
            let p = u2p(g(0));
            let q = u2p(g(1));
            out[0] = match (op, g(2)) {
                (34, 0) => pg_leaf::ast_make_and(p)? as u64,
                (34, 1) => pg_leaf::ast_make_or(p)? as u64,
                (34, 2) => pg_leaf::ast_make_not(p)? as u64,
                (34, 3) => pg_leaf::ast_and_qual(p, q)? as u64,
                (34, 4) => pg_leaf::ast_ands_implicit(p)? as u64,
                (34, 5) => pg_leaf::ast_ands_explicit(p)? as u64,
                (34, _) => {
                    let yes = pg_leaf::ast_is_not(p);
                    if yes != 0 {
                        out[1] = pg_leaf::ast_not_arg(p) as u64;
                    }
                    yes
                }
                (_, 0) => pg_leaf::ast_equal(p, q)?,
                (_, 1) => pg_leaf::ast_copy(p)? as u64,
                (_, 2) => pg_leaf::ast_negate(p)? as u64,
                (_, 3) => pg_leaf::ast_eval_const(q, p)? as u64,
                (_, 4) => {
                    pg_leaf::ast_fix_ops(p)?;
                    0
                }
                _ => pg_leaf::ast_strip_relabel(p) as u64,
            };
        }
        43 => {
            out[0] = pg_leaf::ast_coerce(u2p(g(0)), g(1), g(2), g(3) as i64, g(4))? as u64;
        }
        47 => {
            if g(4) == 0 {
                pg_leaf::ast_increment_levels(u2p(g(0)), g(1) as i64, g(2) as i64)?;
            } else {
                pg_leaf::ast_change_vars(u2p(g(0)), g(1), g(2), g(3) as i64)?;
            }
        }
        49 => {
            let n = u2p(g(0));
            let flags = g(2) as i32;
            out[0] = match g(1) {
                0 => pg_leaf::walk_expr_children(n)?,
                1 => pg_leaf::mutate_expr_children(n)?,
                2 => pg_leaf::walk_query_children(n, flags)?,
                3 => pg_leaf::mutate_query_children(n, flags)?,
                _ => pg_leaf::walk_rte_children(n, flags)?,
            } as u64;
        }
        50 => {
            let n = u2p(g(0));
            let buf = u2p(g(1));
            let size = g(2) as usize;
            out[0] = if g(3) != 0 {
                pg_leaf::mutate_query_buffer(n, buf, size, true, g(4) as i32)?
            } else {
                pg_leaf::mutate_expr_buffer(n, buf, size, true)?
            };
        }
        51 => {
            let p0 = u2p(g(0));
            let p1 = u2p(g(1));
            out[0] = match g(3) {
                0 => pg_leaf::ast_var_clause(p0, g(1) as i64)? as usize as u64,
                1 => {
                    if g(2) == u64::MAX {
                        pg_leaf::ast_varnos(p1, p0)? as usize as u64
                    } else {
                        pg_leaf::ast_varnos_at_level(p1, p0, g(2) as i64)? as usize as u64
                    }
                }
                2 => pg_leaf::ast_nonnullable(p0)? as usize as u64,
                _ => pg_leaf::ast_jointree_relids(p0, 0, 0)? as usize as u64,
            };
        }
        55 if g(1) >= 10 => {
            let layout = sift_pg_sys::pg_layout();
            let n = g(0);
            if ap_host::read::node_tag(n) as i32 == layout.t_arrayexpr
                && ap_host::read::array_multidims(n) == 0
            {
                let elements = u2p(ap_host::read::array_elements(n));
                out[0] = u64::from((0..list_length(elements)).all(|i| {
                    ap_host::read::node_tag(list_ptr(elements, i as i64)) as i32 == layout.t_const
                }));
            }
        }
        55 => {
            let node = u2p(g(0));
            out[0] = match g(1) {
                0 => pg_leaf::ast_volatile(node)?,
                1 => pg_leaf::ast_mutable(node)?,
                2 => pg_leaf::ast_vars_at_level(node, g(2) as i64)?,
                3 => pg_leaf::ast_aggs_at_level(node, g(2) as i64)?,
                4 => pg_leaf::ast_window(node)?,
                5 => pg_leaf::ast_sublink(node)?,
                6 => pg_leaf::ast_returns_set(node)?,
                7 => pg_leaf::ast_leaked_vars(node)?,
                8 => pg_leaf::ast_subplans(node)?,
                _ => pg_leaf::ast_has_vars(node)?,
            };
        }
        57 => {
            let k = g(3);
            if k == 3 {
                out[0] = pg_leaf::ast_tle_by_resno(u2p(g(0)), g(1) as i64) as usize as u64;
            } else if k == 8 {
                out[0] = pg_leaf::ast_permissions(u2p(g(0)), u2p(g(1)))? as usize as u64;
            } else {
                let x = u2p(g(0));
                let y = u2p(g(1));
                out[0] = match k {
                    0 => pg_leaf::sort_expression(x, y)? as u64,
                    1 => pg_leaf::sort_expressions(x, y)? as u64,
                    2 => pg_leaf::assign_group_ref(x, y)?,
                    4 => pg_leaf::target_member(x, y)? as u64,
                    5 => pg_leaf::nonjunk_count(x)?,
                    6 => pg_leaf::group_sets(x, g(1), g(2) as i64)? as u64,
                    7 => pg_leaf::deparse(x, g(1), 1, 0)? as u64,
                    _ => pg_leaf::group_clause(g(0), y)? as u64,
                };
            }
        }
        _ => return crate::plan::host::rewrite::catalog::pg_try_cat(op, args),
    }
    Ok(out)
}
