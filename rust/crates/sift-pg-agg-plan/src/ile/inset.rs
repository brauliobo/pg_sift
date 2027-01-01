use crate::guard::opt_slice;
use crate::hooks::{pg_fields, sift_rs_agg_inset_index, sift_rs_agg_inset_sort_dedup, sift_rs_agg_inset_types_ok};
use crate::ile::pg::{
    TAG_RESTRICTINFO, TAG_SCALAR_ARRAY_OP, TAG_VAR, cstr_ref, expr_type, list_first, list_len, list_nth, node_tag,
    pg_alloc_in, pg_free, u64_ptr,
};
use crate::ile::{leaf, native};
use crate::ile_pg_entry;
use crate::pg::NodeOpt;
use core::ffi::{c_char, c_int, c_void};
use core::{mem, ptr};
use sift_abi::PgList;
use sift_host::SiftError;
use sift_pg_agg_abi::core_inset::CSiftAggInSet;
use sift_pg_agg_abi::f1_abi_src::SiftAggInputC;
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::planner;
use sift_pg_bm25::planner_maintenance::plan::path::dict_cost;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg as sys;
/* ---- 1. Inset & array helpers ---- */
unsafe fn inset_index_impl(keep: *mut sift_abi::HostMemCtx, s: *mut CSiftAggInSet) -> Result<(), SiftError> {
    // SAFETY: caller provides a live `HostMemCtx` and initialized `CSiftAggInSet`.
    unsafe { host_result!(sift_rs_agg_inset_index(keep, s)) }
}
pub unsafe extern "C" fn sift_agg_inset_index(keep: *mut sift_abi::HostMemCtx, s: *mut CSiftAggInSet) {
    ile_pg_entry!((), { unsafe { inset_index_impl(keep, s) } })
}
pub(super) unsafe fn array<'p>(value: u64) -> Result<PgRef<'p, sys::ArrayType>, SiftError> {
    unsafe { planner::live(sift_pg_base::pg::guard(|| sys::pg_detoast_datum(sys::DatumGetPointer(value as usize)))?) }
}

