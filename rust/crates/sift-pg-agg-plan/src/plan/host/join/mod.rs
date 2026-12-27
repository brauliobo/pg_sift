#[cfg(feature = "host-pg")]
pub mod complex;
#[cfg(feature = "host-pg")]
pub mod ext;
#[cfg(feature = "host-pg")]
pub mod structs;

use crate::plan::host::inlines::{copy_string, host_op, pointer_op, scalar_op};
use crate::plan::host::inspect;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;
use core::ffi::c_void;

use sift_host::SiftError;

use crate::abi::consts::PVC_RECURSE_PLACEHOLDERS;
use crate::plan::host::client as ap_host;
use crate::plan::host::client::{
    SiftApArgs, fd_get, fd_set, list_length, list_ptr, node_tags, read,
};
use crate::plan::host::fields::*;

#[inline]
pub fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}

#[inline]
pub fn p2u(p: *const c_void) -> u64 {
    p as usize as u64
}

pub fn join_cb(idx: u64) -> Result<*mut c_void, SiftError> {
    let ap = pg_leaf::join_callback(idx)?;
    Ok(ap)
}

pub fn jpg_node_tag(n: *const c_void) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    let (_, ast, _, _, _) = node_tags(n, false);
    if ast == 12 {
        let bop = fd_get(n, FD_BOOLEXPR_BOOLOP);
        return Ok(if bop == 0 {
            21
        } else if bop == 1 {
            22
        } else {
            23
        });
    }
    Ok(match ast {
        6 => 1,   // Var
        7 => 2,   // Const
        8 => 3,   // Param
        9 => 4,   // OpExpr
        10 => 5,  // FuncExpr
        16 => 6,  // RelabelType
        20 => 7,  // List
        27 => 8,  // SubPlan
        28 => 9,  // AlternativeSubPlan
        21 => 10, // PlaceHolderVar
        15 => 11, // SubLink
        17 => 12, // Aggref
        29 => 13, // WindowFunc
        11 => 14, // NullTest
        39 => 15, // NullIfExpr
        30 => 16, // CaseExpr
        18 => 17, // CoalesceExpr
        44 => 18, // MinMaxExpr
        40 => 19, // RowCompareExpr
        45 => 20, // JsonExpr
        14 => 24, // ScalarArrayOpExpr
        33 => 25, // CoerceViaIO
        38 => 26, // DistinctExpr
        46 => 28, // ArrayExpr
        13 => 29, // BooleanTest
        34 => 30, // CoerceToDomain
        22 => 31, // GroupingFunc
        41 => 32, // SQLValueFunction
        1 => 33,  // Query
        2 => 34,  // RangeTblRef
        5 => 35,  // SetOperationStmt
        52 => 36, // IntList
        53 => 37, // OidList
        54 => 38, // XidList
        55 => 39, // Integer
        56 => 40, // Float
        43 => 41, // String
        57 => 42, // Boolean
        64 => 43, // BitString
        _ => 27,
    })
}

