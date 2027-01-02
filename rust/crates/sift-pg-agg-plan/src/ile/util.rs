use super::key_rels::{Expr, Rel, Root};
use super::{jsonpath, native};
use crate::abi::consts::UPPERREL_GROUP_AGG;
use crate::hooks::{pg_fields, sift_agg_forced, sift_rs_hash_combine64, sift_rs_live_outer_flags, sift_rs_store_attno};
use crate::ile::leaf;
use crate::ile::pg::{
    TAG_BITMAPSET, TAG_BITSTRING, TAG_BOOLEAN, TAG_BOOLEXPR, TAG_COERCE_VIA_IO, TAG_CONST, TAG_FLOAT, TAG_FUNCEXPR,
    TAG_INTEGER, TAG_INTLIST, TAG_LIST, TAG_NEXT_VALUE_EXPR, TAG_OIDLIST, TAG_OPEXPR, TAG_PARAM, TAG_PART_PRUNE_INFO,
    TAG_PART_PRUNE_STEP_COMBINE, TAG_PART_PRUNE_STEP_OP, TAG_PART_REL_PRUNE_INFO, TAG_SQL_VALUE_FUNC, TAG_STRING,
    TAG_VAR, TAG_XIDLIST, children_of, expr_type, list_first, list_len, node_tag, u64_ptr,
};
use crate::ile_pg_entry;
use crate::pg::NodeOpt;
use crate::pg::planner_node;
use crate::plan::abi::unnest::CLit;
use core::ffi::{c_char, c_int};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgListRef, PgRefOpt};
use sift_pg_sys::{Node, pg as sys};

