//! Rust implementation of IN-set construction (`sift_agg_inset_*`, `sift_agg_array_*`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::guard::{host_try, opt_slice};
use crate::ile_pg_entry;
use crate::r3_agv_ffi::inset::{
    CSiftAggInSet, sift_rs_agg_inset_index, sift_rs_agg_inset_sort_dedup,
    sift_rs_agg_inset_types_ok,
};
use crate::r3_core_ffi::host_cb::pg_op;
use crate::r3_f1_ws_ffi::abi_src::SiftAggInputC;

use super::pg_leaf::{
    TAG_CONST, TAG_PARAM, TAG_RESTRICTINFO, TAG_SCALAR_ARRAY_OP, TAG_VAR, cstr_ref, expr_type,
    ile_op, ile_op_ptr, ile_op_raw, list_len, list_nth, node_tag, pg_alloc_in, pg_free, ptr_u64,
    u64_ptr,
};

/* ---- 1. Inset & array helpers ---- */

pub(crate) fn inset_index_impl(keep: *mut c_void, s: *mut CSiftAggInSet) -> Result<(), SiftError> {
    host_try(|eb| {
        // SAFETY: caller provides valid `keep` MemoryContext and `s`.
        unsafe { sift_rs_agg_inset_index(keep.cast(), s, eb) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_inset_index(keep: *mut c_void, s: *mut CSiftAggInSet) {
    ile_pg_entry!((), { inset_index_impl(keep, s) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_array_elems(
    a: *mut c_void,
    elems: *mut *mut usize,
    nulls: *mut *mut bool,
    n: *mut c_int,
) {
    ile_pg_entry!((), {
        let w = ile_op_raw(306, &[ptr_u64(a)])?;
        // SAFETY: caller provides writable out pointers.
        unsafe {
            *elems = u64_ptr(w[0]);
            *nulls = u64_ptr(w[1]);
            *n = w[2] as c_int;
        }
        Ok(())
    })
}

fn array_datum_of(
    e: *const c_void,
    params: *mut c_void,
    estate: *mut c_void,
) -> Result<(i32, u64), SiftError> {
    match node_tag(e)? {
        TAG_CONST => {
            let kv = pg_op(11, ptr_u64(e), 0, 0)?;
            let nul = (kv >> 32) != 0;
            let raw = ile_op(320, &[ptr_u64(e)])?;
            Ok((if nul { 2 } else { 3 }, raw))
        }
        TAG_PARAM => {
            let w = ile_op_raw(309, &[ptr_u64(e), ptr_u64(params), ptr_u64(estate)])?;
            Ok((w[0] as i32, w[1]))
        }
        _ => Ok((0, 0)),
    }
}

pub(crate) fn array_ints_impl(
    keep: *mut c_void,
    arr: *const c_void,
    vartype: u32,
    params: *mut c_void,
    estate: *mut c_void,
    allow_unbound: bool,
    vals: *mut *const i64,
    n_out: *mut c_int,
) -> Result<bool, SiftError> {
    let et = expr_type(arr)?;
    let t = pg_op(25, u64::from(et), 0, 11)? as u32;
    if t == 0 || !sift_rs_agg_inset_types_ok(t, vartype) {
        return Ok(false);
    }
    let (res, d) = array_datum_of(arr, params, estate)?;
    if res != 3 {
        // SAFETY: caller provides writable out pointers.
        unsafe {
            *vals = ptr::null();
            *n_out = 0;
        }
        return Ok(res == 2 || (res == 1 && allow_unbound));
    }
    let aw = ile_op_raw(307, &[d])?;
    let a_ptr = u64_ptr::<c_void>(aw[0]);
    let detoasted_copy = aw[1] != 0;
    let dw = ile_op_raw(306, &[ptr_u64(a_ptr)])?;
    let el = u64_ptr::<u64>(dw[0]);
    let nl = u64_ptr::<bool>(dw[1]);
    let cnt = dw[2] as i32;
    let v = pg_alloc_in(
        keep,
        (cnt.max(1) as usize) * core::mem::size_of::<i64>(),
        false,
    )?
    .cast::<i64>();
    let mut out = 0usize;
    // SAFETY: `el` and `nl` have length `cnt` from `deconstruct_array`; `v` has room for `cnt`.
    let (el_s, nl_s) = unsafe {
        (
            opt_slice(el, cnt.max(0) as usize),
            opt_slice(nl, cnt.max(0) as usize),
        )
    };
    for i in 0..el_s.len() {
        if !nl_s[i] {
            let k = ile_op(308, &[u64::from(t), el_s[i]])? as i64;
            // SAFETY: `out < cnt`.
            unsafe { *v.add(out) = k };
            out += 1;
        }
    }
    pg_free(el.cast())?;
    pg_free(nl.cast())?;
    if detoasted_copy {
        pg_free(a_ptr)?;
    }
    // SAFETY: `v` has `out` initialized `i64` values; `vals` and `n_out` are writable.
    unsafe {
        *vals = v;
        *n_out = sift_rs_agg_inset_sort_dedup(v, out as c_int);
    }
    Ok(true)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_array_ints(
    keep: *mut c_void,
    arr: *const c_void,
    vartype: u32,
    params: *mut c_void,
    estate: *mut c_void,
    allow_unbound: bool,
    vals: *mut *const i64,
    n: *mut c_int,
) -> bool {
    ile_pg_entry!(false, {
        array_ints_impl(keep, arr, vartype, params, estate, allow_unbound, vals, n)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_inset_of(
    keep: *mut c_void,
    clause: *const c_void,
    relid: u32,
    params: *mut c_void,
    inp: *mut SiftAggInputC,
    out: *mut CSiftAggInSet,
) -> bool {
    ile_pg_entry!(false, {
        let sa = if node_tag(clause)? == TAG_RESTRICTINFO {
            u64_ptr::<c_void>(ile_op_raw(19, &[ptr_u64(clause)])?[0]).cast_const()
        } else {
            clause
        };
        if node_tag(sa)? != TAG_SCALAR_ARRAY_OP {
            return Ok(false);
        }
        let saw = pg_op(27, ptr_u64(sa), 0, 0)?;
        let opno = saw as u32;
        let use_or = (saw >> 32) != 0;
        let args = u64_ptr::<c_void>(pg_op(27, ptr_u64(sa), 0, 1)?);
        if !use_or || list_len(args)? != 2 {
            return Ok(false);
        }
        let opname = ile_op_ptr(100, &[u64::from(opno)])?.cast::<c_char>();
        if cstr_ref(opname) != Some("=") {
            return Ok(false);
        }
        let var = list_nth(args, 0)?;
        if node_tag(var)? != TAG_VAR {
            return Ok(false);
        }
        let vv = pg_op(10, ptr_u64(var), 0, 0)?;
        let vno = (vv & 0xffff) as u32;
        let vatt = ((vv >> 16) & 0xffff) as i16;
        let vlup = ((vv >> 32) & 0xffff) as u32;
        let vtype = pg_op(10, ptr_u64(var), 0, 1)? as u32;
        if vno != relid || vlup != 0 || vatt <= 0 {
            return Ok(false);
        }
        // SAFETY: `inp` is a valid `SiftAggInput` pointer.
        let estate = unsafe { (*inp).estate };
        let mut vals: *const i64 = ptr::null();
        let mut n: c_int = 0;
        if !array_ints_impl(
            keep,
            list_nth(args, 1)?,
            vtype,
            params,
            estate,
            true,
            &mut vals,
            &mut n,
        )? {
            return Ok(false);
        }
        let slot = ile_op(410, &[0, ptr_u64(inp), ptr_u64(var)])? as i64 as c_int;
        if slot < 0 {
            return Ok(false);
        }
        // SAFETY: `out` is writable.
        unsafe {
            (*out).slot = slot;
            (*out).vals = vals;
            (*out).n = n;
        }
        inset_index_impl(keep, out)?;
        Ok(true)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_text_cost(
    root: *mut c_void,
    rel: *mut c_void,
    text: *mut c_void,
    quals: *mut c_void,
    arms: *mut c_void,
    touch: *mut f64,
) -> f64 {
    ile_pg_entry!(0.0, {
        let mut queries: *mut c_void = ptr::null_mut();
        for i in 0..super::pg_leaf::list_len(arms)? {
            queries = super::pg_leaf::list_concat(queries, super::pg_leaf::list_nth(arms, i)?)?;
        }
        let rw = ile_op_raw(204, &[ptr_u64(rel)])?;
        let tuples = f64::from_bits(rw[4]);
        let g = super::pg_leaf::pg_globals()?;
        let sel = super::pg_leaf::ile_op_f64(208, &[ptr_u64(root), ptr_u64(quals), rw[0]])?;
        let dc = super::pg_leaf::ile_op_f64(209, &[ptr_u64(text), ptr_u64(queries)])?;
        // SAFETY: `touch` is nullable or valid writable `f64`.
        Ok(unsafe {
            crate::r3_agv_ffi::text::sift_rs_agg_text_cost_calc(
                tuples,
                g.granule_rows,
                sel,
                dc,
                g.cpu_operator_cost,
                touch,
            )
        })
    })
}
