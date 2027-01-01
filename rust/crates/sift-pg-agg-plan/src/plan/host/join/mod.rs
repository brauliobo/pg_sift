#[cfg(feature = "host-pg")]
pub mod complex;
#[cfg(feature = "host-pg")]
pub mod ext;
#[cfg(feature = "host-pg")]
pub mod structs;
use crate::abi::consts::PVC_RECURSE_PLACEHOLDERS;
use crate::pg::NodeOpt;
pub use crate::pg::p2u;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set_ptr, field_pointer, list_ptr, node_tags, read};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{copy_string, pointer_op, scalar_op};
use crate::plan::host::{client as ap_host, inspect, operations, pg};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
pub fn jpg_node_tag(n: *const PgNode) -> Result<u64, SiftError> {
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
pub fn node_kind(a: *mut PgNode) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = jpg_node_tag(a)?;
    Ok(out)
}
pub fn copy(a: *mut PgNode) -> Result<[*mut PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    out[0] = pg::ast_copy(a)?.cast();
    Ok(out)
}
pub fn volatile(a: u64) -> Result<u64, SiftError> {
    let n = u2p(a);
    pg::ast_volatile(n)
}
pub fn agg(a: *mut PgNode) -> Result<u64, SiftError> {
    let n = a;
    pg::ast_agg(n)
}
pub fn window(a: *mut PgNode) -> Result<u64, SiftError> {
    let n = a;
    pg::ast_window(n)
}
pub fn returns_set(a: *mut PgNode) -> Result<u64, SiftError> {
    let n = a;
    pg::ast_returns_set(n)
}
pub fn has_vars(a: u64) -> Result<u64, SiftError> {
    let n = u2p(a);
    pg::ast_has_vars(n)
}
pub fn sublink(a: *mut PgNode) -> Result<u64, SiftError> {
    let n = a;
    pg::ast_sublink(n)
}
pub fn subplans(a: u64) -> Result<u64, SiftError> {
    let n = u2p(a);
    pg::ast_subplans(n)
}
pub fn variables(a: *mut PgNode, b: *mut PgNode, c: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = if c == 0 {
        (pg::ast_varnos(b, a)?) as usize as u64
    } else {
        (ap_host::pull_vars(a, PVC_RECURSE_PLACEHOLDERS)?) as usize as u64
    };
    Ok(out)
}
pub fn make_const(a: u64, value0: u64, value1: u64, value3: u64) -> Result<[*mut PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    out[0] = (pg::make_const(a, -1, 0, value0 as i64, value1, 0, u64::from(value3 != 0))?).cast();
    Ok(out)
}
pub fn boolean_argument(a: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    Ok(if pg::ast_is_not(a.as_ptr()) != 0 {
        pg::ast_not_arg(a.as_ptr())
    } else if node_tags(a.as_ptr(), false).1 == 14 {
        let args = field_pointer(a.as_ptr(), FD_SCALARARRAYOPEXPR_ARGS);
        list_ptr(args.cast(), 0).cast()
    } else {
        fd_ptr(a.as_ptr(), FD_BOOLEXPR_ARGS)
    })
}
pub fn make_not(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let l1 = pg::list1(a)?;
    pg::bool_expr(2, l1, -1)
}
pub fn text_datum(
    a: u64,
    b: u64,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: *mut PgNode,
) -> Result<[*mut PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    let da = pg::text_datum(value2)?;
    let tc = pg::make_const(25, -1, 100, -1, da, 0, 0)?;
    let items = pg::list3(value0, value1, tc)?;
    out[0] = pg::make_func(a, b, items, 0, 100, 0)?.cast();
    Ok(out)
}
pub fn mutate(a: u64, b: *mut PgNode, c: u64, inp: &[*mut PgNode]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(ptr::null_mut());
    let mut out = [0u64; 4];
    if c == 0 {
        out[0] = (pg::raw_mutate_expr(u2p(a), join_cb(14)?, b)?) as usize as u64;
    } else if c == 1 {
        out[0] = pg::raw_walk_expr(u2p(a), join_cb(15)?, b)?;
    } else if c == 2 {
        out[0] = pg::raw_walk_query(u2p(a), join_cb(15)?, b)?;
    } else {
        let cb = join_cb(14)?;
        let mut a5 = [crate::pg::node_ptr(a), cb, b, g(0), g(1)];
        out[0] = (ext::call_short_mutator(&mut a5)?) as usize as u64;
    };
    Ok(out)
}
pub fn type_cache(a: u64) -> Result<u64, SiftError> {
    let ap = pg::type_cache(a, 0x800)?;
    Ok(u64::from(!ap.element.is_null()))
}
pub fn subpath(a: *mut PgNode, b: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = structs::path_whole_sub(a, b)?;
    Ok(out)
}
pub fn compare_paths(a: *mut PgNode, b: *mut PgNode, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    out[0] = if c == 0 {
        pg::compare_total(a, b)?
    } else {
        pg::compare_startup(a, b, u64::from(c != 1), f64::from_bits(g(0)))?
    } as u64;
    Ok(out)
}
pub fn exec_state_callback(a: *mut PgNode, b: *mut PgNode) -> Result<[u64; 4], SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    let mut out = [0u64; 4];
    host_op!(ap, join_exec, u = [6], p = [a, join_cb(16)?, b])?;
    out[0] = ap.action;
    Ok(out)
}
pub fn store_virtual(a: *mut PgNode) -> Result<[*mut PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    out[0] = pg::store_virtual(a)?.cast();
    Ok(out)
}
pub fn resize(a: *mut PgNode, b: u64, value0: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(if !a.is_null() { pg::resize(a, b)? } else { pg::context_alloc(value0, b)? })
}
pub fn construct_array(
    a: *mut PgNode,
    b: u64,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: u64,
) -> Result<*mut PgNode, SiftError> {
    let ap = pg::construct_array(
        a,
        ptr::null_mut(),
        value0,
        u64::from(value2 != 0) | ((value3 & 0xFF) << 8),
        b as i64,
        value1 as i64,
    )?;
    Ok(ap)
}
pub fn open_table_or_index(a: u64, b: u64) -> Result<*mut PgNode, SiftError> {
    let opened = if b != 1 {
        pg::table_open(a, sift_pg_base::pg::LockMode::ACCESS_SHARE)?
    } else {
        pg::index_open(a, sift_pg_base::pg::LockMode::ACCESS_SHARE)?
    };
    Ok(opened)
}
pub fn open_table(a: u64) -> Result<*mut PgNode, SiftError> {
    let opened = { pg::table_open(a, sift_pg_base::pg::LockMode::ACCESS_SHARE)? };
    Ok(opened)
}
pub fn open_scan(a: NodeOpt<'_>, b: NodeOpt<'_>) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();

    host_op!(ap, join_exec, u = [3], p = [a.as_ptr(), b.as_ptr()])?;
    Ok(ap.action)
}
pub fn open_index(a: u64) -> Result<*mut PgNode, SiftError> {
    let opened = { pg::index_open(a, sift_pg_base::pg::LockMode::ACCESS_SHARE)? };
    Ok(opened)
}
pub fn add_path(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    pg::add_path(a, b)?;
    Ok(0)
}
pub fn add_column(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    pg::add_column(a, b, 0)?;
    Ok(0)
}
pub fn cost_target(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    pg::cost_target(a, b)?;
    Ok(0)
}
pub fn fix_ops(a: *mut PgNode) -> Result<u64, SiftError> {
    pg::ast_fix_ops(a)?;
    Ok(0)
}
pub fn prepare_expression(a: NodeOpt<'_>, b: NodeOpt<'_>, c: u64) -> Result<[u64; 4], SiftError> {
    let out = [0u64; 4];
    match c {
        0 => {
            pg::ast_fix_ops(a.as_ptr())?;
        }
        1 => {
            pg::add_column(a.as_ptr(), b.as_ptr(), 0)?;
        }
        2 => {
            pg::cost_target(a.as_ptr(), b.as_ptr())?;
        }
        3 => {
            pg::add_path(a.as_ptr(), b.as_ptr())?;
        }
        _ => {
            pg::add_partial_path(a.as_ptr(), b.as_ptr())?;
        }
    };
    Ok(out)
}
pub fn end_node(a: *mut PgNode) -> Result<u64, SiftError> {
    pg::end_node(a)?;
    Ok(0)
}
pub fn reset_expr_context(a: u64) -> Result<u64, SiftError> {
    crate::plan::host::inlines::reset_expr_context(u2p(a))?;
    Ok(0)
}
pub fn set_exprcontext_ecxt_outertuple(a: u64, b: *mut PgNode) -> Result<u64, SiftError> {
    fd_set_ptr(u2p(a), FD_EXPRCONTEXT_ECXT_OUTERTUPLE, b);
    Ok(0)
}
pub fn set_exprcontext_ecxt_innertuple(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    fd_set_ptr(a, FD_EXPRCONTEXT_ECXT_INNERTUPLE, b);
    Ok(0)
}
pub fn set_exprcontext_ecxt_scantuple(a: u64, b: NodeOpt<'_>) -> Result<u64, SiftError> {
    fd_set_ptr(u2p(a), FD_EXPRCONTEXT_ECXT_SCANTUPLE, b.as_ptr());
    Ok(0)
}
pub fn free_estate(a: *mut PgNode) -> Result<u64, SiftError> {
    pg::free_estate(a)?;
    Ok(0)
}
pub fn finish_node(a: *mut PgNode, b: *mut PgNode, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let out = [0u64; 4];
    match c {
        0..=2 => {
            (match c {
                0 => pg::end_node,
                1 => pg::free_estate,
                _ => crate::plan::host::inlines::reset_expr_context,
            })(a)?;
        }
        3 => fd_set_ptr(a, FD_EXPRCONTEXT_ECXT_SCANTUPLE, b),
        4 => fd_set_ptr(a, FD_EXPRCONTEXT_ECXT_OUTERTUPLE, b),
        5 => fd_set_ptr(a, FD_EXPRCONTEXT_ECXT_INNERTUPLE, b),
        _ => {
            pg::runtime_keys(a, b, g(0) as i64)?;
        }
    };
    Ok(out)
}
pub fn clear_slot(a: *mut PgNode) -> Result<u64, SiftError> {
    pg::clear_tuple(a)?;
    Ok(0)
}
pub fn drop_slot(a: *mut PgNode) -> Result<u64, SiftError> {
    pg::drop_slot(a)?;
    Ok(0)
}
pub fn copy_slot(a: NodeOpt<'_>, b: NodeOpt<'_>) -> Result<u64, SiftError> {
    pg::copy_slot(a.as_ptr(), b.as_ptr())?;
    Ok(0)
}
pub fn store_minimal(a: NodeOpt<'_>, b: NodeOpt<'_>) -> Result<u64, SiftError> {
    pg::store_minimal(a, b)?;
    Ok(0)
}
pub fn init_attribute(a: NodeOpt<'_>, b: u64, value0: u64) -> Result<u64, SiftError> {
    pg::init_attribute(a.as_ptr(), b as i64, value0)?;
    Ok(0)
}
pub fn tupdesc_finalize(a: NodeOpt<'_>) -> Result<u64, SiftError> {
    crate::plan::host::inlines::sift_tupdesc_finalize(a.as_ptr().cast())?;
    Ok(0)
}
pub fn free(a: *mut PgNode) -> Result<u64, SiftError> {
    pg::free(a)?;
    Ok(0)
}
pub fn close_relation_handle(a: *mut PgNode) -> Result<u64, SiftError> {
    pg::relation_close(a, sift_pg_base::pg::LockMode::NO_LOCK)?;
    Ok(0)
}
pub fn close_table(a: *mut PgNode, lock: sift_pg_base::pg::LockMode) -> Result<u64, SiftError> {
    pg::table_close(a, lock)?;
    Ok(0)
}
pub fn flush_scan(a: *mut PgNode) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [4], p = [a])?;
    Ok(0)
}
pub fn attach_scan(a: NodeOpt<'_>, b: NodeOpt<'_>) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [1], p = [a.as_ptr(), b.as_ptr()])?;
    Ok(0)
}
pub fn end_scan(a: NodeOpt<'_>) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [2], p = [a.as_ptr()])?;
    Ok(0)
}
pub fn close_index(a: *mut PgNode, lock: sift_pg_base::pg::LockMode) -> Result<u64, SiftError> {
    pg::index_close(a, lock)?;
    Ok(0)
}
pub fn explain(a: *mut PgNode, b: *const PgNode, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| crate::pg::node_ptr(inp.get(i).copied().unwrap_or(0));
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    let out = [0u64; 4];
    if c == 0 {
        pg::explain_text(a, b.cast_mut(), g(0))?;
    } else {
        host_op!(ap, join_exec, u = [7], i = [c as i64], p = [a, b.cast_mut(), inp.as_ptr() as *mut PgNode])?;
    };
    Ok(out)
}
pub fn update_expression(a: *mut PgNode, b: *mut PgNode, c: u64) -> Result<[u64; 4], SiftError> {
    let out = [0u64; 4];
    if c == 0 {
        fd_set_ptr(a, FD_CASEWHEN_RESULT, b);
    } else {
        let args = field_pointer(a, FD_SCALARARRAYOPEXPR_ARGS);
        crate::plan::host::client::list_replace(args.cast(), 1, b);
    };
    Ok(out)
}
pub use crate::pg::node_ptr as u2p;
pub fn join_cb(idx: u64) -> Result<*mut PgNode, SiftError> {
    pg::join_callback(idx)
}
pub fn bms_singleton(member: u32) -> Result<u64, SiftError> {
    Ok((pg::bms_singleton(member.into())?) as usize as u64)
}
pub fn make_integer(a: u64) -> Result<u64, SiftError> {
    Ok((pg::make_integer(a as i64)?) as usize as u64)
}
pub fn null_const(a: u64) -> Result<*mut PgNode, SiftError> {
    pg::null_const(a, -1, 0)
}
pub fn boolean_node(a: u64) -> Result<*mut PgNode, SiftError> {
    pg::boolean_node(a)
}
pub fn make_target_entry(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok((pg::target_entry(u2p(a), b as i64, ptr::null_mut(), 0, 0)?) as usize as u64)
}
pub fn format_type(a: u64) -> Result<*mut PgNode, SiftError> {
    pg::format_type(a)
}
pub fn family_member(a: u64, b: u64, value0: u64, value1: u64) -> Result<u64, SiftError> {
    pg::family_member(a, b, value0, value1 as i64)
}
pub fn operator_strategy(a: u64, b: u64) -> Result<u64, SiftError> {
    pg::operator_strategy(a, b)
}
pub fn join_type(a: u64) -> Result<u64, SiftError> {
    pg::join_type(a)
}
pub fn range_empty(a: u64) -> Result<u64, SiftError> {
    pg::range_empty(a)
}
pub fn detoast_range_datum(a: u64) -> Result<*mut PgNode, SiftError> {
    Ok(ext::detoast_range_datum(a)?)
}
pub fn tle_by_resno(a: u64, b: u64) -> Result<*mut PgNode, SiftError> {
    Ok(pg::ast_tle_by_resno(u2p(a), b as i64))
}
pub fn exprcontext_ecxt_per_tuple_memory(a: u64) -> Result<*mut PgNode, SiftError> {
    Ok(fd_ptr(u2p(a), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY))
}
pub fn query_memory_context() -> Result<u64, SiftError> {
    Ok(scalar_op(operations::join_exec, &[13])?.action)
}
pub fn create_estate() -> Result<*mut PgNode, SiftError> {
    pg::create_estate()
}
pub fn template_desc(a: u64) -> Result<*mut PgNode, SiftError> {
    pg::template_desc(a as i64)
}
pub fn copy_datum(a: u64, b: u64, value0: u64) -> Result<u64, SiftError> {
    pg::copy_datum(a, i64::from(b != 0), value0 as i64)
}
pub fn index_relation(a: u64) -> Result<u64, SiftError> {
    pg::index_relation(a, 0)
}
pub fn list_append_unique_ptr(list: *mut PgNode, item: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    pg::unique_ptr(list, item)
}
pub fn list_concat_unique_ptr(left: *mut PgNode, right: *mut PgNode) -> Result<*mut sift_abi::PgList, SiftError> {
    Ok(pg::concat_unique(left, right)?.cast())
}
pub fn copy_head(list: NodeOpt<'_>, count: i64) -> Result<*mut PgNode, SiftError> {
    pg::copy_head(list.as_ptr(), count)
}
pub fn add_members(dst: *mut PgNode, src: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    pg::bms_add_members(dst, src)
}
pub fn eval_const(a: NodeOpt<'_>, b: u64) -> Result<*mut PgNode, SiftError> {
    pg::ast_eval_const(u2p(b), a.as_ptr())
}
pub fn ands_implicit(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    pg::ast_ands_implicit(a)
}
pub fn equal(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    pg::ast_equal(a, b)
}
pub fn node_string(a: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    pg::node_string(a)
}
pub fn actual_clauses(a: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok((pg::ast_actual_clauses(a.as_ptr(), 0)?) as usize as u64)
}
pub fn ands_explicit(a: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    pg::ast_ands_explicit(a.as_ptr())
}
pub fn integer_value(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(inspect::integer_value(a))
}
pub fn boolean_value(a: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(inspect::boolean_value(a.as_ptr()))
}
pub fn op_args(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(read::op_args(a).cast())
}
pub fn relabeltype_arg(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(a, FD_RELABELTYPE_ARG))
}
pub fn sqlvaluefunction_op(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(fd_get(a, FD_SQLVALUEFUNCTION_OP) == 2))
}
pub fn subplan_plan_id(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(a, FD_SUBPLAN_PLAN_ID))
}
pub fn coerceviaio_arg(a: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(fd_get(a.as_ptr(), FD_COERCEVIAIO_ARG))
}
pub fn booleantest_arg(a: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(fd_get(a.as_ptr(), FD_BOOLEANTEST_ARG))
}
pub fn restrict_info(a: *mut PgNode, b: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    pg::restrict_info(a, b)
}
pub fn make_and(a: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    pg::ast_make_and(a.as_ptr())
}
pub fn call_binary_bool(a: *mut PgNode, b: u64, value0: u64, value1: u64) -> Result<u64, SiftError> {
    Ok(pg::call_binary_bool((a) as usize as u64, b, value0, value1)?)
}
pub fn equivalenceclass_ec_relids(a: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    Ok(crate::pg::node_ptr(fd_get(a.as_ptr(), FD_EQUIVALENCECLASS_EC_RELIDS)))
}
pub fn rangetblref_rtindex(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(a, FD_RANGETBLREF_RTINDEX))
}
pub fn rangetblfunction_funcexpr(a: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    Ok(crate::pg::node_ptr(fd_get(a.as_ptr(), FD_RANGETBLFUNCTION_FUNCEXPR)))
}
pub fn base_rel(a: *mut PgNode, b: u64) -> Result<*mut PgNode, SiftError> {
    pg::base_rel(a, b as i64)
}
pub fn join_rel(a: *mut PgNode, b: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    pg::join_rel(a, b)
}
pub fn join_clause(a: *mut PgNode, b: *mut PgNode, value0: *mut PgNode) -> Result<u64, SiftError> {
    pg::join_clause(a, b, value0)
}
pub fn adjust_appendrel(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: *mut PgNode,
    value1: u64,
) -> Result<*mut PgNode, SiftError> {
    pg::ast_adjust_appendrel(b, a, value0, u2p(value1))
}
pub fn index_operand(a: NodeOpt<'_>, b: NodeOpt<'_>, value0: u64) -> Result<u64, SiftError> {
    pg::index_operand(a, b, value0 as i64)
}
pub fn pathkey_pk_eclass(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(crate::pg::node_ptr(fd_get(a, FD_PATHKEY_PK_ECLASS)))
}
pub fn pathkeys_contained(a: u64, b: NodeOpt<'_>) -> Result<u64, SiftError> {
    pg::pathkeys_contained(u2p(a), b.as_ptr())
}
pub fn estimate_groups(a: *mut PgNode, b: *mut PgNode, value0: u64) -> Result<u64, SiftError> {
    Ok(pg::estimate_groups(a, b, f64::from_bits(value0))?.to_bits())
}
pub fn clauselist_selectivity(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok(pg::clauselist_selectivity(a, b, 0, 0, ptr::null_mut())?.to_bits())
}
pub fn pathtarget_exprs(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(a, FD_PATHTARGET_EXPRS))
}
pub fn grouppathextradata_havingqual(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(a, FD_GROUPPATHEXTRADATA_HAVINGQUAL))
}
pub fn copy_target(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    pg::copy_target(a)
}
pub fn project_path(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    pg::project_path(a, b, value0, value1)
}
pub fn parallel_inner(a: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    pg::parallel_inner(a)
}
pub fn sort_path(
    a: NodeOpt<'_>,
    b: NodeOpt<'_>,
    value0: NodeOpt<'_>,
    value1: NodeOpt<'_>,
) -> Result<*mut PgNode, SiftError> {
    pg::sort_path(a.as_ptr(), b.as_ptr(), value0.as_ptr(), value1.as_ptr(), -1.0)
}
pub fn init_node(a: *mut PgNode, b: *mut PgNode, value0: u64) -> Result<*mut PgNode, SiftError> {
    pg::init_node(a, b, value0 as i64)
}
pub fn result_desc(a: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    pg::result_desc(a)
}
pub fn init_expr(a: *mut PgNode, b: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    pg::init_expr(a, b)
}
pub fn eval_qual(a: *mut PgNode, b: u64) -> Result<u64, SiftError> {
    Ok(super::exec::runtime::eval_qual(a, u2p(b))?)
}
pub fn init_qual(a: NodeOpt<'_>, b: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    pg::init_qual(a.as_ptr(), b.as_ptr())
}
pub fn prepare_qual(a: *mut PgNode, b: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(super::exec::runtime::prepare_qual(a, b)?)
}
pub fn project(a: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    pg::project(a)
}
pub fn expr_context(a: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    pg::expr_context(a.as_ptr())
}
pub fn single_slot(a: *mut PgNode, b: u64) -> Result<*mut PgNode, SiftError> {
    pg::single_slot(a, i64::from(b == 1))
}
pub fn null_tuple(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    pg::null_tuple(a)
}
pub fn create_context(a: *mut PgNode, b: *const PgNode) -> Result<*mut sift_abi::HostMemCtx, SiftError> {
    Ok(pg::create_context(a, b)?.cast())
}
pub fn aligned(a: *mut PgNode, b: u64) -> Result<*mut PgNode, SiftError> {
    pg::aligned(a, b, 64, 4)
}
pub fn context_zero(a: *mut PgNode, b: u64) -> Result<*mut PgNode, SiftError> {
    pg::context_zero(a, b)
}
pub fn create_child_context(a: NodeOpt<'_>, b: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    Ok(pointer_op(operations::join_exec, 8, &[a.as_ptr(), b.as_ptr()])?)
}
pub fn memory_copy_string(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(copy_string(a)?)
}
pub fn explainstate_analyze(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(a, FD_EXPLAINSTATE_ANALYZE))
}
pub fn explain_count(state: *mut PgNode, label: &core::ffi::CStr, value: u64) -> Result<(), SiftError> {
    explain(state, label.as_ptr().cast(), 2, &[0, value]).map(|_| ())
}
pub fn explain_text(
    state: *mut PgNode,
    label: &core::ffi::CStr,
    text: *const core::ffi::c_char,
) -> Result<(), SiftError> {
    explain(state, label.as_ptr().cast(), 0, &[text as usize as u64]).map(|_| ())
}