use sift_abi::handles::{SiftAggSource, SiftAggVexpr, SiftCardStatsView};
use sift_host::SiftError;
use sift_pg_agg_abi::core_misc::sift_agg_force;
use sift_pg_agg_abi::f1_abi_src::SiftAggInputC;
use sift_pg_base::pg::{borrow::PgRef, planner};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg::Path;
const CSTRINGOID: u32 = 2275;
/* ---- Settings, pricing (PG 17 disable_cost preserved), & live hooks ---- */
pub(crate) fn force_price_impl(p: PgRef<'_, Path>) -> Result<(), SiftError> {
    let w = native::path_cost_raw(p.as_ptr().cast())?;
    let sc = f64::from_bits(w[0]);
    let tc = f64::from_bits(w[1]);
    let rs = f64::from_bits(w[2]);
    let rt = f64::from_bits(w[3]);
    let pg17 = w[4] != 0;
    let (ns, nt) = if pg17 && sift_agg_force.load(Ordering::Relaxed) {
        ((sc - rs) + sift_agg_forced(rs), (tc - rt) + sift_agg_forced(rt))
    } else {
        (sift_agg_forced(sc), sift_agg_forced(tc))
    };
    planner::set_costs(p, ns, nt);
    Ok(())
}
pub unsafe extern "C" fn sift_agg_force_price(p: *mut Path) {
    ile_pg_entry!((), { force_price_impl(unsafe { planner::live(p)? }) })
}
pub fn live_paths(root: Root<'_>, stage: c_int, input: Rel<'_>, output: Rel<'_>, extra: Expr<'_>, outer: bool) {
    if !outer && crate::hooks::sift_store_ops_count() == 0 {
        return;
    }
    ile_pg_entry!((), {
        let flags = if outer {
            sift_rs_live_outer_flags(native::store_bool(0)?, native::store_bool(1)?, stage == UPPERREL_GROUP_AGG)
        } else {
            1
        };
        let planner = root.as_ptr().cast();
        let left = input.as_ptr().cast::<PgNode>();
        let right = output.as_ptr().cast();
        if flags & 1 != 0 {
            if outer {
                crate::plan::rewrites::plan_paths::subquery_scope_upper_paths(root, input, output, extra)?;
            }
            native::hooks(
                u64::from(outer),
                planner,
                stage as i64 as u64,
                left,
                right,
                extra.as_ptr().cast::<sift_abi::PgNode>(),
            )?;
        }
        if flags & 2 != 0 {
            native::hooks(2, planner, left, right, extra.as_ptr().cast::<sift_abi::PgNode>(), ptr::null_mut())?;
        }
        Ok(())
    })
}
/* ---- Store dispatch ---- */
pub extern "C" fn sift_agg_rel_owned(relid: u32, is_table: bool) -> bool {
    ile_pg_entry!(false, { rel_owned_impl(relid, is_table) })
}
pub extern "C" fn sift_agg_rel_ordered(relid: u32, is_table: bool) -> bool {
    ile_pg_entry!(false, { rel_ordered_impl(relid, is_table) })
}
pub(crate) fn input_holds_impl(i: &SiftAggInputC, att: c_int, cls: u32) -> Result<bool, SiftError> {
    let ops = crate::hooks::store_ops_for_oid(i.indexoid, i.is_table)?.cast_mut().cast::<PgNode>();
    if ops.is_null() {
        return Ok(false);
    }
    let satt = unsafe { sift_rs_store_attno(i.part_att, i.nkeys, att) };
    native::store_stats_bool(
        0,
        ops,
        u64::from(i.indexoid),
        u64::from(i.is_table),
        satt as i64 as u64,
        u64::from(cls),
        0,
    )
}
pub unsafe extern "C" fn sift_agg_input_holds(inp: *const SiftAggInputC, att: c_int, cls: u32) -> bool {
    ile_pg_entry!(false, { unsafe { input_holds_impl(&*inp, att, cls) } })
}
pub(crate) fn rel_sorted_by_impl(relid: u32, is_table: bool, atts: &[c_int]) -> Result<bool, SiftError> {
    let Some(sorted_by) = order_callback(relid, is_table, |ops| ops.sorted_by)? else { return Ok(false) };
    unsafe { sift_pg_base::pg::pg_try_call(|| sorted_by(relid, is_table, atts.as_ptr(), atts.len() as c_int)) }
}
pub unsafe extern "C" fn sift_agg_rel_sorted_by(relid: u32, is_table: bool, atts: *const c_int, n: c_int) -> bool {
    ile_pg_entry!(false, {
        rel_sorted_by_impl(relid, is_table, unsafe { crate::guard::opt_slice(atts, n.max(0) as usize) })
    })
}
pub(crate) fn with_card_view<R>(
    reloid: u32,
    is_table: bool,
    read: impl FnOnce(Option<crate::plan::pb::core::CardStatsView<'_>>) -> Result<R, SiftError>,
) -> Result<R, SiftError> {
    let ops = crate::hooks::store_ops_for_oid(reloid, is_table)?.cast_mut().cast::<PgNode>();
    if ops.is_null() {
        return read(None);
    }
    let view = native::store_stats_ptr(2, ops, u64::from(reloid), u64::from(is_table), 0, 0, 0)?;
    read(unsafe { PgRef::from_raw(view.cast()) })
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_rel_card_view(reloid: u32, is_table: bool) -> *const SiftCardStatsView {
    ile_pg_entry!(ptr::null(), { with_card_view(reloid, is_table, |view| Ok(view.as_ptr().cast_const().cast())) })
}
pub(crate) fn rel_card_leaf_impl(indexoid: u32, col: i32) -> Result<i32, SiftError> {
    let ops = crate::hooks::store_ops_for_oid(indexoid, false)?.cast_mut().cast::<PgNode>();
    if ops.is_null() {
        return Ok(-1);
    }
    Ok(native::store_stats(3, ops, u64::from(indexoid), col as i64 as u64, 0, 0, 0)? as i64 as i32)
}
fn store_frac_stat(oid: u32, is_table: bool, a0: u64, a1: u64) -> Result<f64, SiftError> {
    let ops = crate::hooks::store_ops_for_oid(oid, is_table)?.cast_mut().cast::<PgNode>();
    if ops.is_null() {
        return Ok(0.0);
    }
    native::store_stats_f64(4, ops, u64::from(oid), a0, a1, 0, 0)
}
pub(crate) fn rel_row_frac_impl(relid: u32) -> Result<f64, SiftError> {
    store_frac_stat(relid, true, 1, 0)
}
pub fn sift_agg_index_addr_frac(indexoid: u32) -> Result<f64, sift_host::SiftError> {
    store_frac_stat(indexoid, false, 0, 1)
}
pub(crate) fn rel_open_impl<'a>(
    estate: PgRef<'a, sift_abi::PgExecutorState>,
    inp: &SiftAggInputC,
    quals: Option<PgRef<'_, SiftAggVexpr>>,
    sorted: bool,
) -> Result<Option<PgRef<'a, SiftAggSource>>, SiftError> {
    let src = native::store_stats_ptr(
        5,
        u64::from(inp.indexoid),
        u64::from(inp.is_table),
        estate.as_ptr(),
        ptr::from_ref(inp),
        quals.map_or(ptr::null_mut(), PgRef::as_ptr),
        u64::from(sorted),
    )?;
    Ok(unsafe { PgRef::from_raw(src.cast()) })
}
pub unsafe extern "C" fn sift_agg_rel_open(
    estate: *mut sift_abi::PgExecutorState,
    inp: *const SiftAggInputC,
    quals: *const SiftAggVexpr,
    sorted: bool,
) -> *mut SiftAggSource {
    ile_pg_entry!(ptr::null_mut(), {
        // SAFETY: C caller provides a valid `SiftAggInputC`.
        unsafe { rel_open_impl(planner::live(estate)?, &*inp, PgRef::from_raw(quals), sorted).map(PgRefOpt::as_ptr) }
    })
}
pub fn rel_par_ok_impl(relid: u32, is_table: bool) -> Result<bool, SiftError> {
    let ops = crate::hooks::store_ops_for_oid(relid, is_table)?.cast_mut().cast::<PgNode>();
    if ops.is_null() {
        return Ok(false);
    }
    native::store_stats_bool(6, ops, 0, 0, 0, 0, 0)
}
pub fn rel_par_plan_impl(
    estate: PgRef<'_, sift_abi::PgExecutorState>,
    inp: &SiftAggInputC,
    out: &mut sift_pg_agg_abi::f1_abi_ws::SiftParPlanC,
) -> Result<(), SiftError> {
    let ops = crate::hooks::store_ops_for_oid(inp.indexoid, inp.is_table)?.cast_mut().cast::<PgNode>();
    if ops.is_null() || !native::store_stats_bool(6, ops, 0, 0, 0, 0, 0)? {
        return Err(SiftError::invariant(format!("relation {} has no parallel source planner", inp.indexoid)));
    }
    native::store_stats(7, ops, estate.as_ptr(), ptr::from_ref(inp), ptr::from_mut(out), 0, 0)?;
    Ok(())
}
/* ---- node_hash & list_hash ---- */
pub fn node_hash_impl(expr: Expr<'_>) -> Result<u64, SiftError> {
    let Some(node) = expr else { return Ok(0) };
    let n = expr.as_ptr().cast::<sift_abi::PgNode>();
    let tag = node_tag(planner_node(&n));
    let mut h = tag as u64;
    match tag {
        TAG_CONST => {
            let Some(constant) = node.cast::<sift_pg_sys::pg::Const>() else {
                return Ok(h);
            };
            h = sift_rs_hash_combine64(h, constant.consttype().into());
            if let Some(value) = constant.value() {
                let hash = if constant.constbyval() {
                    value as u64
                } else {
                    use sift_pg_sys::pg as sys;
                    unsafe {
                        let size =
                            sift_pg_base::pg::guard(|| sys::datumGetSize(value, false, constant.constlen().into()))?;
                        u64::from(sys::hash_bytes(sys::DatumGetPointer(value), size as i32))
                    }
                };
                h = sift_rs_hash_combine64(h, hash);
            }
            Ok(h)
        }
        TAG_PARAM | TAG_VAR => {
            let (packed, bits) = if tag == TAG_PARAM {
                (native_ast::param(n.cast()), 8)
            } else {
                (pg_fields::var_info(planner_node(&n.cast())), 16)
            };
            let key = packed & ((1 << bits) - 1);
            let id = (packed >> bits) as i16 as i64 as u64;
            Ok(sift_rs_hash_combine64(sift_rs_hash_combine64(h, key), id))
        }
        TAG_STRING => {
            let sh = leaf::string_hash(n)?;
            Ok(sift_rs_hash_combine64(h, sh))
        }
        TAG_OPEXPR | TAG_FUNCEXPR | TAG_BOOLEXPR => {
            let (head, args) = if let Some(op) = node.cast::<sys::OpExpr>() {
                (u64::from(op.opno()), op.args())
            } else if let Some(func) = node.cast::<sys::FuncExpr>() {
                (u64::from(func.funcid()), func.args())
            } else if let Some(boolean) = node.cast::<sys::BoolExpr>() {
                (native_ast::bool_kind(n) & 0xffff_ffff, boolean.args())
            } else {
                return Err(SiftError::invariant("unexpected expression tag"));
            };
            Ok(sift_rs_hash_combine64(sift_rs_hash_combine64(h, head), node_hash_impl(args.node())?))
        }
        TAG_LIST => Ok(sift_rs_hash_combine64(h, list_hash_impl(node.list().unwrap_or(PgListRef::NIL))?)),
        _ => Ok(h),
    }
}
pub fn list_hash_impl(l: PgListRef<'_, Node>) -> Result<u64, SiftError> {
    let mut h = l.len() as u64;
    for item in l.iter() {
        h = sift_rs_hash_combine64(h, node_hash_impl(item)?);
    }
    Ok(h)
}
/* ---- jsonb/jsonpath literal leaves ---- */
pub(super) extern "C" fn jsonb_lit(v: Option<&sys::JsonbValue>, lit: Option<&mut CLit>) -> bool {
    let (Some(v), Some(lit)) = (v, lit) else { return false };
    let Some(value) = jsonpath::json_literal(v) else { return false };
    *lit = value;
    true
}