pub fn list_item(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = match c {
        0 => list_length(u2p(a).cast()),
        1 => list_ptr(u2p(a).cast(), b as i64),
        2 => crate::plan::host::client::list_oid(u2p(a).cast(), b as i64),
        _ => crate::plan::host::client::list_int(u2p(a).cast(), b as i64),
    };
    Ok(out)
}
pub fn append_list(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = match c {
        0 => p2u(pg_leaf::append(u2p(a), u2p(b))?),
        1 => p2u(pg_leaf::append_int(u2p(a), b as i64)?),
        2 => p2u(pg_leaf::append_oid(u2p(a), b)?),
        _ => p2u(pg_leaf::unique_ptr(u2p(a), u2p(b))?),
    };
    Ok(out)
}
pub fn combine_lists(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = match c {
        0 => p2u(pg_leaf::concat_copy(u2p(a), u2p(b))?),
        1 => p2u(pg_leaf::concat_unique(u2p(a), u2p(b))?),
        2 => p2u(pg_leaf::concat(u2p(a), u2p(b))?),
        3 => p2u(pg_leaf::copy_list(u2p(a))?),
        _ => p2u(pg_leaf::copy_head(u2p(a), b as i64)?),
    };
    Ok(out)
}
pub fn list_contains(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = match c {
        0 => crate::plan::host::client::contains_ptr(u2p(a).cast(), u2p(b)),
        1 => crate::plan::host::client::contains_oid(u2p(a).cast(), b),
        _ => pg_leaf::list_member(u2p(a), u2p(b))?,
    };
    Ok(out)
}
pub fn change_bitmap(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = match c {
        0 => p2u(pg_leaf::bms_add_member(u2p(a), b as i64)?),
        1 => p2u(pg_leaf::bms_del_member(u2p(a), b as i64)?),
        2 => p2u(pg_leaf::bms_copy(u2p(a))?),
        3 => p2u(pg_leaf::bms_union(u2p(a), u2p(b))?),
        4 => p2u(pg_leaf::bms_intersect(u2p(a), u2p(b))?),
        5 => p2u(pg_leaf::bms_add_members(u2p(a), u2p(b))?),
        _ => p2u(pg_leaf::bms_singleton(a as i64)?),
    };
    Ok(out)
}
pub fn test_bitmap(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let left = crate::plan::host::client::bitmap(u2p(a).cast());
    let right = crate::plan::host::client::bitmap(u2p(b).cast());
    out[0] = match c {
        0 => u64::from(left.overlaps(right)),
        1 => u64::from(left.subset(right)),
        2 => u64::from(left.equals(right)),
        3 => u64::from(left.member(b as i32)),
        _ => left.count(),
    };
    Ok(out)
}
pub fn release_list(a: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let out = [0u64; 4];
    if c == 1 {
        pg_leaf::bms_free(u2p(a))?;
    } else {
        pg_leaf::free_list(u2p(a))?;
    };
    Ok(out)
}
pub fn node_kind(a: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = jpg_node_tag(u2p(a))?;
    Ok(out)
}
pub fn expression(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = match c {
        0 => pg_leaf::ast_equal(u2p(a), u2p(b))?,
        1 => p2u(pg_leaf::ast_copy(u2p(a))?),
        2 => {
            let ap = pg_leaf::node_string(u2p(a))?;
            p2u(ap)
        }
        3 => p2u(pg_leaf::ast_eval_const(u2p(b), u2p(a))?),
        4 => p2u(pg_leaf::ast_ands_implicit(u2p(a))?),
        5 => p2u(pg_leaf::ast_ands_explicit(u2p(a))?),
        _ => p2u(pg_leaf::ast_actual_clauses(u2p(a), u64::from(b != 0))?),
    };
    Ok(out)
}
pub fn expression_flags(a: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let n = u2p(a);
    out[0] = match c {
        0 => pg_leaf::ast_returns_set(n)?,
        1 => pg_leaf::ast_sublink(n)?,
        2 => pg_leaf::ast_volatile(n)?,
        3 => pg_leaf::ast_has_vars(n)?,
        4 => pg_leaf::ast_subplans(n)?,
        5 => pg_leaf::ast_agg(n)?,
        _ => pg_leaf::ast_window(n)?,
    };
    Ok(out)
}
pub fn variables(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = if c == 0 {
        p2u(pg_leaf::ast_varnos(u2p(b), u2p(a))?)
    } else {
        p2u(ap_host::pull_vars(u2p(a), PVC_RECURSE_PLACEHOLDERS)?)
    };
    Ok(out)
}
pub fn make_value(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    match c {
        0 => {
            out[0] = p2u(pg_leaf::null_const(a, -1, b)?);
        }
        1 => {
            out[0] = p2u(pg_leaf::make_const(
                a,
                -1,
                b,
                g(0) as i64,
                g(1),
                u64::from(g(2) != 0),
                u64::from(g(3) != 0),
            )?);
        }
        2 => {
            if b == 1 {
                out[0] = p2u(pg_leaf::boolean_node(a)?);
            } else {
                out[0] = p2u(pg_leaf::make_integer(a as i64)?);
            }
        }
        _ => {
            out[0] = if b == 1 {
                inspect::boolean_value(u2p(a))
            } else {
                inspect::integer_value(u2p(a))
            };
        }
    };
    Ok(out)
}
pub fn expression_args(a: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = match c {
        0 => read::op_args(a),
        1 => u64::from(fd_get(u2p(a), FD_SQLVALUEFUNCTION_OP) == 2), // SVFOP_CURRENT_TIMESTAMP
        2 => fd_get(u2p(a), FD_RELABELTYPE_ARG),
        3 => fd_get(u2p(a), FD_COERCEVIAIO_ARG),
        4 => fd_get(u2p(a), FD_BOOLEANTEST_ARG),
        5 => fd_get(u2p(a), FD_SUBPLAN_PLAN_ID),
        _ => {
            if pg_leaf::ast_is_not(u2p(a)) != 0 {
                p2u(pg_leaf::ast_not_arg(u2p(a)))
            } else if node_tags(u2p(a), false).1 == 14 {
                let args = u2p(fd_get(u2p(a), FD_SCALARARRAYOPEXPR_ARGS));
                list_ptr(args.cast(), 0)
            } else {
                fd_get(u2p(a), FD_BOOLEXPR_ARGS)
            }
        }
    };
    Ok(out)
}
pub fn make_boolean(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    match c {
        0 => out[0] = p2u(pg_leaf::ast_make_and(u2p(a))?),
        1 => {
            let l1 = pg_leaf::list1(u2p(a))?;
            out[0] = p2u(pg_leaf::bool_expr(2, l1, -1)?);
        }
        2 => {
            out[0] = p2u(pg_leaf::target_entry(
                u2p(a),
                b as i64,
                core::ptr::null_mut(),
                0,
                0,
            )?);
        }
        3 => out[0] = pg_leaf::restrict_info(u2p(a), u2p(b))? as u64,
        _ => {
            let da = pg_leaf::text_datum(u2p(g(2)))?;
            let tc = pg_leaf::make_const(25, -1, 100, -1, da, 0, 0)?;
            let items = pg_leaf::list3(u2p(g(0)), u2p(g(1)), tc)?;
            out[0] = p2u(pg_leaf::make_func(a, b, items, 0, 100, 0)?);
        }
    };
    Ok(out)
}
pub fn mutate(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    if c == 0 {
        out[0] = pg_leaf::raw_mutate_expr(u2p(a), join_cb(14)?, u2p(b))? as u64;
    } else if c == 1 {
        out[0] = pg_leaf::raw_walk_expr(u2p(a), join_cb(15)?, u2p(b))?;
    } else if c == 2 {
        out[0] = pg_leaf::raw_walk_query(u2p(a), join_cb(15)?, u2p(b))?;
    } else {
        // sift_agg_short_mutator(n, jpg_expr_mutate_cb, b, in[0], in[1])
        let cb = join_cb(14)?;
        let mut a5 = [a, p2u(cb), b, g(0), g(1)];
        out[0] = ext::call_short_mutator(&mut a5)?;
    };
    Ok(out)
}
pub fn operator_family(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    match c {
        0 => {
            let ap = pg_leaf::family_member(a, b, g(0), g(1) as i64)?;
            out[0] = ap;
        }
        1 => out[0] = pg_leaf::operator_strategy(a, b)?,
        2 => {
            let ap = pg_leaf::type_cache(a, 0x800)?;
            out[0] = u64::from(!ap.element.is_null());
        }
        3 => out[0] = pg_leaf::range_empty(a)?,
        4 => out[0] = pg_leaf::call_binary_bool(a, b, g(0), g(1))?,
        5 => {
            // DatumGetRangeTypeP: detoast packed? Wait: range datum is varlena, detoast via op 108 or direct!
            out[0] = ext::detoast_range_datum(a)?;
        }
        6 => {
            let ap = pg_leaf::format_type(a)?;
            out[0] = p2u(ap);
        }
        _ => {
            let ap = pg_leaf::join_type(a)?;
            out[0] = ap;
        }
    };
    Ok(out)
}
pub fn target_entry(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = match c {
        0 => p2u(pg_leaf::ast_tle_by_resno(u2p(a), b as i64)),
        1 => fd_get(u2p(a), FD_RANGETBLREF_RTINDEX),
        2 => fd_get(u2p(a), FD_RANGETBLFUNCTION_FUNCEXPR),
        _ => fd_get(u2p(a), FD_EQUIVALENCECLASS_EC_RELIDS),
    };
    Ok(out)
}
pub fn base_relation(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    match c {
        0 => {
            let ap = pg_leaf::base_rel(u2p(a), b as i64)?;
            out[0] = p2u(ap);
        }
        1 => out[0] = pg_leaf::join_rel(u2p(a), u2p(b))? as u64,
        _ => {
            let ap = pg_leaf::join_clause(u2p(a), u2p(b), u2p(g(0)))?;
            out[0] = ap;
        }
    };
    Ok(out)
}
pub fn subpath(a: u64, b: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = structs::path_whole_sub(u2p(a), b)?;
    Ok(out)
}
pub fn index_match(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    match c {
        0 => {
            let ap = pg_leaf::index_operand(u2p(a), u2p(b), g(0) as i64)?;
            out[0] = ap;
        }
        1 => out[0] = pg_leaf::ast_adjust_appendrel(u2p(b), u2p(a), u2p(g(0)), u2p(g(1)))? as u64,
        2 => out[0] = fd_get(u2p(a), FD_PATHKEY_PK_ECLASS),
        _ => {
            let ap = pg_leaf::pathkeys_contained(u2p(a), u2p(b))?;
            out[0] = ap;
        }
    };
    Ok(out)
}
pub fn compare_paths(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    out[0] = if c == 0 {
        pg_leaf::compare_total(u2p(a), u2p(b))?
    } else {
        pg_leaf::compare_startup(u2p(a), u2p(b), u64::from(c != 1), f64::from_bits(g(0)))?
    } as u64;
    Ok(out)
}
pub fn estimate(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    out[0] = match c {
        0 => pg_leaf::clauselist_selectivity(u2p(a), u2p(b), 0, 0, core::ptr::null_mut())?,
        1 => pg_leaf::estimate_groups(u2p(a), u2p(b), f64::from_bits(g(0)))?,
        _ => pg_leaf::clamp_rows(f64::from_bits(a))?,
    }
    .to_bits();
    Ok(out)
}
pub fn sort(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    match c {
        0 => {
            let ap = pg_leaf::sort_path(u2p(a), u2p(b), u2p(g(0)), u2p(g(1)), -1.0)?;
            out[0] = p2u(ap);
        }
        1 => out[0] = pg_leaf::copy_target(u2p(a))? as u64,
        2 => out[0] = pg_leaf::project_path(u2p(a), u2p(b), u2p(g(0)), u2p(g(1)))? as u64,
        3 => out[0] = pg_leaf::parallel_inner(u2p(a))? as u64,
        4 => out[0] = fd_get(u2p(a), FD_GROUPPATHEXTRADATA_HAVINGQUAL),
        _ => out[0] = fd_get(u2p(a), FD_PATHTARGET_EXPRS),
    };
    Ok(out)
}
pub fn execute_node(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    match c {
        0 => {
            let ap = pg_leaf::init_node(u2p(a), u2p(b), g(0) as i64)?;
            out[0] = p2u(ap);
        }
        1 => out[0] = pg_leaf::result_desc(u2p(a))? as u64,
        2 => out[0] = pg_leaf::init_expr(u2p(a), u2p(b))? as u64,
        3 => out[0] = pg_leaf::init_qual(u2p(a), u2p(b))? as u64,
        4 => out[0] = super::exec::runtime::prepare_qual(a, b)?,
        5 => out[0] = super::exec::runtime::eval_qual(u2p(a), u2p(b))?,
        _ => out[0] = pg_leaf::project(u2p(a))? as u64,
    };
    Ok(out)
}
pub fn executor_state(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let mut ap = SiftApArgs::default();
    let mut out = [0u64; 4];
    match c {
        0 => {
            let ap = pg_leaf::create_estate()?;
            out[0] = p2u(ap);
        }
        1 => out[0] = pg_leaf::expr_context(u2p(a))? as u64,
        2 => out[0] = fd_get(u2p(a), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY),
        3 => out[0] = scalar_op(operations::join_exec, &[13])?.u[0],
        _ => {
            host_op!(ap, join_exec, u = [6], p = [u2p(a), join_cb(16)?, u2p(b)])?;
            out[0] = ap.u[0];
        }
    };
    Ok(out)
}
pub fn slot(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match c {
        0 => {
            let ap = pg_leaf::single_slot(u2p(a), i64::from(b == 1))?;
            out[0] = p2u(ap);
        }
        1 => out[0] = pg_leaf::store_virtual(u2p(a))? as u64,
        2 => out[0] = pg_leaf::null_tuple(u2p(a))? as u64,
        _ => {
            let ap = pg_leaf::template_desc(a as i64)?;
            out[0] = p2u(ap);
        }
    };
    Ok(out)
}
pub fn memory(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    match c {
        0 => {
            let ap = pg_leaf::copy_datum(a, i64::from(b != 0), g(0) as i64)?;
            out[0] = ap;
        }
        1 => {
            let ap = pg_leaf::construct_array(
                u2p(a),
                core::ptr::null_mut(),
                g(0),
                u64::from(g(2) != 0) | ((g(3) & 0xFF) << 8),
                b as i64,
                g(1) as i64,
            )?;
            out[0] = p2u(ap);
        }
        2 => {
            if a != 0 {
                out[0] = p2u(pg_leaf::switch(u2p(a)));
            } else {
                let settings = crate::plan::host::snapshot::planner_settings();
                out[0] = p2u(settings.current_context);
            }
        }
        3 => {
            if g(0) == 1 {
                out[0] = pointer_op(operations::join_exec, 8, &[a, b])?
            } else {
                out[0] = p2u(pg_leaf::create_context(u2p(a), u2p(b))?);
            }
        }
        4 => out[0] = p2u(pg_leaf::aligned(u2p(a), b, g(0), 4)?), // MCXT_ALLOC_ZERO = 4
        5 => out[0] = p2u(pg_leaf::context_zero(u2p(a), b)?),
        6 => {
            out[0] = if a != 0 {
                p2u(pg_leaf::resize(u2p(a), b)?)
            } else {
                p2u(pg_leaf::context_alloc(u2p(g(0)), b)?)
            }
        }
        _ => out[0] = p2u(copy_string(u2p(a))?),
    };
    Ok(out)
}
pub fn open_relation(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let mut ap = SiftApArgs::default();
    let mut out = [0u64; 4];
    match c {
        0 => {
            let opened = if b != 1 {
                pg_leaf::table_open(a, 1)?
            } else {
                pg_leaf::index_open(a, 1)?
            };
            out[0] = p2u(opened);
        }
        1 => out[0] = pg_leaf::index_relation(a, 0)?,
        2 => {
            host_op!(ap, join_exec, u = [3], p = [u2p(a), u2p(b)])?;
            out[0] = ap.u[0];
        }
        _ => out[0] = fd_get(u2p(a), FD_EXPLAINSTATE_ANALYZE),
    };
    Ok(out)
}
pub fn prepare_expression(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let out = [0u64; 4];
    match c {
        0 => {
            pg_leaf::ast_fix_ops(u2p(a))?;
        }
        1 => {
            pg_leaf::add_column(u2p(a), u2p(b), 0)?;
        }
        2 => {
            pg_leaf::cost_target(u2p(a), u2p(b))?;
        }
        3 => {
            pg_leaf::add_path(u2p(a), u2p(b))?;
        }
        _ => {
            pg_leaf::add_partial_path(u2p(a), u2p(b))?;
        }
    };
    Ok(out)
}
pub fn finish_node(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let out = [0u64; 4];
    match c {
        0..=2 => {
            (match c {
                0 => pg_leaf::end_node,
                1 => pg_leaf::free_estate,
                _ => crate::plan::host::inlines::reset_expr_context,
            })(u2p(a))?;
        }
        3 => fd_set(u2p(a), FD_EXPRCONTEXT_ECXT_SCANTUPLE, b),
        4 => fd_set(u2p(a), FD_EXPRCONTEXT_ECXT_OUTERTUPLE, b),
        5 => fd_set(u2p(a), FD_EXPRCONTEXT_ECXT_INNERTUPLE, b),
        _ => {
            pg_leaf::runtime_keys(u2p(a), u2p(b), g(0) as i64)?;
        }
    };
    Ok(out)
}
pub fn finish_slot(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let out = [0u64; 4];
    match c {
        0..=1 => {
            (if c == 0 {
                pg_leaf::drop_slot
            } else {
                pg_leaf::clear_tuple
            })(u2p(a))?;
        }
        2..=3 => {
            if c == 2 {
                pg_leaf::copy_slot(u2p(a), u2p(b))?;
            } else {
                pg_leaf::store_minimal(u2p(a), u2p(b))?;
            };
        }
        4 => {
            pg_leaf::init_attribute(u2p(a), b as i64, g(0))?;
        }
        5 => {
            crate::plan::host::inlines::sift_tupdesc_finalize(u2p(a).cast())?;
        }
        _ => {
            pg_leaf::free(u2p(a))?;
        }
    };
    Ok(out)
}
pub fn close_relation(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let mut ap = SiftApArgs::default();
    let out = [0u64; 4];
    match c {
        0..=2 => {
            (match c {
                0 => pg_leaf::table_close,
                1 => pg_leaf::index_close,
                _ => pg_leaf::relation_close,
            })(u2p(a), i64::from(b != 0))?;
        }
        3 => {
            host_op!(ap, join_exec, u = [1], p = [u2p(a), u2p(b)])?;
        }
        4 => {
            host_op!(ap, join_exec, u = [2], p = [u2p(a)])?;
        }
        _ => {
            host_op!(ap, join_exec, u = [4], p = [u2p(a)])?;
        }
    };
    Ok(out)
}
pub fn explain(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut ap = SiftApArgs::default();
    let out = [0u64; 4];
    if c == 0 {
        pg_leaf::explain_text(u2p(a), u2p(b), u2p(g(0)))?;
    } else {
        host_op!(
            ap,
            join_exec,
            u = [7],
            i = [c as i64],
            p = [u2p(a), u2p(b), inp.as_ptr().cast_mut().cast()]
        )?;
    };
    Ok(out)
}
pub fn update_expression(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let out = [0u64; 4];
    if c == 0 {
        fd_set(u2p(a), FD_CASEWHEN_RESULT, b);
    } else {
        let args = u2p(fd_get(u2p(a), FD_SCALARARRAYOPEXPR_ARGS));
        crate::plan::host::client::list_replace(args.cast(), 1, u2p(b));
    };
    Ok(out)
}
