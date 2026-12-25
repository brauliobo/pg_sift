//! Direct Rust-to-Rust implementations of all former `r3_pg_*` C host hooks
//! (eliminates all C bounces from `scope_{merge,read,run_ext,map_each,map_dim,lookup_*}`).

use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;

use crate::agg_plan_ffi::scope_abi::CScopeSpec;
use crate::f2_storage::cube::{SiftScopeCubeAccC, SiftScopeShapeC};
use crate::f2b_scope_ffi::delta_serve::CSiftScopeQueryNeeds;
use crate::r3_f2su_ffi::scope_run_ext::{R3DimGroupMeta, R3PkTableView};
use crate::r3_f2su_ffi::{
    Datum, Oid, R3ScopeAggDesc, R3ScopeDimFilterDesc, R3ScopeSpecInfo, ScopeAggAccC,
};

use super::abi::{
    CSiftScopeDimExec, CSiftScopeDimExt, flat_need, read_agg_desc, read_col_at,
    read_dim_filter_desc, read_spec_info, spec_has_agg_kind, spec_is_scalar,
};
use super::core_bridge::{bucket_ok, date_utc_bucket_safe, switch_cx};
use super::dim_fetch::dim_input_datum;
use super::exec_bridge::{add_row, emit_row, emit_row_ext};
use super::pg_leaf::{
    PV_MAP_DIM, PV_MERGE_SORT, cmp2_c_coll, datum_copy, eq2_coll, f2s_pg_merge_op,
    f2s_pg_merge_sort_io, f2s_pg_phase_visit, hash1_coll, list_int_pair, pg_alloc, pg_mcxt_create,
    pg_mcxt_delete, pg_mcxt_reset, pg_pfree, scope_view, scube_distinct, scube_dset_append,
    scube_flatten_leaves, scube_free, scube_init, scube_merge, scube_none,
};
use super::time_member::{key_months, read_non_month_grain};

// ---- Shared metadata & utility replacements (no C call!) ----

