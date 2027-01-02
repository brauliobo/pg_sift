use super::key_rels::Expr;
use crate::guard::opt_slice;
use crate::hooks::{pg_fields, sift_rs_agg_inset_index, sift_rs_agg_inset_types_ok};
use crate::ile::pg::{
    TAG_RESTRICTINFO, TAG_SCALAR_ARRAY_OP, TAG_VAR, expr_type, list_first, list_len, list_nth, node_tag, u64_ptr,
};
use crate::ile::{leaf, native};
use crate::ile_pg_entry;
use crate::pg::planner_node;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
use sift_pg_agg_abi::core_inset::CSiftAggInSet;
use sift_pg_agg_abi::f1_abi_src::SiftAggInputC;
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{McxtOps, McxtRef, planner};
use sift_pg_bm25::planner_maintenance::plan::path::dict_cost;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg as sys;
/* ---- 1. Inset & array helpers ---- */
pub extern "C" fn sift_agg_inset_index(keep: McxtRef<'_>, s: Option<&mut CSiftAggInSet>) {
    let Some(s) = s else { return };
    ile_pg_entry!((), { unsafe { host_result!(sift_rs_agg_inset_index(keep.as_ptr(), s)) } })
}
pub(super) unsafe fn array<'p>(value: u64) -> Result<PgRef<'p, sys::ArrayType>, SiftError> {
    unsafe { planner::live(sift_pg_base::pg::guard(|| sys::pg_detoast_datum(sys::DatumGetPointer(value as usize)))?) }
}

pub(super) unsafe fn array_count(value: u64) -> Result<i32, SiftError> {
    let array = unsafe { array(value)? };
    let count = planner::array_len(array)?;
    if array.as_ptr() != sys::DatumGetPointer(value as usize) {
        leaf::free(array.as_ptr().cast())?;
    }
    Ok(count)
}

pub unsafe extern "C" fn sift_agg_array_elems(
    a: *mut c_void,
    elems: *mut *mut usize,
    nulls: *mut *mut bool,
    n: *mut c_int,
) {
    ile_pg_entry!((), {
        unsafe {
            let data = planner::deconstruct(planner::live(a)?)?;
            (*elems, *nulls, *n) = (data.values, data.nulls, data.count);
            Ok(())
        }
    })
}
pub(super) enum Binding {
    Unknown,
    Unbound,
    Null,
    Value(sys::Datum),
}

pub(super) fn binding(
    expr: PgRef<'_, sys::Node>,
    params: Option<PgRef<'_, sys::ParamListInfoData>>,
    estate: Option<PgRef<'_, sys::EState>>,
) -> Result<Binding, SiftError> {
    if let Some(constant) = expr.cast::<sys::Const>() {
        return Ok(constant.value().map_or(Binding::Null, Binding::Value));
    }
    let Some(param) = expr.cast::<sys::Param>() else { return Ok(Binding::Unknown) };
    match param.paramkind() {
        sys::ParamKind::PARAM_EXTERN if params.is_none() => return Ok(Binding::Unbound),
        sys::ParamKind::PARAM_EXEC => {
            let Some(state) = estate else { return Ok(Binding::Unbound) };
            if state.es_param_exec_vals().is_null() {
                return Ok(Binding::Unknown);
            }
        }
        sys::ParamKind::PARAM_EXTERN => {}
        _ => return Ok(Binding::Unknown),
    }
    let (found, null, value) = unsafe {
        crate::plan::expr::lower::vx_param_eval(
            planner::live(param.as_ptr())?,
            params.and_then(|p| PgRef::from_raw(p.as_ptr().cast())),
            estate.and_then(|e| PgRef::from_raw(e.as_ptr().cast())),
        )?
    };
    Ok(if !found {
        Binding::Unknown
    } else if null {
        Binding::Null
    } else {
        Binding::Value(value as usize)
    })
}

