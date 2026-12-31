use crate::guard::opt_slice;
use crate::hooks::{pg_fields, sift_rs_agg_inset_index, sift_rs_agg_inset_sort_dedup, sift_rs_agg_inset_types_ok};
use crate::ile::pg::{
    TAG_CONST, TAG_PARAM, TAG_RESTRICTINFO, TAG_SCALAR_ARRAY_OP, TAG_VAR, cstr_ref, expr_type, list_first, list_len,
    list_nth, node_tag, pg_alloc_in, pg_free, u64_ptr,
};
use crate::ile::{leaf, native};
use crate::ile_pg_entry;
use core::ffi::{c_char, c_int, c_void};
use core::{mem, ptr};
use sift_abi::PgList;
use sift_host::SiftError;
use sift_pg_agg_abi::core_inset::CSiftAggInSet;
use sift_pg_agg_abi::f1_abi_src::SiftAggInputC;
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::pg::planner;
use sift_pg_bm25::planner_maintenance::plan::path::dict_cost;
use sift_pg_core::sys::crt::host_cb as native_ast;
/* ---- 1. Inset & array helpers ---- */
unsafe fn inset_index_impl(keep: *mut sift_abi::HostMemCtx, s: *mut CSiftAggInSet) -> Result<(), SiftError> {
    // SAFETY: caller provides a live `HostMemCtx` and initialized `CSiftAggInSet`.
    unsafe { host_result!(sift_rs_agg_inset_index(keep, s)) }
}
pub unsafe extern "C" fn sift_agg_inset_index(keep: *mut sift_abi::HostMemCtx, s: *mut CSiftAggInSet) {
    ile_pg_entry!((), { unsafe { inset_index_impl(keep, s) } })
}
pub unsafe extern "C" fn sift_agg_array_elems(
    a: *mut c_void,
    elems: *mut *mut usize,
    nulls: *mut *mut bool,
    n: *mut c_int,
) {
    ile_pg_entry!((), {
        let w = native::array_items_raw(a as *mut _)?;
        unsafe {
            *elems = u64_ptr(w[0]);
            *nulls = u64_ptr(w[1]);
            *n = w[2] as c_int;
        }
        Ok(())
    })
}
fn array_datum_of(
    e: *const sift_abi::PgNode,
    params: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
) -> Result<(i32, u64), SiftError> {
    match node_tag(e) {
        TAG_CONST => {
            let kv = pg_fields::const_info(e.cast());
            let nul = (kv >> 32) != 0;
            let raw = leaf::constant_value(e.cast_mut())?;
            Ok((if nul { 2 } else { 3 }, raw))
        }
        TAG_PARAM => {
            let w = native::param_raw(e as *mut _, params, estate.cast())?;
            Ok((w[0] as i32, w[1]))
        }
        _ => Ok((0, 0)),
    }
}
unsafe fn array_ints_impl(
    keep: *mut sift_abi::HostMemCtx,
    arr: *const sift_abi::PgNode,
    vartype: u32,
    params: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
    allow_unbound: bool,
) -> Result<Option<(*const i64, c_int)>, SiftError> {
    // SAFETY: caller provides live `keep`, `arr`, `params`, and `estate` handles.
    unsafe {
        let et = expr_type(arr)?;
        let t = native_ast::element_type(u32::from(et))? as u32;
        if t == 0 || !sift_rs_agg_inset_types_ok(t, vartype) {
            return Ok(None);
        }
        let (res, d) = array_datum_of(arr, params, estate)?;
        if res != 3 {
            return Ok((res == 2 || (res == 1 && allow_unbound)).then_some((ptr::null(), 0)));
        }
        let aw = native::array_raw(d)?;
        let a_ptr = u64_ptr::<c_void>(aw[0]);
        let detoasted_copy = aw[1] != 0;
        let dw = native::array_items_raw(a_ptr as *mut _)?;
        let el = u64_ptr::<u64>(dw[0]);
        let nl = u64_ptr::<bool>(dw[1]);
        let cnt = dw[2] as i32;
        let v = pg_alloc_in(keep, (cnt.max(1) as usize) * mem::size_of::<i64>(), false)?.cast::<i64>();
        let mut out = 0usize;
        let (el_s, nl_s) = (opt_slice(el, cnt.max(0) as usize), opt_slice(nl, cnt.max(0) as usize));
        for i in 0..el_s.len() {
            if !nl_s[i] {
                let k = leaf::integer_key(t, el_s[i])? as i64;
                *v.add(out) = k;
                out += 1;
            }
        }
        pg_free(el.cast())?;
        pg_free(nl.cast())?;
        if detoasted_copy {
            pg_free(a_ptr.cast())?;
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
            let Some((v, cnt)) = array_ints_impl(keep, arr.cast(), vartype, params.cast(), estate, allow_unbound)?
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
            let Some((vals, n)) =
                array_ints_impl(keep, list_nth(args.cast_const().cast(), 1), vtype, params.cast(), estate, true)?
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
        for arm in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<PgList>(arms.cast()) } {
            queries = crate::ile::pg::list_concat(queries, arm)?;
        }
        let rw = native::rel_info_raw(rel as *mut _)?;
        let tuples = f64::from_bits(rw[4]);
        let g = crate::ile::pg::pg_globals()?;
        // SAFETY: the planner state and its clauses are live.
        let sel =
            unsafe { planner::selectivity(planner::live(root)?, PgListRef::from_raw(quals.cast()), rw[0] as u32)? };
        let dc = dict_cost(text as *mut _, queries as *mut _)?;
        Ok(unsafe {
            crate::hooks::sift_rs_agg_text_cost_calc(tuples, g.granule_rows, sel, dc, g.cpu_operator_cost, touch)
        })
    })
}