pub(super) extern "C" fn jsonpath_lit(
    v: Option<&sys::JsonPathItem>,
    vars: Option<PgRef<'_, sys::Jsonb>>,
    lit: Option<&mut CLit>,
) -> bool {
    ile_pg_entry!(false, {
        let (Some(v), Some(lit)) = (v, lit) else { return Ok(false) };
        let Some(value) = jsonpath::path_literal(v, vars)? else { return Ok(false) };
        *lit = value;
        Ok(true)
    })
}

pub(super) extern "C" fn jsonpath_key(v: Option<&sys::JsonPathItem>) -> *mut c_char {
    ile_pg_entry!(ptr::null_mut(), {
        let Some(v) = v else { return Ok(ptr::null_mut()) };
        jsonpath::path_key(v).map(PgRefOpt::as_ptr)
    })
}

pub(super) extern "C" fn jsonpath_vars(vars: Option<PgRef<'_, sys::Node>>, ok: Option<&mut bool>) -> *const sys::Jsonb {
    ile_pg_entry!(ptr::null(), {
        let object = jsonpath::variables(vars)?;
        if let Some(ok) = ok {
            *ok = object.is_some();
        }
        Ok(object.flatten().as_ptr().cast_const())
    })
}
/* ---- session_dependent & packed_has_volatile ---- */
fn session_value_walk(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    if n.is_none() {
        return Ok(false);
    }
    match node_tag(planner_node(&n.as_ptr())) {
        TAG_SQL_VALUE_FUNC | TAG_NEXT_VALUE_EXPR => return Ok(true),
        TAG_COERCE_VIA_IO => {
            let w = native::coercion_raw(n.as_ptr() as *mut _)?;
            let arg_t = expr_type(planner_node(&u64_ptr(w[0])))?;
            if !native::guc_bool(0, u64::from(arg_t))? || !native::guc_bool(1, w[1])? || !native::guc_bool(2, w[2])? {
                return Ok(true);
            }
        }
        TAG_FUNCEXPR => {
            let res_t = pg_fields::result_type(planner_node(&n.as_ptr().cast())) as u32;
            if res_t == CSTRINGOID {
                let args = pg_fields::func_args(planner_node(&n.as_ptr().cast())).as_ptr();
                if list_len(planner_node(&args)) != 1 {
                    return Ok(true);
                }
                let a0_t = expr_type(list_first(crate::pg::planner_list(&args)))?;
                if !native::guc_bool(0, u64::from(a0_t))? {
                    return Ok(true);
                }
            }
        }
        _ => {}
    }
    for child in children_of(n, 0, 0)? {
        if session_value_walk(unsafe { PgRef::from_raw(u64_ptr(child)) })? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(crate) fn packed_expr_matches(n: Expr<'_>, volatile_only: bool) -> Result<bool, SiftError> {
    let Some(node) = n else { return Ok(false) };
    let n = node.as_ptr().cast::<PgNode>();
    match node_tag(Some(node)) {
        TAG_LIST => {
            for item in node.list().unwrap_or_default() {
                if packed_expr_matches(item, volatile_only)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        TAG_PART_PRUNE_INFO => {
            let infos = native::partition_ptr(n, 0)?;
            packed_expr_matches(planner_node(&infos), volatile_only)
        }
        TAG_PART_REL_PRUNE_INFO => {
            let w = native::partition_raw(n, 1)?;
            Ok(packed_expr_matches(planner_node(&u64_ptr(w[0])), volatile_only)?
                || packed_expr_matches(planner_node(&u64_ptr(w[1])), volatile_only)?)
        }
        TAG_PART_PRUNE_STEP_OP => {
            let exprs = native::partition_ptr(n, 2)?;
            packed_expr_matches(planner_node(&exprs), volatile_only)
        }
        TAG_VAR
        | TAG_CONST
        | TAG_PARAM
        | TAG_PART_PRUNE_STEP_COMBINE
        | TAG_BITMAPSET
        | TAG_INTLIST
        | TAG_OIDLIST
        | TAG_XIDLIST
        | TAG_INTEGER
        | TAG_FLOAT
        | TAG_STRING
        | TAG_BOOLEAN
        | TAG_BITSTRING => Ok(false),
        _ => {
            if volatile_only {
                Ok(native_ast::volatile(n.cast())? != 0)
            } else {
                Ok(session_value_walk(crate::pg::opt_abi(Some(node)))? || native_ast::mutable(n.cast())? != 0)
            }
        }
    }
}
pub extern "C" fn sift_agg_session_dependent(n: Expr<'_>) -> bool {
    ile_pg_entry!(false, { packed_expr_matches(n, false) })
}
pub extern "C" fn sift_agg_packed_has_volatile(n: Expr<'_>) -> bool {
    ile_pg_entry!(false, { packed_expr_matches(n, true) })
}
pub(crate) fn order_callback<T>(
    relid: u32,
    is_table: bool,
    select: impl FnOnce(&sift_pg_agg_exec::abi::win_topn::CSiftOrderOps) -> Option<T>,
) -> Result<Option<T>, SiftError> {
    let order = crate::hooks::store_order_ops(relid, is_table)?;
    // SAFETY: the registered store owns its immutable callbacks during selection.
    Ok(unsafe { order.as_ref() }.and_then(select))
}
pub(crate) fn rel_owned_impl(relid: u32, is_table: bool) -> Result<bool, SiftError> {
    Ok(!crate::hooks::store_ops_for_oid(relid, is_table)?.is_null())
}
pub(crate) fn rel_ordered_impl(relid: u32, is_table: bool) -> Result<bool, SiftError> {
    Ok(!crate::hooks::store_order_ops(relid, is_table)?.is_null())
}
