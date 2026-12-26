//! Rust port of `src/host_pg/agg_plan_unnest_cells.c`.
//!
//! Eligibility and validation for cube-cell execution over LATERAL unnest
//! element cubes (`sift_agg_elem_cells_ok*`, `vqual`, `may_raise`, etc.).

#[cfg(feature = "host-pg")]
pub mod two;
#[cfg(feature = "host-pg")]
pub mod two_bind;
#[cfg(feature = "host-pg")]
pub mod two_dead;
#[cfg(feature = "host-pg")]
pub mod two_map;
#[cfg(feature = "host-pg")]
pub mod vqual;

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg::plan::abi::unnest::{
    CSiftAggCol, CSiftAggExt, CSiftAggPgItem, CSiftAggSpec, CSiftClause, PARAM_EXEC,
    PVC_RECURSE_PLACEHOLDERS, SAGG_SRC_ELEM, SIFT_AGG_MAX_COLS, SIFT_AGG_PGX_RELID,
    SIFT_AGG_XELEM_COLS, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SIFT_STAR_MAX_PAY, SPO_NOT_NULL,
    SVD_PG_EXPR,
};
use crate::agg::plan::common::pg_call_ret;
use crate::agg::plan::unnest::host::{
    SiftUnPgReq, TAG_ALTSUBPLAN, TAG_PARAM, TAG_SUBLINK, TAG_SUBPLAN, agg_node_may_raise,
    agg_type_native, cb_finish, clause_bind, contain_volatile, exec_op, get_base_type,
    list_concat_copy, list_free, list_len, list_member_int, list_nth, load_derive_pgexpr,
    make_bool_const, mcxt_current, mutator_recurse, node_children, node_inspect, pgexpr_item,
    pgexpr_vars, pull_var_clause,
};
use crate::agg::plan::unnest::month_shift::month_invariant_derive_inner;
use crate::agg::plan::unnest::test_eval::elem_eval_cols_inner;
use crate::r3_aex_ffi::agg_tail_ffi::{
    sift_rs_un_filter_dist_only_notnull, sift_rs_un_two_key_dim_input,
};
use crate::r3_aex_ffi::unnest_cells::{
    sift_rs_un_attr_col_ok, sift_rs_un_filter_dims_f2, sift_rs_un_raw_elem_cols,
};
use crate::r3_aex_ffi::unnest_plan_ffi::sift_rs_un_cells_f2_input_ok;

/// Exported C-ABI replacement for `sift_agg_raw_elem_cols`.
///
/// # Safety
/// `spec` must be valid; `eev` may be null.
pub(crate) use crate::agg::plan::unnest::cells::vqual::{
    cells_may_raise_inner, cells_vqual_ok_inner,
};
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_raw_elem_cols(
    spec: *const CSiftAggSpec,
    eev: *const c_void,
) -> u64 {
    pg_call_ret(0, || {
        // SAFETY: `eev` is valid or null; `spec` is valid.
        unsafe {
            let init = elem_eval_cols_inner(eev)?;
            Ok(sift_rs_un_raw_elem_cols(spec, init))
        }
    })
}

pub(crate) unsafe fn col_dims(
    spec: &CSiftAggSpec,
    c: &CSiftAggCol,
    dims: &mut u64,
) -> Result<bool, SiftError> {
    if c.derive > 0 {
        // SAFETY: `c.derive - 1 < spec.nderive`.
        return unsafe { derive_dims(spec, (c.derive - 1) as usize, dims) };
    }
    if c.src != SAGG_SRC_ELEM {
        return Ok(false);
    }
    *dims |= 1u64 << (c.slot as u32);
    Ok(true)
}