pub(super) unsafe fn array_count(value: u64) -> Result<i32, SiftError> {
    let array = unsafe { array(value)? };
    let count = planner::array_len(array)?;
    if array.as_ptr() != sys::DatumGetPointer(value as usize) {
        pg_free(array.as_ptr().cast())?;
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

unsafe fn array_ints_impl(
    keep: *mut sift_abi::HostMemCtx,
    arr: NodeOpt<'_>,
    vartype: u32,
    params: NodeOpt<'_>,
    estate: *mut sift_abi::PgExecutorState,
    allow_unbound: bool,
) -> Result<Option<(*const i64, c_int)>, SiftError> {
    // SAFETY: caller provides live `keep`, `arr`, `params`, and `estate` handles.
    unsafe {
        let et = expr_type(arr.as_ptr())?;
        let t = native_ast::element_type(u32::from(et))? as u32;
        if t == 0 || !sift_rs_agg_inset_types_ok(t, vartype) {
            return Ok(None);
        }
        let d = match binding(
            planner::live(arr.as_ptr())?,
            PgRef::from_raw(params.as_ptr().cast()),
            PgRef::from_raw(estate.cast()),
        )? {
            Binding::Value(value) => value as u64,
            Binding::Null => return Ok(Some((ptr::null(), 0))),
            Binding::Unbound if allow_unbound => return Ok(Some((ptr::null(), 0))),
            _ => return Ok(None),
        };
        let array = array(d)?;
        let planner::ArrayValues { values: el, nulls: nl, count: cnt, .. } = planner::deconstruct(array)?;
        let v = pg_alloc_in(keep, (cnt.max(1) as usize) * mem::size_of::<i64>(), false)?.cast::<i64>();
        let mut out = 0usize;
        let (el_s, nl_s) = (opt_slice(el, cnt.max(0) as usize), opt_slice(nl, cnt.max(0) as usize));
        for (&item, &is_null) in el_s.iter().zip(nl_s) {
            if !is_null {
                let k = leaf::integer_key(t, item as u64)? as i64;
                *v.add(out) = k;
                out += 1;
            }
        }
        pg_free(el.cast())?;
        pg_free(nl.cast())?;
        if array.as_ptr() != sys::DatumGetPointer(d as usize) {
            pg_free(array.as_ptr().cast())?;
        }
        let n_out = sift_rs_agg_inset_sort_dedup(v, out as c_int);
        Ok(Some((v, n_out)))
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
            let Some((v, cnt)) = array_ints_impl(
                keep,
                PgRef::from_raw(arr.cast()),
                vartype,
                PgRef::from_raw(params.cast()),
                estate,
                allow_unbound,
            )?
            else {
                return Ok(false);
            };
            *vals = v;
            *n = cnt;
            Ok(true)
        }
    })
}
pub unsafe extern "C" fn sift_agg_inset_of(
    keep: *mut sift_abi::HostMemCtx,
    clause: *const c_void,
    relid: u32,
    params: *mut c_void,
    inp: *mut SiftAggInputC,
    out: *mut CSiftAggInSet,
) -> bool {
    unsafe {
        ile_pg_entry!(false, {
            let sa = if node_tag(clause.cast()) == TAG_RESTRICTINFO {
                u64_ptr::<sift_abi::PgNode>(native::restriction_raw(clause as *mut _)?[0]).cast_const()
            } else {
                clause.cast()
            };
            if node_tag(sa.cast()) != TAG_SCALAR_ARRAY_OP {
                return Ok(false);
            }
            let saw = native_ast::scalar_op(sa.cast());
            let opno = saw as u32;
            let use_or = (saw >> 32) != 0;
            let args = u64_ptr::<sift_abi::PgNode>(native_ast::scalar_args(sa.cast()));
            if !use_or || list_len(args.cast_const().cast()) != 2 {
                return Ok(false);
            }
            let opname = native::opname_ptr(u64::from(opno))?.cast::<c_char>();
            if cstr_ref(opname) != Some("=") {
                return Ok(false);
            }
            let var = list_first(args.cast_const().cast());
            if node_tag(var) != TAG_VAR {
                return Ok(false);
            }
            let vv = pg_fields::var_info(var.cast());
            let vno = (vv & 0xffff) as u32;
            let vatt = ((vv >> 16) & 0xffff) as i16;
            let vlup = ((vv >> 32) & 0xffff) as u32;
            let vtype = pg_fields::var_type(var.cast()) as u32;
            if vno != relid || vlup != 0 || vatt <= 0 {
                return Ok(false);
            }
            let estate = (*inp).estate;
            let Some((vals, n)) = array_ints_impl(
                keep,
                PgRef::from_raw(list_nth(args.cast_const().cast(), 1)),
                vtype,
                PgRef::from_raw(params.cast()),
                estate,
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
            (*out).vals = vals;
            (*out).n = n;
            inset_index_impl(keep, out)?;
            Ok(true)
        })
    }
}
pub unsafe extern "C" fn sift_agg_text_cost(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    text: *mut c_void,
    quals: *mut c_void,
    arms: *mut PgList,
    touch: *mut f64,
) -> f64 {
    ile_pg_entry!(0.0, {
        let mut queries: *mut PgList = ptr::null_mut();
        for arm in crate::plan::host::client::list_ptrs(arms.cast()).map(|p| p.cast::<PgList>()) {
            queries = crate::ile::pg::list_concat(queries, arm)?;
        }
        let rw = native::rel_info_raw(rel as *mut _)?;
        let tuples = f64::from_bits(rw[4]);
        let g = crate::ile::pg::pg_globals()?;
        // SAFETY: the planner state and its clauses are live.
        let sel =
            unsafe { planner::selectivity(planner::live(root)?, PgListRef::from_raw(quals.cast()), rw[0] as u32)? };
        let dc = dict_cost(text as *mut _, queries as *mut _)?;
        let (cost, touched) =
            sift_agg_exec::inset::text_bridge_cost(tuples, g.granule_rows, sel, dc, g.cpu_operator_cost);
        unsafe { sift_pg_base::guard::write_opt(touch, touched) };
        Ok(cost)
    })
}