fn array_ints_impl<'a>(
    keep: McxtRef<'a>,
    arr: Expr<'_>,
    vartype: u32,
    params: Option<PgRef<'_, sys::ParamListInfoData>>,
    estate: Option<PgRef<'_, sys::EState>>,
    allow_unbound: bool,
) -> Result<Option<&'a [i64]>, SiftError> {
    // SAFETY: caller provides live `keep`, `arr`, `params`, and `estate` handles.
    unsafe {
        let et = expr_type(arr)?;
        let t = native_ast::element_type(u32::from(et))? as u32;
        if t == 0 || !sift_rs_agg_inset_types_ok(t, vartype) {
            return Ok(None);
        }
        let d = match binding(arr.ok_or_else(|| SiftError::invariant("expected an array expression"))?, params, estate)?
        {
            Binding::Value(value) => value as u64,
            Binding::Null => return Ok(Some(&[])),
            Binding::Unbound if allow_unbound => return Ok(Some(&[])),
            _ => return Ok(None),
        };
        let array = array(d)?;
        let planner::ArrayValues { values: el, nulls: nl, count: cnt, .. } = planner::deconstruct(array)?;
        let v = keep.alloc_zeroed_slice::<i64>(cnt as usize)?;
        let mut out = 0usize;
        let (el_s, nl_s) = (opt_slice(el, cnt.max(0) as usize), opt_slice(nl, cnt.max(0) as usize));
        for (&item, &is_null) in el_s.iter().zip(nl_s) {
            if !is_null {
                let k = leaf::integer_key(t, item as u64)? as i64;
                v[out] = k;
                out += 1;
            }
        }
        if !el.is_null() {
            leaf::free(el.cast())?;
        }
        if !nl.is_null() {
            leaf::free(nl.cast())?;
        }
        if array.as_ptr() != sys::DatumGetPointer(d as usize) {
            leaf::free(array.as_ptr().cast())?;
        }
        let n = sift_agg_exec::inset::inset_sort_dedup(&mut v[..out]);
        Ok(Some(&v[..n]))
    }
}
pub unsafe extern "C" fn sift_agg_array_ints(
    keep: *mut sift_abi::HostMemCtx,
    arr: *const c_void,
    vartype: u32,
    params: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
    allow_unbound: bool,
    vals: *mut *const i64,
    n: *mut c_int,
) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: C caller provides live handles and writable `vals`/`n`.
        unsafe {
            let Some(v) = array_ints_impl(
                McxtRef::from_raw(keep),
                PgRef::from_raw(arr.cast()),
                vartype,
                PgRef::from_raw(params.cast()),
                PgRef::from_raw(estate.cast()),
                allow_unbound,
            )?
            else {
                return Ok(false);
            };
            *vals = if v.is_empty() { ptr::null() } else { v.as_ptr() };
            *n = v.len() as c_int;
            Ok(true)
        }
    })
}
pub extern "C" fn sift_agg_inset_of(
    keep: McxtRef<'_>,
    clause: Expr<'_>,
    relid: u32,
    params: Option<PgRef<'_, sys::ParamListInfoData>>,
    inp: Option<&mut SiftAggInputC>,
    out: Option<&mut CSiftAggInSet>,
) -> bool {
    let (Some(inp), Some(out)) = (inp, out) else { return false };
    let clause = clause.map_or(ptr::null(), |n| n.as_ptr().cast::<c_void>());
    let keep = keep.as_ptr();
    let params = params.map_or(ptr::null_mut(), |p| p.as_ptr().cast::<c_void>());
    let inp: *mut SiftAggInputC = inp;
    let out: *mut CSiftAggInSet = out;
    unsafe {
        ile_pg_entry!(false, {
            let sa = if node_tag(planner_node(&clause.cast_mut().cast())) == TAG_RESTRICTINFO {
                u64_ptr::<sift_abi::PgNode>(native::restriction_raw(clause as *mut _)?[0]).cast_const()
            } else {
                clause.cast()
            };
            if node_tag(planner_node(&sa.cast_mut().cast())) != TAG_SCALAR_ARRAY_OP {
                return Ok(false);
            }
            let saw = native_ast::scalar_op(sa.cast());
            let opno = saw as u32;
            let use_or = (saw >> 32) != 0;
            let args = u64_ptr::<sift_abi::PgNode>(native_ast::scalar_args(sa.cast()));
            if !use_or || list_len(planner_node(&args.cast())) != 2 {
                return Ok(false);
            }
            let opname = native::opname_ptr(u64::from(opno))?.cast::<c_char>();
            if crate::guard::opt_cstr(opname) != Some("=") {
                return Ok(false);
            }
            let operands = args.cast();
            let var = list_first(crate::pg::planner_list(&operands));
            if node_tag(var) != TAG_VAR {
                return Ok(false);
            }
            let var = var.map_or(ptr::null_mut(), |n| n.as_ptr().cast::<sift_abi::PgNode>());
            let vv = pg_fields::var_info(planner_node(&var.cast()));
            let vno = (vv & 0xffff) as u32;
            let vatt = ((vv >> 16) & 0xffff) as i16;
            let vlup = ((vv >> 32) & 0xffff) as u32;
            let vtype = pg_fields::var_type(planner_node(&var.cast())) as u32;
            if vno != relid || vlup != 0 || vatt <= 0 {
                return Ok(false);
            }
            let estate = (*inp).estate;
            let Some(vals) = array_ints_impl(
                McxtRef::from_raw(keep),
                list_nth(crate::pg::planner_list(&operands), 1),
                vtype,
                PgRef::from_raw(params.cast()),
                PgRef::from_raw(estate.cast()),
                true,
            )?
            else {
                return Ok(false);
            };
            let slot = leaf::add_var(inp.cast(), var)? as i64 as c_int;
            if slot < 0 {
                return Ok(false);
            }
            (*out).slot = slot;
            (*out).vals = if vals.is_empty() { ptr::null() } else { vals.as_ptr() };
            (*out).n = vals.len() as c_int;
            host_result!(sift_rs_agg_inset_index(keep, out))?;
            Ok(true)
        })
    }
}
pub extern "C" fn sift_agg_text_cost(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    rel: Option<PgRef<'_, sys::RelOptInfo>>,
    text: crate::pg::NodeOpt<'_>,
    quals: PgListRef<'_, sift_pg_sys::Node>,
    arms: PgListRef<'_, sift_pg_sys::Node>,
    touch: Option<&mut f64>,
) -> f64 {
    ile_pg_entry!(0.0, {
        let Some(root) = root else { return Ok(0.0) };
        let Some(rel) = rel else { return Ok(0.0) };
        let mut queries = PgListRef::NIL;
        for arm in arms.iter().flatten() {
            if let Some(list) = arm.list() {
                queries = crate::ile::pg::list_concat(queries, list)?;
            }
        }
        let rw = native::rel_info_raw(rel.as_ptr().cast())?;
        let tuples = f64::from_bits(rw[4]);
        let g = crate::ile::pg::pg_globals()?;
        let sel = planner::selectivity(root, quals, rw[0] as u32)?;
        let Some(text) = text else { return Ok(0.0) };
        let dc = dict_cost(text, queries)?;
        let (cost, touched) =
            sift_agg_exec::inset::text_bridge_cost(tuples, g.granule_rows, sel, dc, g.cpu_operator_cost);
        if let Some(touch) = touch {
            *touch = touched;
        }
        Ok(cost)
    })
}