#[inline]
pub(crate) unsafe fn r3_pg_scope_spec_info(
    sp: *const c_void,
    sc: *const c_void,
    out: *mut R3ScopeSpecInfo,
) {
    unsafe { read_spec_info(sp, sc, &mut *out) };
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_agg_desc(sp: *const c_void, j: i32, out: *mut R3ScopeAggDesc) {
    unsafe { read_agg_desc(sp, j, &mut *out) };
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_col_at(sp: *const c_void, i: i32) -> i32 {
    unsafe { read_col_at(sp, i) }
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_dim_filter_desc(
    sp: *const c_void,
    sc: *const c_void,
    dx: *const c_void,
    f: i32,
    out: *mut R3ScopeDimFilterDesc,
) {
    unsafe { read_dim_filter_desc(sp, sc, dx, f, &mut *out) };
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_fclause_info(
    ext: *const c_void,
    j: i32,
    code_out: *mut i64,
    missing_out: *mut bool,
) {
    let ex = unsafe { &*ext.cast::<CSiftScopeDimExt>() };
    unsafe {
        *code_out = if ex.fclause_code.is_null() {
            0
        } else {
            *ex.fclause_code.add(j as usize)
        };
        *missing_out = !ex.fclause_missing.is_null() && *ex.fclause_missing.add(j as usize);
    }
}

pub(crate) unsafe fn r3_pg_scope_join_filter_match(
    sp_p: *const c_void,
    dx_p: *const c_void,
    ext_p: *const c_void,
    idx: i32,
    v: i64,
) -> bool {
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
    let dx = unsafe { &*dx_p.cast::<CSiftScopeDimExec>() };
    let ext = unsafe { &*ext_p.cast::<CSiftScopeDimExt>() };
    let (jk, slot) = unsafe { list_int_pair(sp.join_filter_refs, idx) };
    let djk = unsafe { &*dx.joins.add(jk as usize) };
    let eje = unsafe { &*ext.joins.add(jk as usize) };
    if v == i64::MIN || !sorted_has_i64(djk.keys, djk.nkeys, v) {
        return unsafe { (*sp.dim_joins.add(jk as usize)).left }
            && !eje.filter_nulls.is_null()
            && unsafe { *eje.filter_nulls.add(slot as usize) };
    }
    let fk = unsafe { *eje.filter_keys.add(slot as usize) };
    let fnk = unsafe { *eje.filter_nkeys.add(slot as usize) };
    sorted_has_i64(fk, fnk, v)
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_phase_visit_map_dim() {
    unsafe { f2s_pg_phase_visit(PV_MAP_DIM) };
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_phase_visit_merge_sort() {
    unsafe { f2s_pg_phase_visit(PV_MERGE_SORT) };
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_pfree(ptr: *mut c_void) {
    unsafe { pg_pfree(ptr) };
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_has_agg_kind(sp: *const c_void, distinct: bool) -> bool {
    unsafe { spec_has_agg_kind(sp, distinct) }
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_is_scalar(sp: *const c_void) -> bool {
    unsafe { spec_is_scalar(sp) }
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_set_fallback(fb: *mut *const c_char, msg: *const c_char) {
    if !fb.is_null() {
        unsafe { *fb = msg };
    }
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_work_mem_half() -> usize {
    unsafe { crate::c_host::sift_host_mem_budget_bytes(0, 1, 2) }
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_ext_w_cur(ext: *const c_void) -> *const ScopeMonthWindowC {
    if ext.is_null() {
        ptr::null()
    } else {
        unsafe { (*ext.cast::<CSiftScopeDimExt>()).w_cur }
    }
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_ext_lookup_ptr(ext: *const c_void) -> *const c_void {
    if ext.is_null() {
        ptr::null()
    } else {
        unsafe { (*ext.cast::<CSiftScopeDimExt>()).lookup.cast_const() }
    }
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_bucket_ok(sp: *const c_void, grain: u32, bucket: i32) -> bool {
    let mut eb = SiftErrBuf::uninit_header();
    unsafe { bucket_ok(&*sp.cast::<CScopeSpec>(), grain, bucket, eb.as_mut_ptr()) }.unwrap_or(false)
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_date_utc_safe(grain: u32, bucket: i32) -> bool {
    let mut eb = SiftErrBuf::uninit_header();
    unsafe { date_utc_bucket_safe(grain, bucket, eb.as_mut_ptr()) }.unwrap_or(false)
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_flat_need(q: *const c_void) -> bool {
    unsafe { flat_need(q) }
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_flatten_leaves(cube: *mut SiftScopeCubeAccC) {
    unsafe { scube_flatten_leaves(cube) };
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_scube_none() -> *const SiftScopeCubeAccC {
    scube_none()
}

pub(crate) unsafe fn r3_pg_scope_scratch_enter(
    name: *const c_char,
    cx_out: *mut *mut c_void,
    old_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { pg_mcxt_create(ptr::null_mut(), name, err) } {
        Ok(cx) => {
            unsafe {
                *old_out = switch_cx(cx);
                *cx_out = cx;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_scratch_reset(cx: *mut c_void) {
    unsafe { pg_mcxt_reset(cx) };
}

#[inline]
pub(crate) unsafe fn r3_pg_scope_scratch_leave(cx: *mut c_void, old: *mut c_void) {
    unsafe {
        switch_cx(old);
        pg_mcxt_delete(cx);
    }
}

// ---- Merge replacements ----

pub(crate) unsafe fn r3_pg_merge_ctx_new(
    has_key: bool,
    key_type: Oid,
    key_len: *mut i16,
    key_byval: *mut bool,
    budget: *mut usize,
    ctx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f2s_pg_merge_op(
            ctx_out,
            2,
            has_key,
            key_type,
            key_len,
            key_byval,
            ptr::null_mut(),
            budget,
            err,
        )
    }
}

pub(crate) unsafe fn r3_pg_merge_ctx_free(mut ptr: *mut c_void) {
    let mut eb = SiftErrBuf::uninit_header();
    let _ = unsafe {
        f2s_pg_merge_op(
            &mut ptr,
            0,
            false,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            eb.as_mut_ptr(),
        )
    };
}

unsafe fn merge_ctx_ptrs(mut ptr: *mut c_void) -> [*mut c_void; 3] {
    let mut out = [ptr::null_mut(); 3];
    let mut eb = SiftErrBuf::uninit_header();
    let _ = unsafe {
        f2s_pg_merge_op(
            &mut ptr,
            1,
            false,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            out.as_mut_ptr(),
            ptr::null_mut(),
            eb.as_mut_ptr(),
        )
    };
    out
}

pub(crate) unsafe fn r3_pg_merge_copy_key(
    ptr: *mut c_void,
    in_grp: bool,
    key: Datum,
    key_len: i16,
    out: *mut Datum,
    bytes_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ps = unsafe { merge_ctx_ptrs(ptr) };
    let old = unsafe { switch_cx(if in_grp { ps[1] } else { ps[0] }) };
    let res = unsafe { datum_copy(key, false, key_len, err) };
    unsafe { switch_cx(old) };
    match res {
        Ok((d, sz)) => {
            unsafe {
                *out = d;
                *bytes_out = sz;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_merge_cmp_key(
    ptr: *mut c_void,
    a: Datum,
    b: Datum,
    cmp_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cmp_fn = unsafe { merge_ctx_ptrs(ptr) }[2];
    if cmp_fn.is_null() {
        unsafe { *cmp_out = 0 };
        return SiftStatus::Ok;
    }
    match unsafe { cmp2_c_coll(cmp_fn, a, b, err) } {
        Ok(c) => {
            unsafe { *cmp_out = c };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_merge_sort_begin(
    mut ptr: *mut c_void,
    has_key: bool,
    key_type: Oid,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f2s_pg_merge_op(
            &mut ptr,
            3,
            has_key,
            key_type,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        )
    }
}

pub(crate) unsafe fn r3_pg_merge_sort_put(
    ptr: *mut c_void,
    has_key: bool,
    mut key: Datum,
    mut month: i32,
    mut pay: *const u8,
    mut pay_len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut got = false;
    unsafe {
        f2s_pg_merge_sort_io(
            ptr,
            true,
            has_key,
            &mut key,
            &mut month,
            &mut pay,
            &mut pay_len,
            &mut got,
            err,
        )
    }
}

pub(crate) unsafe fn r3_pg_merge_sort_perform(
    mut ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f2s_pg_merge_op(
            &mut ptr,
            4,
            false,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_merge_sort_next(
    ptr: *mut c_void,
    has_key: bool,
    key_out: *mut Datum,
    mo_out: *mut i32,
    pay_out: *mut *const u8,
    pay_len: *mut usize,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f2s_pg_merge_sort_io(
            ptr, false, has_key, key_out, mo_out, pay_out, pay_len, got_out, err,
        )
    }
}

pub(crate) unsafe fn r3_pg_merge_reset_buf(ptr: *mut c_void) {
    let ps = unsafe { merge_ctx_ptrs(ptr) };
    unsafe { pg_mcxt_reset(ps[0]) };
}

pub(crate) unsafe fn r3_pg_merge_reset_grp(ptr: *mut c_void) {
    let ps = unsafe { merge_ctx_ptrs(ptr) };
    unsafe { pg_mcxt_reset(ps[1]) };
}

pub(crate) unsafe fn r3_pg_merge_scube_distinct(
    cube: *const SiftScopeCubeAccC,
    d: u32,
    n_out: *mut u32,
    ids_out: *mut *const i64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let n = unsafe { scube_distinct(cube, d) };
    unsafe {
        *n_out = n;
        let ds = (*cube).dset[d as usize];
        *ids_out = if ds.is_null() { ptr::null() } else { (*ds).ids };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_pg_merge_scube_init(
    dst: *mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { scube_init(dst, shape, err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_merge_scube_dset_append(
    dst: *mut SiftScopeCubeAccC,
    d: u32,
    ids: *const i64,
    n: u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { scube_dset_append(dst, d, ids, n) };
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_pg_merge_scube_merge(
    dst: *mut SiftScopeCubeAccC,
    src: *const SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { scube_merge(dst, src, err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

#[inline]
pub(crate) unsafe fn r3_pg_merge_scube_free(cube: *mut SiftScopeCubeAccC) {
    unsafe { scube_free(cube) };
}

pub(crate) unsafe fn r3_pg_merge_emit_cb(
    emit_fn: *const c_void,
    arg: *mut c_void,
    key: Datum,
    month: i32,
    cube: *const SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = if emit_fn as usize == 1 {
        unsafe { add_row(arg, &*cube, key as i64, month, err) }
    } else {
        unsafe { emit_row(arg, key, month, &*cube, err) }
    };
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

// ---- `scope_run_ext` & `scope_read` & `scope_map_*` replacements ----

pub(crate) unsafe fn r3_pg_scope_pk_table_view(
    ext_p: *const c_void,
    j: i32,
    out: *mut R3PkTableView,
) {
    let je = unsafe { &*(*ext_p.cast::<CSiftScopeDimExt>()).joins.add(j as usize) };
    unsafe {
        *out = R3PkTableView {
            n_out: je.n_out,
            pk_mask: je.pk_mask,
            pk_used: je.pk_used,
            pk_keys: je.pk_keys,
            pk_vals: je.pk_vals,
            pk_nulls: je.pk_nulls,
        };
    }
}

pub(crate) unsafe fn r3_pg_scope_dim_group_meta(
    sp_p: *const c_void,
    sc_p: *const c_void,
    ext_p: *const c_void,
    s: i32,
    out: *mut R3DimGroupMeta,
) {
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
    let dg = unsafe { &*sp.dim_groups.add(s as usize) };
    let sv = unsafe { scope_view(sc_p) };
    let is_dict = unsafe { (*sv.meta).dim_desc[dg.dim as usize].kind } == 1;
    let left_join = dg.join >= 0 && unsafe { (*sp.dim_joins.add(dg.join as usize)).left };
    let (null_val, null_isnull) = if !ext_p.is_null() {
        let ex = unsafe { &*ext_p.cast::<CSiftScopeDimExt>() };
        if !ex.groups.is_null() {
            let g = unsafe { &*ex.groups.add(s as usize) };
            (g.null_val, g.null_isnull)
        } else {
            (0, true)
        }
    } else {
        (0, true)
    };
    unsafe {
        *out = R3DimGroupMeta {
            dim: dg.dim,
            join: dg.join,
            attr: dg.attr,
            left_join,
            is_dict,
            null_val,
            null_isnull,
        };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_scope_eval_derived_dim(
    sc: *const c_void,
    ext: *const c_void,
    slot: i32,
    keys: *const i64,
    dim_slot: *const i32,
    val_out: *mut Datum,
    null_out: *mut bool,
    inexact: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ds = [-1i32; SIFT_SCOPE_DIMS_CAP];
    ds.copy_from_slice(unsafe { slice::from_raw_parts(dim_slot, SIFT_SCOPE_DIMS_CAP) });
    let mut inex = unsafe { *inexact };
    let r = unsafe {
        eval_derived_dim(
            sc,
            &*ext.cast::<CSiftScopeDimExt>(),
            slot as usize,
            keys,
            &ds,
            &mut inex,
            err,
        )
    };
    unsafe { *inexact |= inex };
    match r {
        Ok((v, n)) => {
            unsafe {
                *val_out = v;
                *null_out = n;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_scope_dim_group_datum(
    sp_p: *const c_void,
    sc: *const c_void,
    s: i32,
    gkey: i64,
    v: *mut Datum,
    n: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let dg = unsafe { &*(*sp_p.cast::<CScopeSpec>()).dim_groups.add(s as usize) };
    match unsafe { dim_input_datum(sc, dg.dim, dg.r#type, gkey, err) } {
        Ok((dv, dn)) => {
            unsafe {
                *v = dv;
                *n = dn;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_scope_ext_group_hash(
    ext: *const c_void,
    s: i32,
    val: Datum,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let g = unsafe { &*(*ext.cast::<CSiftScopeDimExt>()).groups.add(s as usize) };
    match unsafe { hash1_coll(g.hash, g.coll, val, err) } {
        Ok(h) => {
            unsafe { *out = h };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_scope_ext_group_eq(
    ext: *const c_void,
    s: i32,
    a: Datum,
    b: Datum,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let g = unsafe { &*(*ext.cast::<CSiftScopeDimExt>()).groups.add(s as usize) };
    match unsafe { eq2_coll(g.eq, g.coll, a, b, err) } {
        Ok(eq) => {
            unsafe { *out = eq };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_scope_emit_row_ext(
    sp_p: *const c_void,
    sc: *const c_void,
    ext_p: *const c_void,
    shape: SiftScopeShapeC,
    key: Datum,
    bucket: i32,
    grain: u32,
    gkey: i64,
    ov: *const Datum,
    on: *const bool,
    has_rows: bool,
    aggs: *const ScopeAggAccC,
    _emit_fn: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
    let ext = unsafe { ext_p.cast::<CSiftScopeDimExt>().as_ref() };
    let ov_sl = unsafe { crate::guard::opt_slice(ov, sp.ngroup_dims.max(0) as usize) };
    let on_sl = unsafe { crate::guard::opt_slice(on, sp.ngroup_dims.max(0) as usize) };
    let aggs_sl = unsafe { crate::guard::opt_slice(aggs, sp.naggs.max(0) as usize) };
    match unsafe {
        emit_row_ext(
            arg, sp, sc, ext, shape, key, bucket, grain, gkey, ov_sl, on_sl, has_rows, aggs_sl, err,
        )
    } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_scope_read_non_month_grain(
    sc: *mut c_void,
    sp_p: *const c_void,
    grain: u32,
    root: *const c_void,
    key: i64,
    q: *const c_void,
    w: *const ScopeMonthWindowC,
    _add_row_fn: *const c_void,
    add_arg: *mut c_void,
    inexact: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cb = |c: &SiftScopeCubeAccC, k: i64, bk: i32, eb: *mut SiftErrBuf| unsafe {
        add_row(add_arg, c, k, bk, eb)
    };
    let mut inex = unsafe { *inexact };
    let res = unsafe {
        read_non_month_grain(
            sc,
            &*sp_p.cast::<CScopeSpec>(),
            grain,
            root.cast(),
            key,
            *q.cast::<CSiftScopeQueryNeeds>(),
            &*w,
            &mut inex,
            &mut cb,
            err,
        )
    };
    let st_inex = unsafe { *inexact } || inex;
    unsafe { *inexact = st_inex };
    match res {
        Ok(ok) => {
            unsafe { *ok_out = ok && !st_inex };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_scope_key_months(
    sc: *mut c_void,
    root: *const c_void,
    key: i64,
    q: *const c_void,
    w: *const ScopeMonthWindowC,
    m_out: *mut *mut i32,
    nm_out: *mut u32,
    inexact: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut inex = unsafe { *inexact };
    let res = unsafe {
        key_months(
            sc,
            root.cast(),
            key,
            &*q.cast::<CSiftScopeQueryNeeds>(),
            w.as_ref(),
            &mut inex,
            err,
        )
    };
    unsafe { *inexact |= inex };
    match res {
        Ok(ms) => {
            if ms.is_empty() {
                unsafe {
                    *m_out = ptr::null_mut();
                    *nm_out = 0;
                }
                SiftStatus::Ok
            } else {
                match unsafe { pg_alloc(ms.len() * core::mem::size_of::<i32>(), false, err) } {
                    Ok(buf) => {
                        unsafe {
                            ptr::copy_nonoverlapping(ms.as_ptr(), buf.cast::<i32>(), ms.len());
                            *m_out = buf.cast();
                            *nm_out = ms.len() as u32;
                        }
                        SiftStatus::Ok
                    }
                    Err(st) => st,
                }
            }
        }
        Err(st) => st,
    }
}

/// Evaluates a derived dim expression slot using PG's `SiftScopeDerivedDim`.
pub unsafe fn eval_derived_dim(
    sc: *const c_void,
    ext: &CSiftScopeDimExt,
    slot: usize,
    keys: *const i64,
    dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
    inexact: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<(Datum, bool), SiftStatus> {
    let dd = unsafe { &*ext.derived.add(slot) };
    let sv = unsafe { scope_view(sc) };
    let m = unsafe { &*sv.meta };
    let n = dd.ninputs.max(0) as usize;
    unsafe { super::pg_leaf::two_slot_op(dd.slot, -1, 0, 0, err)? };
    for i in 0..n {
        let inp = unsafe { *dd.inputs.add(i) };
        let d = inp.dim as usize;
        let dv = unsafe { *keys.add(dim_slot[d] as usize) };
        if u32::from(m.dim_desc[d].kind) == 1
            && dv == sift_f2_agg::scope::r3_exec::SIFT_SCOPE_DIM_DICT_UNSEEN
        {
            *inexact = true;
            return Ok((0, true));
        }
        let (val, isnull) = unsafe { dim_input_datum(sc, inp.dim, inp.in_type, dv, err)? };
        if !isnull {
            unsafe { super::pg_leaf::two_slot_op(dd.slot, inp.dim, 0, val as i64, err)? };
        }
    }
    unsafe { super::pg_leaf::two_slot_op(dd.slot, 0, 1, 0, err)? };
    let (mut res, isnull) = unsafe { super::pg_leaf::eval_expr(dd.state, dd.ectx, err)? };
    let grp = unsafe { &*ext.groups.add(slot) };
    if !isnull && !grp.typbyval {
        res = unsafe { datum_copy(res, false, grp.typlen, err)?.0 };
    }
    let _ = unsafe { super::pg_leaf::two_ecxt_op(dd.ectx, 4, err) };
    Ok((res, isnull))
}

/// Checks if a sorted slice contains `key` (replaces `sift_f2_scope_sorted_has_i64`).
#[inline]
pub fn sorted_has_i64(ptr: *const i64, n: i32, key: i64) -> bool {
    if ptr.is_null() || n <= 0 {
        return false;
    }
    let sl = unsafe { slice::from_raw_parts(ptr, n as usize) };
    sl.binary_search(&key).is_ok()
}

pub(crate) use super::r3_compat_ext::*;
pub(crate) use super::r3_lookup_compat::*;
