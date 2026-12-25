//! Complete Rust migration of `src/col/f2/agg/scope/pg_dim_fetch.c` and the
//! aggregate/cube helpers of `src/col/f2/agg/scope/pg_dim_fetch_ext.c`:
//! dim join preparation, active FK collection, `acc_datum`/`agg_datum`,
//! `col_check`, `window_month_cube`, and `read_cube`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{
    SAGG_AVG, SAGG_C_F64, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN,
    SAGG_SUM,
};
use sift_abi::pg::{BOOLOID, FLOAT4OID, INT8OID, NUMERICOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::sort_dedup_i64;
use sift_f2_agg::scope::exec_ext::month_is_whole;
use sift_f2_agg::scope::r3_exec::{SIFT_SCOPE_DIM_DICT_NULL, SIFT_SCOPE_DIM_NULL, SIFT_SDIM_DICT};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{
    SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_NO_MONTH, SIFT_SLA_BINS, SIFT_SLA_FLOAT, SIFT_SLA_SKIP,
    scope_month_end, scope_month_first, scope_month_of,
};

use crate::agg_plan_ffi::scope_abi::CScopeSpec;
use crate::agg1_exec_ffi::abi::CSiftAggCall;
use crate::agg1_exec_ffi::agg_class_of_oid;
use crate::f2_storage::cube::{SiftScopeCubeAccC, SiftScopeDimC};
use crate::f2a_cube_ffi::abi::SiftScopeL2RootC;
use crate::f2b_scope_ffi::delta_serve::CSiftScopeQueryNeeds;
use crate::f2f_scope_unnest_ffi::scope_ext::sift_f2_scope_select_dim;
use crate::r3_f2su_ffi::{
    Datum, Oid, ScopeAggAccC, check_interrupts, ci128_to_i128, scope_rec_size,
};

use super::abi::{
    CSiftScopeDerivedDim, CSiftScopeDimExec, CSiftScopeDimExt, CSiftScopeDimGroupExec,
    CSiftScopeFilterExec, CSiftScopeJoinExt, CSiftScopeJoinKeys, SCOPE_FCLAUSE_DIM_EQ_INT,
    SCOPE_FCLAUSE_DIM_EQ_STR, SCOPE_FCLAUSE_DIM_TAG_MASK, SCOPE_FCLAUSE_DIST_NOTNULL, SDFLT_EQ_STR,
    SIFT_SCOPE_DIM_EXT_MAX_KEYS, SIFT_SCOPE_DIM_JOIN_MAX_KEYS, flat_need,
};
use super::core_bridge::{dim_sets_prepare, sort_dedup_key_idx};
use super::pg_leaf::{
    child_next, child_rescan, css_meta, datum_copy, f2s_pg_datum_op, f2s_pg_derived_init,
    f2s_pg_plan_op, init_and_eval_expr, list_int_pair, list_len, list_nth, list_str, pg_alloc,
    scope_dict_find, scope_dict_text, scope_key_cube, scope_view, scope_window_cube,
    scube_distinct, scube_flatten_leaves, scube_free, scube_merge, slot_col, type_ops,
};
use super::time_member::dist_check;

#[inline]
const fn c_fmix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

// ---- 1. Extended dim join preparation & active FK collection ----

pub fn dim_ext_needed(sp: &CScopeSpec) -> bool {
    if sp.nlookups > 0 {
        return true;
    }
    if !sp.has_dim_usage {
        return false;
    }
    if sp.map_each || sp.ndim_joins > 0 || sp.ngroup_dims > 1 || sp.nkey_rel_groups > 0 {
        return true;
    }
    for s in 0..(sp.ngroup_dims.max(0) as usize) {
        if unsafe { (*sp.dim_groups.add(s)).join } == -2 {
            return true;
        }
    }
    for j in 0..(sp.naggs.max(0) as usize) {
        let a = unsafe { &*sp.agg.add(j) };
        if a.kind == SAGG_MIN
            || a.kind == SAGG_MAX
            || (a.fclause & SCOPE_FCLAUSE_DIM_TAG_MASK) != 0
            || (1..=63).contains(&a.fclause)
            || (a.kind != SAGG_COUNT_STAR
                && (a.arg.typid == NUMERICOID
                    || a.restype == NUMERICOID
                    || agg_class_of_oid(a.restype) == SAGG_C_F64))
        {
            return true;
        }
    }
    false
}

unsafe fn prepare_one_dim_join(
    dps: *mut c_void,
    sp: &CScopeSpec,
    keys_out: &mut *mut i64,
    nkeys_out: &mut i32,
    ext: Option<&mut CSiftScopeDimExt>,
    join_idx: usize,
    retry_active: bool,
    err: *mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    let is_ext = ext.is_some();
    let max_keys = if is_ext {
        SIFT_SCOPE_DIM_EXT_MAX_KEYS
    } else {
        SIFT_SCOPE_DIM_JOIN_MAX_KEYS
    };
    let dj = unsafe { &*sp.dim_joins.add(join_idx) };
    let n_flt = if is_ext {
        dj.nfilters.max(0) as usize
    } else {
        0
    };
    let n_out = if is_ext { dj.nout.max(0) as usize } else { 0 };
    let mut out_len = vec![0i16; n_out];
    let mut out_byval = vec![false; n_out];

    if is_ext {
        let mut natts_oid = 0u32;
        let st = unsafe {
            f2s_pg_plan_op(
                2,
                dps,
                if n_out > 0 {
                    out_len.as_mut_ptr().cast()
                } else {
                    ptr::null_mut()
                },
                if n_out > 0 {
                    out_byval.as_mut_ptr().cast()
                } else {
                    ptr::null_mut()
                },
                1,
                n_out as i32,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut natts_oid,
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            )
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if (natts_oid as usize) < 1 + n_out + n_flt {
            return Ok(0);
        }
        if retry_active {
            unsafe { child_rescan(dps, err)? };
        }
    }

    let mut keys: Vec<i64> = Vec::new();
    let mut vals: Vec<Datum> = Vec::new();
    let mut nulls: Vec<bool> = Vec::new();
    let mut row_match: Vec<Vec<bool>> = (0..n_flt).map(|_| Vec::new()).collect();
    let active_fks: &[i64] = match ext.as_ref() {
        Some(ex) if retry_active => {
            let je = unsafe { &*ex.joins.add(join_idx) };
            unsafe { crate::guard::opt_slice(je.active_fks, je.n_active_fks.max(0) as usize) }
        }
        _ => &[],
    };

    loop {
        check_interrupts(err)?;
        let sl = unsafe { child_next(dps, err)? };
        if sl.is_null() {
            break;
        }
        let (d, isnull, typid, _, _) = unsafe { slot_col(sl, 1, err)? };
        if isnull {
            continue;
        }
        let mut v = 0i64;
        if !unsafe { crate::flip7_core_root::col_types::sift_col_int_datum(typid, d, &mut v) } {
            return Ok(0);
        }
        if is_ext && retry_active && active_fks.binary_search(&v).is_err() {
            continue;
        }
        if keys.len() >= max_keys {
            return Ok(if is_ext && !retry_active { -1 } else { 0 });
        }
        keys.push(v);
        for c in 0..n_out {
            let (od, onull, _, _, _) = unsafe { slot_col(sl, (2 + c) as i32, err)? };
            nulls.push(onull);
            vals.push(if onull {
                0
            } else {
                unsafe { datum_copy(od, out_byval[c], out_len[c], err)?.0 }
            });
        }
        for s in 0..n_flt {
            let (fd, fnull, _, _, _) = unsafe { slot_col(sl, (2 + n_out + s) as i32, err)? };
            row_match[s].push(!fnull && fd != 0);
        }
    }

    let n = keys.len();
    let Some(ex) = ext else {
        let u = sort_dedup_i64(&mut keys);
        let out = unsafe { pg_alloc(u.max(1) * size_of::<i64>(), false, err)? }.cast::<i64>();
        if u > 0 {
            unsafe { ptr::copy_nonoverlapping(keys.as_ptr(), out, u) };
        }
        *keys_out = out;
        *nkeys_out = u as i32;
        return Ok(1);
    };

    let (sorted_keys, ord) = sort_dedup_key_idx(&keys);
    if sorted_keys.len() != n {
        return Ok(0);
    }
    let je = unsafe { &mut *ex.joins.add(join_idx) };
    if n_out > 0 {
        let cap = (n.max(1) * 2).next_power_of_two().max(16);
        let mask = (cap - 1) as u32;
        je.n_out = n_out as i32;
        je.pk_mask = mask;
        je.pk_keys = unsafe { pg_alloc(cap * size_of::<i64>(), false, err)? }.cast();
        je.pk_used = unsafe { pg_alloc(cap, true, err)? };
        je.pk_vals = unsafe { pg_alloc(cap * n_out * size_of::<Datum>(), true, err)? }.cast();
        je.pk_nulls = unsafe { pg_alloc(cap * n_out * size_of::<bool>(), true, err)? }.cast();
        for i in 0..n {
            let mut h = (c_fmix64(keys[i] as u64) as u32) & mask;
            while unsafe {
                *je.pk_used.add(h as usize) != 0 && *je.pk_keys.add(h as usize) != keys[i]
            } {
                h = (h + 1) & mask;
            }
            unsafe {
                *je.pk_used.add(h as usize) = 1;
                *je.pk_keys.add(h as usize) = keys[i];
                for c in 0..n_out {
                    *je.pk_vals.add((h as usize) * n_out + c) = vals[i * n_out + c];
                    *je.pk_nulls.add((h as usize) * n_out + c) = nulls[i * n_out + c];
                }
            }
        }
    }
    if n_flt > 0 {
        let fkeys =
            unsafe { pg_alloc(n_flt * size_of::<*mut i64>(), false, err)? }.cast::<*mut i64>();
        let fn_arr = unsafe { pg_alloc(n_flt * size_of::<i32>(), true, err)? }.cast::<i32>();
        for s in 0..n_flt {
            let mut fk = Vec::new();
            for (i, &orig) in ord.iter().enumerate() {
                if row_match[s][orig as usize] {
                    fk.push(sorted_keys[i]);
                }
            }
            let buf =
                unsafe { pg_alloc(fk.len().max(1) * size_of::<i64>(), false, err)? }.cast::<i64>();
            if !fk.is_empty() {
                unsafe { ptr::copy_nonoverlapping(fk.as_ptr(), buf, fk.len()) };
            }
            unsafe {
                *fkeys.add(s) = buf;
                *fn_arr.add(s) = fk.len() as i32;
            }
        }
        je.filter_keys = fkeys;
        je.filter_nkeys = fn_arr;
    }
    let sk_buf = unsafe { pg_alloc(n.max(1) * size_of::<i64>(), false, err)? }.cast::<i64>();
    if n > 0 {
        unsafe { ptr::copy_nonoverlapping(sorted_keys.as_ptr(), sk_buf, n) };
    }
    *keys_out = sk_buf;
    *nkeys_out = n as i32;
    Ok(1)
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn dim_prepare_common(
    css: *mut c_void,
    sp: &CScopeSpec,
    sc: *mut c_void,
    dx: &mut CSiftScopeDimExec,
    mut ext: Option<&mut CSiftScopeDimExt>,
    retry_active: bool,
    open_cx: *mut c_void,
    derived_cache: &mut Option<*mut CSiftScopeDerivedDim>,
    err: *mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    let cm = unsafe { css_meta(css) };
    let layout = unsafe { super::abi::scope_input_layout(sp, cm.nps, cm.nexprs) };
    let ndj = sp.ndim_joins.max(0) as usize;
    let ndf = sp.ndim_filters.max(0) as usize;
    let ngd = sp.ngroup_dims.max(0) as usize;
    if !retry_active {
        dx.joins =
            unsafe { pg_alloc(ndj.max(1) * size_of::<CSiftScopeJoinKeys>(), true, err)? }.cast();
        dx.filters =
            unsafe { pg_alloc(ndf.max(1) * size_of::<CSiftScopeFilterExec>(), true, err)? }.cast();
        if let Some(ex) = ext.as_deref_mut() {
            ex.joins =
                unsafe { pg_alloc(ndj.max(1) * size_of::<CSiftScopeJoinExt>(), true, err)? }.cast();
            ex.groups =
                unsafe { pg_alloc(ngd.max(1) * size_of::<CSiftScopeDimGroupExec>(), true, err)? }
                    .cast();
            ex.use_ext = true;
        }
    }
    for k in 0..ndj {
        let dps = unsafe { list_nth(cm.ps_list, layout.ps_dim_joins.0 + k as i32) };
        let jk = unsafe { &mut *dx.joins.add(k) };
        let rc = unsafe {
            prepare_one_dim_join(
                dps,
                sp,
                &mut jk.keys,
                &mut jk.nkeys,
                ext.as_deref_mut(),
                k,
                retry_active,
                err,
            )?
        };
        if rc <= 0 {
            return Ok(rc);
        }
    }
    if let Some(ex) = ext.as_deref_mut() {
        for s in 0..ngd {
            let dg = unsafe { &*sp.dim_groups.add(s) };
            let (eq, hash, len, byval, ok) = unsafe { type_ops(dg.r#type, err)? };
            if !ok {
                return Ok(0);
            }
            let g = unsafe { &mut *ex.groups.add(s) };
            g.coll = dg.coll;
            g.typlen = len;
            g.typbyval = byval;
            g.eq = eq;
            g.hash = hash;
        }
    }
    let sv = unsafe { scope_view(sc) };
    for f in 0..ndf {
        let flt = unsafe { &*sp.dim_filters.add(f) };
        if flt.op == SDFLT_EQ_STR {
            let (s_p, s_len) = unsafe { list_str(sp.dim_strs, flt.str_idx) };
            let code = unsafe { scope_dict_find(sv.meta, s_p, s_len, err)? };
            let fe = unsafe { &mut *dx.filters.add(f) };
            fe.str_code = if code >= 0 { code } else { -1 };
            fe.str_missing = code < 0;
        }
    }
    unsafe { dim_sets_prepare(css, sp, sc, dx, err)? };
    if let Some(ex) = ext.as_deref_mut() {
        let mut expr_at = layout.expr_dim_nulls.0;
        for s in 0..ngd {
            let jk = unsafe { (*sp.dim_groups.add(s)).join };
            if jk < 0 || !unsafe { (*sp.dim_joins.add(jk as usize)).left } {
                continue;
            }
            let g = unsafe { &mut *ex.groups.add(s) };
            let ne = unsafe { list_nth(cm.expr_list, expr_at) };
            expr_at += 1;
            let (val, isnull, _) = unsafe { init_and_eval_expr(cm.ps, ne, cm.ec, err)? };
            g.null_isnull = isnull;
            g.null_val = if isnull {
                0
            } else {
                unsafe { datum_copy(val, g.typbyval, g.typlen, err)?.0 }
            };
        }
        for k in 0..ndj {
            let dj = unsafe { &*sp.dim_joins.add(k) };
            if dj.left && dj.nfilters > 0 {
                unsafe {
                    (*ex.joins.add(k)).filter_nulls =
                        pg_alloc(dj.nfilters as usize * size_of::<bool>(), true, err)?.cast();
                }
            }
        }
        let na = sp.naggs.max(1) as usize;
        ex.fclause_code = unsafe { pg_alloc(na * size_of::<i64>(), true, err)? }.cast();
        ex.fclause_missing = unsafe { pg_alloc(na * size_of::<bool>(), true, err)? }.cast();
        for j in 0..(sp.naggs.max(0) as usize) {
            let fc = unsafe { (*sp.agg.add(j)).fclause };
            let tag = fc & SCOPE_FCLAUSE_DIM_TAG_MASK;
            let idx = (fc >> 16) & 0x7FFF;
            if tag == SCOPE_FCLAUSE_DIM_EQ_STR {
                let (s_p, s_len) = unsafe { list_str(sp.dim_strs, idx) };
                let code = unsafe { scope_dict_find(sv.meta, s_p, s_len, err)? };
                unsafe {
                    *ex.fclause_code.add(j) = if code >= 0 { code } else { -1 };
                    *ex.fclause_missing.add(j) = code < 0;
                }
            } else if tag == SCOPE_FCLAUSE_DIM_EQ_INT {
                let (s_p, s_len) = unsafe { list_str(sp.dim_strs, idx) };
                let bytes = unsafe { crate::guard::opt_slice(s_p.cast::<u8>(), s_len as usize) };
                let v = core::str::from_utf8(bytes)
                    .ok()
                    .and_then(|s| s.trim().parse::<i64>().ok())
                    .unwrap_or(0);
                unsafe { *ex.fclause_code.add(j) = v };
            }
        }
        let mut flt_at = layout.expr_dim_flt_nulls.0;
        let njfr = unsafe { list_len(sp.join_filter_refs) };
        for r in 0..njfr {
            let (jk, sl) = unsafe { list_int_pair(sp.join_filter_refs, r) };
            let nulls = unsafe { (*ex.joins.add(jk as usize)).filter_nulls };
            if !nulls.is_null() {
                let ne = unsafe { list_nth(cm.expr_list, flt_at) };
                flt_at += 1;
                let (fd, fn_null, _) = unsafe { init_and_eval_expr(cm.ps, ne, cm.ec, err)? };
                unsafe { *nulls.add(sl as usize) = !fn_null && fd != 0 };
            }
        }
        let has_derived = (0..ngd).any(|s| unsafe { (*sp.dim_groups.add(s)).join } == -2);
        if has_derived {
            if let Some(cached) = *derived_cache {
                for s in 0..ngd {
                    if unsafe { (*sp.dim_groups.add(s)).join } == -2
                        && unsafe { (*cached.add(s)).state.is_null() }
                    {
                        return Ok(0);
                    }
                }
                ex.derived = cached;
            } else {
                let old = unsafe { super::core_bridge::switch_cx(open_cx) };
                let arr_res =
                    unsafe { pg_alloc(ngd.max(1) * size_of::<CSiftScopeDerivedDim>(), true, err) };
                let arr = match arr_res {
                    Ok(p) => p.cast::<CSiftScopeDerivedDim>(),
                    Err(st) => {
                        unsafe { super::core_bridge::switch_cx(old) };
                        return Err(st);
                    }
                };
                let mut ok = true;
                let nds = unsafe { list_len(sp.dim_strs) };
                for s in 0..ngd {
                    let dg = unsafe { &*sp.dim_groups.add(s) };
                    if dg.join != -2 {
                        continue;
                    }
                    if dg.attr < 0 || dg.attr >= nds {
                        ok = false;
                        break;
                    }
                    let de = unsafe { list_nth(sp.dim_strs, dg.attr) };
                    let mut one_ok = false;
                    let st = unsafe { f2s_pg_derived_init(css, de, arr.add(s), &mut one_ok, err) };
                    if st != SiftStatus::Ok {
                        unsafe { super::core_bridge::switch_cx(old) };
                        return Err(st);
                    }
                    if !one_ok {
                        ok = false;
                        break;
                    }
                }
                unsafe { super::core_bridge::switch_cx(old) };
                *derived_cache = Some(arr);
                ex.derived = arr;
                if !ok {
                    return Ok(0);
                }
            }
        }
    }
    Ok(1)
}

pub unsafe fn collect_active_fks(
    sp: &CScopeSpec,
    cubes: &[SiftScopeCubeAccC],
    ext: &mut CSiftScopeDimExt,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    for k in 0..(sp.ndim_joins.max(0) as usize) {
        let dim = unsafe { (*sp.dim_joins.add(k)).dim };
        if (sp.dim_mask & (1u32 << (dim as u32))) == 0 {
            continue;
        }
        let mut fks = Vec::new();
        for cube in cubes {
            check_interrupts(err)?;
            if cube.row_count == 0 {
                continue;
            }
            let mut sd: *const SiftScopeDimC = ptr::null();
            let mut nk = 0u32;
            let mut dim_slot = [-1i32; SIFT_SCOPE_DIMS_CAP];
            let mut slot = -1i32;
            if sp.use_rollup >= 0 {
                if !unsafe {
                    sift_f2_scope_select_dim(
                        cube,
                        sp.use_rollup,
                        0,
                        &mut sd,
                        &mut nk,
                        ptr::null_mut(),
                        dim_slot.as_mut_ptr(),
                    )
                } {
                    return Ok(false);
                }
                slot = dim_slot[dim as usize];
            }
            if slot < 0 {
                if !unsafe {
                    sift_f2_scope_select_dim(
                        cube,
                        -1,
                        1u32 << (dim as u32),
                        &mut sd,
                        &mut nk,
                        ptr::null_mut(),
                        dim_slot.as_mut_ptr(),
                    )
                } {
                    return Ok(false);
                }
                slot = dim_slot[dim as usize];
            }
            if slot < 0 {
                return Ok(false);
            }
            let sdr = unsafe { &*sd };
            let rsz = scope_rec_size(&cube.shape, nk);
            for i in 0..(sdr.ngroups as usize) {
                check_interrupts(err)?;
                let rec = unsafe { sdr.groups.cast::<u8>().add(i * rsz) };
                let cnt = unsafe { *rec.add((nk as usize) * size_of::<i64>()).cast::<u64>() };
                let kval = unsafe { *rec.cast::<i64>().add(slot as usize) };
                if cnt == 0 || kval == SIFT_SCOPE_DIM_NULL {
                    continue;
                }
                if fks.len() >= SIFT_SCOPE_DIM_EXT_MAX_KEYS {
                    return Ok(false);
                }
                fks.push(kval);
            }
        }
        let u = sort_dedup_i64(&mut fks);
        let buf = unsafe { pg_alloc(u.max(1) * size_of::<i64>(), false, err)? }.cast::<i64>();
        if u > 0 {
            unsafe { ptr::copy_nonoverlapping(fks.as_ptr(), buf, u) };
        }
        let je = unsafe { &mut *ext.joins.add(k) };
        je.active_fks = buf;
        je.n_active_fks = u as i32;
    }
    Ok(true)
}

// ---- 2. Shared datum formatting (`acc_datum`, `agg_datum`, `dim_input_datum`) ----

#[inline]
unsafe fn num_op(
    op: i32,
    fval: f64,
    lo: u64,
    hi: i64,
    i0: i32,
    k0: i64,
    err: *mut SiftErrBuf,
) -> Result<Datum, SiftStatus> {
    let mut out = 0usize;
    let st = unsafe { f2s_pg_datum_op(op, fval, lo, hi, i0, 0, k0, ptr::null(), &mut out, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(out)
    }
}

#[inline]
unsafe fn f8_to_datum(restype: Oid, v: f64, err: *mut SiftErrBuf) -> Result<Datum, SiftStatus> {
    if restype == FLOAT4OID {
        unsafe { num_op(0, v, 0, 0, 0, 0, err) }
    } else {
        Ok(v.to_bits() as Datum)
    }
}

/// Formats a `ScopeAggAccC` into a PG `Datum` (replaces `sift_scope_acc_datum`).
pub unsafe fn scope_acc_datum(
    a: &CSiftAggCall,
    acc: &ScopeAggAccC,
    stored_float: bool,
    has_rows: bool,
    err: *mut SiftErrBuf,
) -> Result<(Datum, bool), SiftStatus> {
    if !has_rows && a.kind == SAGG_SUM && (1..=63).contains(&a.fclause) {
        return Ok((0, true));
    }
    if a.kind == SAGG_COUNT_STAR
        || a.kind == SAGG_COUNT
        || a.kind == SAGG_COUNT_DISTINCT
        || (1..=63).contains(&a.fclause)
    {
        return Ok((acc.cnt as Datum, false));
    }
    if acc.cnt == 0 {
        return Ok((0, true));
    }
    if a.kind == SAGG_MIN || a.kind == SAGG_MAX {
        let bits = if a.kind == SAGG_MIN {
            acc.min_bits
        } else {
            acc.max_bits
        };
        if stored_float {
            let v = f64::from_bits(bits as u64);
            let d = if a.restype == NUMERICOID {
                unsafe { num_op(2, v, 0, 0, 0, 0, err)? }
            } else {
                unsafe { f8_to_datum(a.restype, v, err)? }
            };
            return Ok((d, false));
        }
        if agg_class_of_oid(a.restype) == SAGG_C_F64 {
            let div = if a.arg.scale > 0 {
                10.0_f64.powi(a.arg.scale)
            } else {
                1.0
            };
            return Ok((
                unsafe { f8_to_datum(a.restype, (bits as f64) / div, err)? },
                false,
            ));
        }
        if a.arg.typid == NUMERICOID {
            let hi = if bits < 0 { -1 } else { 0 };
            return Ok((
                unsafe { num_op(4, 0.0, bits as u64, hi, a.arg.scale, 0, err)? },
                false,
            ));
        }
        return Ok((super::core_bridge::int_key_datum(a.arg.typid, bits), false));
    }
    if stored_float {
        if a.restype == NUMERICOID {
            let op = if a.kind == SAGG_SUM { 2 } else { 3 };
            return Ok((
                unsafe { num_op(op, acc.sum_f, 0, 0, 0, acc.cnt as i64, err)? },
                false,
            ));
        }
        let v = if a.kind == SAGG_AVG {
            acc.sum_f / (acc.cnt as f64)
        } else {
            acc.sum_f
        };
        return Ok((unsafe { f8_to_datum(a.restype, v, err)? }, false));
    }
    let sum128 = ci128_to_i128(acc.sum);
    if agg_class_of_oid(a.restype) == SAGG_C_F64 {
        let div = if a.arg.scale > 0 {
            10.0_f64.powi(a.arg.scale)
        } else {
            1.0
        };
        let mut v = (sum128 as f64) / div;
        if a.kind == SAGG_AVG {
            v /= acc.cnt as f64;
        }
        return Ok((unsafe { f8_to_datum(a.restype, v, err)? }, false));
    }
    let lo = sum128 as u64;
    let hi = (sum128 >> 64) as i64;
    if a.kind == SAGG_SUM {
        if a.restype == INT8OID && (sum128 > i128::from(i64::MAX) || sum128 < i128::from(i64::MIN))
        {
            let _ = unsafe { num_op(6, 0.0, 0, 0, 0, 0, err)? };
        }
        let d = if a.restype == INT8OID {
            (sum128 as i64) as Datum
        } else {
            unsafe { num_op(4, 0.0, lo, hi, a.arg.scale, 0, err)? }
        };
        return Ok((d, false));
    }
    Ok((
        unsafe { num_op(5, 0.0, lo, hi, a.arg.scale, acc.cnt as i64, err)? },
        false,
    ))
}

/// Formats one aggregate datum directly from a `SiftScopeCubeAccC` (`sift_f2_scope_agg_datum`).
pub unsafe fn scope_agg_datum(
    a: &CSiftAggCall,
    c: &SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<(Datum, bool), SiftStatus> {
    if a.kind == SAGG_COUNT_DISTINCT {
        let d = if a.fclause == SCOPE_FCLAUSE_DIST_NOTNULL && c.shape.ndsets >= 2 {
            1
        } else {
            0
        };
        let n = if c.row_count > 0 {
            unsafe { scube_distinct(c, d) }
        } else {
            0
        };
        return Ok((n as Datum, false));
    }
    if a.kind == SAGG_COUNT_STAR && a.fclause == 0 {
        return Ok((c.row_count as Datum, false));
    }
    let l = unsafe { &*c.leaf.add(a.arg.attno as usize) };
    let nn = c.row_count.saturating_sub(l.nnull);
    if a.fclause > 0 {
        let mask = (a.fclause - 1) as u32;
        let mut cnt = if (mask & 32) != 0 { l.nnull } else { 0 };
        for b in 0..5 {
            if ((mask >> b) & 1) != 0 {
                cnt = cnt.wrapping_add(l.bin_n[b]);
            }
        }
        let isnull = a.kind == SAGG_SUM && c.row_count == 0;
        return Ok((cnt as Datum, isnull));
    }
    let acc = ScopeAggAccC {
        cnt: nn,
        sum: l.sum,
        sum_f: l.sum_f,
        min_bits: l.min,
        max_bits: l.max,
        last_eid: 0,
    };
    let stored_float = (l.zflags & SIFT_SLA_FLOAT) != 0;
    unsafe { scope_acc_datum(a, &acc, stored_float, c.row_count > 0, err) }
}

/// Converts a stored dim key (`dict` or `int`/`bool`) into a PG `Datum`.
pub unsafe fn dim_input_datum(
    sc: *const c_void,
    dim: i32,
    typid: Oid,
    gkey: i64,
    err: *mut SiftErrBuf,
) -> Result<(Datum, bool), SiftStatus> {
    let sv = unsafe { scope_view(sc) };
    let kind = unsafe { (*sv.meta).dim_desc[dim as usize].kind };
    if u32::from(kind) == SIFT_SDIM_DICT {
        if gkey == SIFT_SCOPE_DIM_DICT_NULL {
            return Ok((0, true));
        }
        return match unsafe { scope_dict_text(sv.meta, gkey as u32, err)? } {
            Some(d) => Ok((d, false)),
            None => Ok((0, true)),
        };
    }
    if gkey == SIFT_SCOPE_DIM_NULL {
        return Ok((0, true));
    }
    let d = if typid == BOOLOID {
        usize::from(gkey != 0)
    } else {
        super::core_bridge::int_key_datum(typid, gkey)
    };
    Ok((d, false))
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn scope_col_check(
    sc: *mut c_void,
    sp: &CScopeSpec,
    w: *const ScopeMonthWindowC,
    grain: u32,
    month: i32,
    a: &CSiftAggCall,
    c: &SiftScopeCubeAccC,
    dset1_meas: i32,
    dval_out: &mut u64,
    is_dist: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    *is_dist = false;
    if c.row_count == 0 {
        return Ok(true);
    }
    if a.kind == SAGG_COUNT_DISTINCT {
        *is_dist = true;
        return unsafe { dist_check(sc, sp, w, grain, month, a, c, dset1_meas, dval_out, err) };
    }
    if a.kind != SAGG_COUNT_STAR {
        let l = unsafe { &*c.leaf.add(a.arg.attno as usize) };
        if (l.zflags & SIFT_SLA_SKIP) != 0 {
            return Ok(false);
        }
        if a.fclause > 0 && (l.zflags & SIFT_SLA_BINS) == 0 && l.nnull < c.row_count {
            return Ok(false);
        }
    }
    Ok(true)
}

// ---- 3. `window_month_cube` and `read_cube` ----

pub unsafe fn window_month_cube(
    sc: *mut c_void,
    key: i64,
    mut q: CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
    month: i32,
    out: *mut SiftScopeCubeAccC,
    inexact: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if w.ranged && !month_is_whole(w, month) {
        let end = scope_month_end(month);
        if w.hi_max && end == i64::MAX {
            *inexact = true;
            return Ok(false);
        }
        return unsafe {
            scope_window_cube(
                sc,
                key,
                &q,
                w.lo.max(scope_month_first(month)),
                w.hi.min(end),
                out,
                err,
            )
        };
    }
    q.month = month;
    let mut exact = false;
    let has = unsafe { scope_key_cube(sc, key, &q, out, &mut exact, err)? };
    *inexact |= !exact;
    Ok(has)
}

pub unsafe fn read_cube(
    sc: *mut c_void,
    root: *const SiftScopeL2RootC,
    key: i64,
    q: CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
    out: *mut SiftScopeCubeAccC,
    inexact: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    check_interrupts(err)?;
    if w.empty {
        return Ok(false);
    }
    let mut served = false;
    let mut has = false;
    let st = unsafe {
        crate::f2b_scope_ffi::delta_range::sift_rs_f2b_scope_range_cube(
            sc,
            key,
            &q,
            w.ranged,
            w.has_lo,
            w.hi_max,
            w.lo,
            w.hi,
            out.cast(),
            &mut served,
            &mut has,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if served {
        return Ok(has);
    }
    if !w.ranged {
        let mut exact = false;
        let got = unsafe { scope_key_cube(sc, key, &q, out, &mut exact, err)? };
        *inexact |= !exact;
        return Ok(got);
    }
    let sv = unsafe { scope_view(sc) };
    let mut first = w.first;
    let mut last = w.last;
    if (!w.has_lo || w.hi_max) && sv.nchanged > 0 {
        let all_q = CSiftScopeQueryNeeds {
            month: SIFT_SCOPE_NO_MONTH,
            has_need: q.has_need,
            need: q.need,
            unfiltered_excl: q.unfiltered_excl,
            ..CSiftScopeQueryNeeds::default()
        };
        let mut all: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        let mut exact = false;
        let got = unsafe { scope_key_cube(sc, key, &all_q, &mut all, &mut exact, err)? };
        *inexact |= !exact;
        if !got {
            return Ok(false);
        }
        if !all.has_time {
            unsafe { scube_free(&mut all) };
            return Ok(false);
        }
        if !w.has_lo {
            first = scope_month_of(all.time_min);
        }
        if w.hi_max {
            last = scope_month_of(all.time_max);
        }
        unsafe { scube_free(&mut all) };
        if i64::from(last) - i64::from(first) >= 600 {
            *inexact = true;
            return Ok(false);
        }
    }
    let months = if (!w.has_lo || w.hi_max) && sv.nchanged == 0 {
        let mut zero_root: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
        zero_root.scope_key = key;
        let r_ptr = if root.is_null() { &zero_root } else { root };
        Some(unsafe { super::pg_leaf::scope_months_live_vec(sv.meta, r_ptr, sv.entity, err)? })
    } else {
        None
    };
    let count = match &months {
        Some(mv) => mv.len() as u32,
        None => (i64::from(last) - i64::from(first) + 1).max(0) as u32,
    };
    let flat = unsafe { flat_need((&raw const q).cast()) };
    let mut any = false;
    for i in 0..count {
        let m = match &months {
            Some(mv) => mv[i as usize],
            None => first + i as i32,
        };
        if m < first || m > last {
            continue;
        }
        let mut c: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        let dst = if any { &mut c } else { out };
        let got = match unsafe { window_month_cube(sc, key, q, w, m, dst, inexact, err) } {
            Ok(g) => g,
            Err(st) => {
                if any {
                    unsafe { scube_free(out) };
                }
                return Err(st);
            }
        };
        if !got {
            continue;
        }
        if flat {
            unsafe { scube_flatten_leaves(dst) };
        }
        if any {
            let mres = unsafe { scube_merge(out, &c, err) };
            unsafe { scube_free(&mut c) };
            if let Err(st) = mres {
                unsafe { scube_free(out) };
                return Err(st);
            }
        }
        any = true;
    }
    Ok(any)
}

pub use super::r3_compat::{eval_derived_dim, sorted_has_i64};