pub(crate) unsafe fn derive_dims(
    spec: &CSiftAggSpec,
    k: usize,
    dims: &mut u64,
) -> Result<bool, SiftError> {
    let d = &spec.derive[k];
    if d.kind != SVD_PG_EXPR {
        for c in 0..d.ncond as usize {
            // SAFETY: valid `spec`.
            if !unsafe { col_dims(spec, &d.cond[c], dims)? } {
                return Ok(false);
            }
        }
        // SAFETY: valid `spec`.
        return unsafe { col_dims(spec, &d.src, dims) };
    }
    let mut it = CSiftAggPgItem {
        expr: ptr::null_mut(),
        restype: 0,
        nin: 0,
        col: [CSiftAggCol::zeroed(); SIFT_AGG_MAX_COLS],
    };
    pgexpr_item(spec, d, &mut it)?;
    for c in 0..it.nin as usize {
        // SAFETY: valid `spec`.
        if !unsafe { col_dims(spec, &it.col[c], dims)? } {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) unsafe fn dist_notnull_elem_inner(
    spec_ptr: *const CSiftAggSpec,
    fclause: c_int,
) -> Result<c_int, SiftError> {
    // SAFETY: `spec_ptr` is valid.
    unsafe {
        let spec = &*spec_ptr;
        if fclause <= 0 || fclause > spec.nfilters {
            return Ok(-1);
        }
        let mut cl = core::mem::MaybeUninit::<CSiftClause>::zeroed().assume_init();
        let cx = mcxt_current()?;
        if !clause_bind(cx, list_nth(spec.filter, fclause - 1)?, spec_ptr, &mut cl)?
            || cl.npred != 1
            || cl.pred[0].op != SPO_NOT_NULL
        {
            return Ok(-1);
        }
        let col = &spec.fcol[cl.pred[0].vec as usize];
        if col.src != SAGG_SRC_ELEM
            || col.derive > 0
            || col.slot < 0
            || col.slot >= SIFT_AGG_XELEM_COLS as c_int
        {
            return Ok(-1);
        }
        Ok(col.slot)
    }
}

/// Exported C-ABI replacement for `sift_agg_dist_notnull_elem`.
///
/// # Safety
/// `spec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_dist_notnull_elem(
    spec: *const CSiftAggSpec,
    fclause: c_int,
) -> c_int {
    pg_call_ret(-1, || {
        // SAFETY: `spec` is valid.
        unsafe { dist_notnull_elem_inner(spec, fclause) }
    })
}

unsafe fn filter_dist_only_notnull(spec: *const CSiftAggSpec, f: c_int) -> Result<bool, SiftError> {
    // SAFETY: `spec` is valid.
    unsafe {
        Ok(dist_notnull_elem_inner(spec, f + 1)? >= 0
            && sift_rs_un_filter_dist_only_notnull(spec, f + 1))
    }
}

pub(crate) unsafe fn filter_cols(
    spec_ptr: *const CSiftAggSpec,
    skip_dist_nn: bool,
) -> Result<u64, SiftError> {
    // SAFETY: `spec_ptr` is valid.
    unsafe {
        let spec = &*spec_ptr;
        let mut cols = 0u64;
        let cx = mcxt_current()?;
        for f in 0..spec.nfilters {
            let mut cl = core::mem::MaybeUninit::<CSiftClause>::zeroed().assume_init();
            let bound = clause_bind(cx, list_nth(spec.filter, f)?, spec_ptr, &mut cl)?;
            if skip_dist_nn && filter_dist_only_notnull(spec_ptr, f)? {
                continue;
            }
            if !bound {
                return Err(SiftError::Invariant {
                    msg: format!(
                        "the FILTER clause {} of the aggregate scan of relation {} is not compiled",
                        f, spec.relid
                    ),
                });
            }
            for p in 0..cl.npred as usize {
                cols |= 1u64 << (cl.pred[p].vec as u32);
            }
        }
        Ok(cols)
    }
}

pub(crate) unsafe fn filter_dims_f2(
    x_ptr: *const CSiftAggExt,
    ldim_out: &mut c_int,
    kdim_out: &mut c_int,
) -> Result<bool, SiftError> {
    // SAFETY: `x_ptr` is valid.
    unsafe {
        let x = &*x_ptr;
        let mut fb = [0u32; SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
        let mut kb = [0u32; SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
        for d in 0..x.ndims as usize {
            for k in 0..(x.dim[d].nkeys as usize).min(SIFT_STAR_MAX_KEYS) {
                fb[d * SIFT_STAR_MAX_KEYS + k] = get_base_type(x.dim[d].ftype[k])?;
                kb[d * SIFT_STAR_MAX_KEYS + k] = get_base_type(x.dim[d].ktype[k])?;
            }
        }
        Ok(sift_rs_un_filter_dims_f2(
            x_ptr,
            fb.as_ptr(),
            kb.as_ptr(),
            ldim_out,
            kdim_out,
        ))
    }
}

fn safe_subplan_walk(
    n: *const c_void,
    own_params: *mut c_void,
    bad: &mut bool,
) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    let ni = node_inspect(n)?;
    if ni.tag == TAG_ALTSUBPLAN || ni.tag == TAG_SUBLINK {
        *bad = true;
        return Ok(true);
    }
    if ni.tag == TAG_SUBPLAN {
        if ni.i32s[0] != crate::agg::plan::abi::unnest::ANY_SUBLINK
            || ni.i32s[1] == 0
            || ni.ptrs[0].is_null()
            || !ni.ptrs[1].is_null()
            || !ni.ptrs[2].is_null()
            || !ni.ptrs[3].is_null()
            || agg_node_may_raise(ni.ptrs[0])?
        {
            *bad = true;
            return Ok(true);
        }
        let next_params = list_concat_copy(own_params, ni.ptrs[4])?;
        let r = safe_subplan_walk(ni.ptrs[0], next_params, bad);
        let _ = list_free(next_params);
        r?;
        return Ok(*bad);
    }
    if ni.tag == TAG_PARAM {
        if ni.i32s[0] != crate::agg::plan::abi::unnest::PARAM_EXTERN
            && !(ni.i32s[0] == PARAM_EXEC && list_member_int(own_params, ni.i32s[1])?)
        {
            *bad = true;
            return Ok(true);
        }
        return Ok(false);
    }
    let kids = node_children(n)?;
    for i in 0..list_len(kids)? {
        if safe_subplan_walk(list_nth(kids, i)?, own_params, bad)? {
            return Ok(true);
        }
    }
    Ok(false)
}

unsafe extern "C" fn strip_subplans_cb(
    n: *mut c_void,
    _ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let res = (|| -> Result<*mut c_void, SiftError> {
        if n.is_null() {
            return Ok(ptr::null_mut());
        }
        if node_inspect(n)?.tag == TAG_SUBPLAN {
            return make_bool_const(true, false);
        }
        mutator_recurse(n, strip_subplans_cb as *mut c_void, ptr::null_mut())
    })();
    // SAFETY: `st` and `err` are valid C callback error slots.
    unsafe { cb_finish(res, n, st, err) }
}

pub(crate) fn cells_pgexpr_ok_inner(e: *const c_void) -> Result<bool, SiftError> {
    if e.is_null() || contain_volatile(e)? {
        return Ok(false);
    }
    let mut er = SiftUnPgReq::default();
    er.i32s[0] = 7;
    er.p[0] = e.cast_mut();
    if exec_op(5, er)?.u64s[0] == 0 {
        return Ok(!agg_node_may_raise(e)?);
    }
    let mut bad = false;
    let _ = safe_subplan_walk(e, ptr::null_mut(), &mut bad)?;
    if bad {
        return Ok(false);
    }
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `strip_subplans_cb` uses `SIFT_HOST_TRY` leaves.
    let stripped = unsafe { strip_subplans_cb(e.cast_mut(), ptr::null_mut(), &mut st, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(crate::guard::err_from_buf(st, &eb));
    }
    Ok(!agg_node_may_raise(stripped)?)
}

/// Exported C-ABI replacement for `sift_agg_cells_pgexpr_ok`.
///
/// # Safety
/// `e` must be a valid PG `Node` or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_cells_pgexpr_ok(e: *const c_void) -> bool {
    pg_call_ret(false, || cells_pgexpr_ok_inner(e))
}

pub(crate) unsafe fn attr_key_ok(k: *const CSiftAggCol) -> Result<bool, SiftError> {
    // SAFETY: `k` is valid.
    unsafe {
        Ok(sift_rs_un_attr_col_ok(
            k,
            agg_type_native((*k).typid)?,
            false,
        ))
    }
}

pub(crate) unsafe fn cells_attr_input_ok_inner(k: *const CSiftAggCol) -> Result<bool, SiftError> {
    // SAFETY: `k` is valid.
    unsafe {
        Ok(sift_rs_un_attr_col_ok(
            k,
            agg_type_native((*k).typid)?,
            true,
        ))
    }
}

/// Exported C-ABI replacement for `sift_agg_cells_attr_input_ok`.
///
/// # Safety
/// `k` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_cells_attr_input_ok(k: *const CSiftAggCol) -> bool {
    pg_call_ret(false, || {
        // SAFETY: `k` is valid.
        unsafe { cells_attr_input_ok_inner(k) }
    })
}

unsafe fn two_key_input(
    col: *const CSiftAggCol,
    lookup_dims: u32,
    key_lookup_dims: *mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: `col` is valid.
    unsafe {
        Ok(
            sift_rs_un_two_key_dim_input(col, lookup_dims, key_lookup_dims)
                || cells_attr_input_ok_inner(col)?,
        )
    }
}

pub(crate) unsafe fn cells_jexpr_inputs_ok_inner(
    spec_ptr: *const CSiftAggSpec,
    je: *const c_void,
    lookup_dims: u32,
    key_lookup_dims: *mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: `spec_ptr` is valid.
    unsafe {
        let x = (*spec_ptr).ext;
        if x.is_null() || !cells_pgexpr_ok_inner(je)? {
            return Ok(false);
        }
        let vars = pull_var_clause(je, PVC_RECURSE_PLACEHOLDERS)?;
        if vars.is_null() {
            return Ok(false);
        }
        let mut ok = true;
        for i in 0..list_len(vars)? {
            let vn = node_inspect(list_nth(vars, i)?)?;
            if vn.i32s[0] as u32 != SIFT_AGG_PGX_RELID
                || vn.i32s[2] != 0
                || vn.i32s[1] < 1
                || vn.i32s[1] > (*x).nrcol
            {
                ok = false;
                break;
            }
            let rc = &(*x).rcol[(vn.i32s[1] - 1) as usize];
            if !two_key_input(rc, lookup_dims, key_lookup_dims)? {
                ok = false;
                break;
            }
        }
        list_free(vars)?;
        Ok(ok)
    }
}

unsafe fn derive_pgexpr_inputs_ok(
    spec_ptr: *const CSiftAggSpec,
    k: c_int,
    mut check: impl FnMut(&CSiftAggCol) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    // SAFETY: `spec_ptr` is valid per caller contract.
    let Some(it) = (unsafe { load_derive_pgexpr(spec_ptr, k, false)? }) else {
        return Ok(false);
    };
    // SAFETY: `spec_ptr` is valid per caller contract.
    if it.nin == 0
        || (unsafe { !month_invariant_derive_inner(spec_ptr, k)? }
            && !cells_pgexpr_ok_inner(it.expr)?)
    {
        return Ok(false);
    }
    for c in 0..it.nin as usize {
        if !check(&it.col[c])? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) unsafe fn cells_derive_inputs_ok_inner(
    spec_ptr: *const CSiftAggSpec,
    k: c_int,
    lookup_dims: u32,
    key_lookup_dims: *mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: `spec_ptr` is valid.
    unsafe {
        derive_pgexpr_inputs_ok(spec_ptr, k, |col| {
            two_key_input(col, lookup_dims, key_lookup_dims)
        })
    }
}

unsafe fn f2_input_ok(
    rc: *const CSiftAggCol,
    ldim: c_int,
    kdim: c_int,
    dims: &mut u64,
) -> Result<bool, SiftError> {
    // SAFETY: `rc` is valid.
    unsafe {
        Ok(sift_rs_un_cells_f2_input_ok(
            rc,
            ldim,
            kdim,
            get_base_type((*rc).typid)?,
            SIFT_STAR_MAX_PAY as c_int,
            cells_attr_input_ok_inner(rc)?,
            dims,
        ))
    }
}

pub(crate) unsafe fn rcol_expr_f2_ok(
    spec_ptr: *const CSiftAggSpec,
    e: *const c_void,
    ldim: c_int,
    kdim: c_int,
    dims: &mut u64,
    allow_empty_vars: bool,
) -> Result<bool, SiftError> {
    // SAFETY: `spec_ptr` is valid.
    unsafe {
        let x = (*spec_ptr).ext;
        if x.is_null() || e.is_null() || !cells_pgexpr_ok_inner(e)? {
            return Ok(false);
        }
        let (vok, vars) = pgexpr_vars(e, SIFT_AGG_PGX_RELID, 0)?;
        if !vok || (!allow_empty_vars && vars.is_null()) {
            list_free(vars)?;
            return Ok(false);
        }
        let mut ok = true;
        for i in 0..list_len(vars)? {
            let vn = node_inspect(list_nth(vars, i)?)?;
            if vn.i32s[0] as u32 != SIFT_AGG_PGX_RELID
                || vn.i32s[2] != 0
                || vn.i32s[1] < 1
                || vn.i32s[1] > (*x).nrcol
                || !f2_input_ok(&(*x).rcol[(vn.i32s[1] - 1) as usize], ldim, kdim, dims)?
            {
                ok = false;
                break;
            }
        }
        list_free(vars)?;
        Ok(ok)
    }
}

pub(crate) unsafe fn derive_f2_ok(
    spec_ptr: *const CSiftAggSpec,
    k: c_int,
    ldim: c_int,
    kdim: c_int,
    dims: &mut u64,
) -> Result<bool, SiftError> {
    // SAFETY: `spec_ptr` is valid.
    unsafe { derive_pgexpr_inputs_ok(spec_ptr, k, |col| f2_input_ok(col, ldim, kdim, dims)) }
}
