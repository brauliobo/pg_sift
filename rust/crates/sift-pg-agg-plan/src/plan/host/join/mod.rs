#[cfg(feature = "host-pg")]
pub mod complex;
#[cfg(feature = "host-pg")]
pub mod ext;
#[cfg(feature = "host-pg")]
pub mod structs;
use crate::abi::consts::PVC_RECURSE_PLACEHOLDERS;
use crate::hooks::runtime_ext_sift_mem_allocset_exact_create as sift_mem_allocset_exact_create;
use crate::pg::NodeOpt;
pub use crate::pg::p2u;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set_ptr, field_pointer, list_ptr, node_tags};
use crate::plan::host::fields::*;
use crate::plan::host::{inspect, pg};
use crate::plan::join::pg::CSiftLookupReads;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{ExplainPropertyBool, ExplainPropertyInteger, ExplainPropertyUInteger};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as sys;
unsafe extern "C" {
    fn planstate_tree_walker_impl(ps: *mut c_void, cb: *mut c_void, ctx: *mut c_void) -> bool;
}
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
pub(crate) use super::exec::runtime::prepare_qual;
pub(crate) use ext::detoast_range_datum;
pub(crate) use pg::{
    ast_agg as agg, ast_ands_implicit as ands_implicit, ast_equal as equal, ast_returns_set as returns_set,
    ast_sublink as sublink, ast_window as window, bms_add_members as add_members, boolean_node, context_zero,
    copy_target, create_estate, format_type, init_expr, join_callback as join_cb, join_clause, join_rel, node_string,
    null_tuple, parallel_inner, project, project_path, restrict_info, result_desc,
    unique_ptr as list_append_unique_ptr,
};
pub fn variables(a: *mut PgNode, b: *mut PgNode, c: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = if c == 0 {
        (pg::ast_varnos(b, a)?) as usize as u64
    } else {
        (crate::plan::host::pg::ast_var_clause(a, i64::from(PVC_RECURSE_PLACEHOLDERS))?) as usize as u64
    };
    Ok(out)
}
pub fn make_const(a: u64, value0: u64, value1: u64, value3: u64) -> Result<[*mut PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    out[0] = (pg::make_const(a, -1, 0, value0 as i64, value1, 0, u64::from(value3 != 0))?).cast();
    Ok(out)
}
pub fn boolean_argument(a: NodeOpt<'_>) -> NodeOpt<'_> {
    let arg = if pg::ast_is_not(a.as_ptr()) != 0 {
        pg::ast_not_arg(a.as_ptr())
    } else if node_tags(a.as_ptr(), false).1 == 14 {
        let args = field_pointer(a.as_ptr(), FD_SCALARARRAYOPEXPR_ARGS);
        list_ptr(args.cast(), 0).cast()
    } else {
        fd_ptr(a.as_ptr(), FD_BOOLEXPR_ARGS)
    };
    // SAFETY: the argument is a child of the input expression.
    unsafe { crate::pg::borrow_node(arg) }
}
pub fn text_datum(
    a: u64,
    b: u64,
    value0: NodeOpt<'_>,
    value1: NodeOpt<'_>,
    value2: *mut PgNode,
) -> Result<[*mut PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    let da = pg::text_datum(value2)?;
    let tc = pg::make_const(25, -1, 100, -1, da, 0, 0)?;
    let items = pg::list3(value0.as_ptr(), value1.as_ptr(), tc)?;
    out[0] = pg::make_func(a, b, items, 0, 100, 0)?.cast();
    Ok(out)
}
pub fn mutate_expr(node: u64, context: &mut dyn crate::plan::join::pg::ExprMutate) -> Result<u64, SiftError> {
    pg::raw_mutate_expr(
        u2p(node),
        join_cb(14)?,
        ptr::from_mut(&mut crate::plan::join::pg::ExprCallback::Mutate(context)).cast(),
    )
    .map(|p| p2u(p))
}
pub fn walk_expr(node: u64, context: &mut dyn crate::plan::join::pg::ExprWalk) -> Result<u64, SiftError> {
    pg::raw_walk_expr(
        u2p(node),
        join_cb(15)?,
        ptr::from_mut(&mut crate::plan::join::pg::ExprCallback::Walk(context)).cast(),
    )
}
pub fn walk_query(node: u64, context: &mut dyn crate::plan::join::pg::ExprWalk) -> Result<u64, SiftError> {
    pg::raw_walk_query(
        u2p(node),
        join_cb(15)?,
        ptr::from_mut(&mut crate::plan::join::pg::ExprCallback::Walk(context)).cast(),
    )
}
pub fn type_cache(a: u64) -> Result<u64, SiftError> {
    let ap = pg::type_cache(a, 0x800)?;
    Ok(u64::from(!ap.element.is_null()))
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
/// Adds the lookup reads of the children of `ps` to `reads`.
pub fn walk_lookup_reads(ps: PgRef<'_, sys::Node>, reads: &mut CSiftLookupReads) -> Result<bool, SiftError> {
    let (walker, reads) = (join_cb(16)?, ptr::from_mut(reads));
    // SAFETY: `ps` is a live plan state, and the walker writes only the borrowed counters.
    unsafe { pg_try_call(|| planstate_tree_walker_impl(ps.as_ptr().cast(), walker.cast(), reads.cast())) }
}
pub fn resize(a: *mut PgNode, b: u64, value0: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    Ok(if !a.is_null() { pg::resize(a, b)? } else { pg::context_alloc(value0.as_ptr(), b)? })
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
pub fn copy_slot(a: NodeOpt<'_>, b: NodeOpt<'_>) -> Result<u64, SiftError> {
    pg::copy_slot(a.as_ptr(), b.as_ptr())?;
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
fn explain_state<T>(state: Option<PgRef<'_, T>>) -> *mut sift_abi::PgExplainState {
    state.as_ptr().cast()
}
pub fn explain_bool<T>(state: Option<PgRef<'_, T>>, label: &core::ffi::CStr, value: bool) -> Result<(), SiftError> {
    let state = explain_state(state);
    // SAFETY: a borrowed state belongs to the running EXPLAIN.
    unsafe { pg_try_call(|| ExplainPropertyBool(label.as_ptr(), value, state)) }
}
pub fn explain_integer<T>(
    state: Option<PgRef<'_, T>>,
    label: &core::ffi::CStr,
    unit: Option<&core::ffi::CStr>,
    value: i64,
) -> Result<(), SiftError> {
    let (state, unit) = (explain_state(state), unit.map_or(ptr::null(), core::ffi::CStr::as_ptr));
    // SAFETY: as in `explain_bool`.
    unsafe { pg_try_call(|| ExplainPropertyInteger(label.as_ptr(), unit, value, state)) }
}
pub fn explain_unsigned<T>(
    state: Option<PgRef<'_, T>>,
    label: &core::ffi::CStr,
    unit: &core::ffi::CStr,
    value: u64,
) -> Result<(), SiftError> {
    let state = explain_state(state);
    // SAFETY: as in `explain_bool`.
    unsafe { pg_try_call(|| ExplainPropertyUInteger(label.as_ptr(), unit.as_ptr(), value, state)) }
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
pub fn bms_singleton(member: u32) -> Result<u64, SiftError> {
    Ok((pg::bms_singleton(member.into())?) as usize as u64)
}
pub fn make_integer(a: u64) -> Result<u64, SiftError> {
    Ok((pg::make_integer(a as i64)?) as usize as u64)
}
pub fn make_target_entry(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok((pg::target_entry(u2p(a), b as i64, ptr::null_mut(), 0, 0)?) as usize as u64)
}
pub fn exprcontext_ecxt_per_tuple_memory(a: u64) -> Result<*mut PgNode, SiftError> {
    Ok(fd_ptr(u2p(a), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY))
}
pub fn copy_datum(a: u64, b: u64, value0: u64) -> Result<u64, SiftError> {
    pg::copy_datum(a, i64::from(b != 0), value0 as i64)
}
pub fn actual_clauses(a: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok((pg::ast_actual_clauses(a.as_ptr(), 0)?) as usize as u64)
}
pub fn boolean_value(a: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(inspect::boolean_value(a.as_ptr()))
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
pub fn rangetblref_rtindex(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(a, FD_RANGETBLREF_RTINDEX))
}
pub fn pathkey_pk_eclass(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(crate::pg::node_ptr(fd_get(a, FD_PATHKEY_PK_ECLASS)))
}
pub fn pathkeys_contained(a: u64, b: NodeOpt<'_>) -> Result<u64, SiftError> {
    pg::pathkeys_contained(u2p(a), b.as_ptr())
}
pub fn pathtarget_exprs(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(a, FD_PATHTARGET_EXPRS))
}
pub fn grouppathextradata_havingqual(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(a, FD_GROUPPATHEXTRADATA_HAVINGQUAL))
}
pub fn create_child_context(parent: NodeOpt<'_>, name: &core::ffi::CStr) -> Result<*mut PgNode, SiftError> {
    let parent = parent.as_ptr();
    // SAFETY: `parent` is a live memory context, and the new context copies no pointer but the static name.
    unsafe { pg_try_call(|| sift_mem_allocset_exact_create(parent.cast(), name.as_ptr()).cast()) }
}
pub fn explainstate_analyze(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(fd_get(a, FD_EXPLAINSTATE_ANALYZE))
}
pub fn explain_count<T>(state: Option<PgRef<'_, T>>, label: &core::ffi::CStr, value: u64) -> Result<(), SiftError> {
    explain_integer(state, label, None, value as i64)
}
pub fn explain_text<T>(
    state: Option<PgRef<'_, T>>,
    label: &core::ffi::CStr,
    text: *const core::ffi::c_char,
) -> Result<(), SiftError> {
    let state = explain_state(state).cast();
    pg::explain_text(state, label.as_ptr().cast_mut().cast(), text.cast_mut().cast())
}
