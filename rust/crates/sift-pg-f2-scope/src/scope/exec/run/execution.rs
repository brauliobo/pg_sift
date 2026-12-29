use crate::f2::scope::common::{Datum, Oid, ScopeAggAccC};
use crate::f2::scope::exec::dimension_filter::{DimGroupMeta, PkTableView};
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::scope::exec::run::abi::{CSiftScopeDimExec, CSiftScopeDimExt};
use crate::scope::exec::run::core::{bucket_ok, date_utc_bucket_safe, switch_cx};
use crate::scope::exec::run::dim_fetch::dim_input_datum;
use crate::scope::exec::run::exec::{add_row, emit_row, emit_row_ext};
use crate::scope::exec::run::pg::{
    PV_MAP_DIM, PV_MERGE_SORT, cmp2_c_coll, datum_copy, eq2_coll, f2s_pg_merge_op,
    f2s_pg_merge_sort_io, f2s_pg_phase_visit, hash1_coll, list_int_pair, pg_alloc, pg_mcxt_create,
    pg_mcxt_delete, pg_mcxt_reset, scope_view, scube_distinct, scube_dset_append, scube_free,
    scube_init, scube_merge,
};
use crate::scope::exec::run::time_member::{key_months, read_non_month_grain};
use crate::shared::{CScopeSpec, SiftScopeCubeAccC, SiftScopeShapeC};
use core::ffi::c_char;
use core::{ptr, slice};
use sift_abi::{HostMemCtx, HostScope, PgCustomScanState, SiftErrBuf, SiftStatus};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;
use sift_pg_base::guard::opt_slice;
#[inline]
pub(crate) unsafe fn pg_scope_fclause_info(
    ext: *const CSiftScopeDimExt,
    j: i32,
    code_out: &mut i64,
    missing_out: &mut bool,
) {
    unsafe {
        let ex = &*ext;
        *code_out = if ex.fclause_code.is_null() {
            0
        } else {
            *ex.fclause_code.add(j as usize)
        };
        *missing_out = !ex.fclause_missing.is_null() && *ex.fclause_missing.add(j as usize);
    }
}
pub(crate) unsafe fn pg_scope_join_filter_match(
    sp_p: *const CScopeSpec,
    dx_p: *const CSiftScopeDimExec,
    ext_p: *const CSiftScopeDimExt,
    idx: i32,
    v: i64,
) -> bool {
    unsafe {
        let (sp, dx, ext) = (&*sp_p, &*dx_p, &*ext_p);
        let (jk, slot) = list_int_pair(sp.join_filter_refs.cast(), idx);
        let (djk, eje) = (&*dx.joins.add(jk as usize), &*ext.joins.add(jk as usize));
        if v == i64::MIN || !sorted_has_i64(opt_slice(djk.keys, djk.nkeys as usize), djk.nkeys, v) {
            return (*sp.dim_joins.add(jk as usize)).left
                && !eje.filter_nulls.is_null()
                && *eje.filter_nulls.add(slot as usize);
        }
        let fk = *eje.filter_keys.add(slot as usize);
        let fnk = *eje.filter_nkeys.add(slot as usize);
        sorted_has_i64(opt_slice(fk, fnk as usize), fnk, v)
    }
}
#[inline]
pub(crate) fn pg_scope_phase_visit_map_dim() {
    f2s_pg_phase_visit(PV_MAP_DIM);
}
#[inline]
pub(crate) fn pg_scope_phase_visit_merge_sort() {
    f2s_pg_phase_visit(PV_MERGE_SORT);
}
#[inline]
pub(crate) unsafe fn pg_scope_set_fallback(fb: *mut *const c_char, msg: *const c_char) {
    unsafe { sift_pg_base::guard::write_opt(fb, msg) };
}
#[inline]
pub(crate) fn pg_scope_work_mem_half() -> usize {
    unsafe { crate::c::sift_host_mem_budget_bytes(0, 1, 2) }
}
#[inline]
pub(crate) unsafe fn pg_scope_ext_w_cur(ext: *const CSiftScopeDimExt) -> *const ScopeMonthWindowC {
    if ext.is_null() {
        ptr::null()
    } else {
        unsafe { (*ext).w_cur }
    }
}
#[inline]
pub(crate) unsafe fn pg_scope_ext_lookup_ptr(ext: *const CSiftScopeDimExt) -> *const u8 {
    if ext.is_null() {
        ptr::null()
    } else {
        unsafe { (*ext).lookup.cast_const().cast() }
    }
}
#[inline]
pub(crate) unsafe fn pg_scope_bucket_ok(sp: *const CScopeSpec, grain: u32, bucket: i32) -> bool {
    let mut eb = SiftErrBuf::uninit_header();
    unsafe { bucket_ok(&*sp, grain, bucket, eb.as_mut_ptr()) }.unwrap_or(false)
}
#[inline]
pub(crate) fn pg_scope_date_utc_safe(grain: u32, bucket: i32) -> bool {
    let mut eb = SiftErrBuf::uninit_header();
    unsafe { date_utc_bucket_safe(grain, bucket, eb.as_mut_ptr()) }.unwrap_or(false)
}
pub(crate) use crate::scope::exec::run::abi::flat_need;
pub(crate) use crate::scope::exec::run::pg::scube_none;
pub(crate) unsafe fn pg_scope_scratch_enter(
    name: *const c_char,
    cx_out: &mut *mut HostMemCtx,
    old_out: &mut *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        match pg_mcxt_create(ptr::null_mut(), name, err) {
            Ok(cx) => {
                *old_out = switch_cx(cx).cast();
                *cx_out = cx;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
#[inline]
pub(crate) unsafe fn pg_scope_scratch_leave(cx: *mut HostMemCtx, old: *mut u8) {
    unsafe {
        switch_cx(old.cast());
        pg_mcxt_delete(cx);
    }
}
pub(crate) unsafe fn pg_merge_ctx_new(
    has_key: bool,
    key_type: Oid,
    key_len: &mut i16,
    key_byval: &mut bool,
    budget: &mut usize,
    ctx_out: &mut *mut u8,
) -> Result<(), sift_host::SiftError> {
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
        )
    }
}
pub(crate) unsafe fn pg_merge_ctx_free(mut ptr: *mut u8) {
    let mut eb = SiftErrBuf::uninit_header();
    let _ = unsafe {
        crate::status_of(
            eb.as_mut_ptr(),
            f2s_pg_merge_op(
                &mut ptr,
                0,
                false,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ),
        )
    };
}
unsafe fn merge_ctx_ptrs(mut ptr: *mut u8) -> [*mut u8; 3] {
    let mut out = [ptr::null_mut(); 3];
    let mut eb = SiftErrBuf::uninit_header();
    let _ = unsafe {
        crate::status_of(
            eb.as_mut_ptr(),
            f2s_pg_merge_op(
                &mut ptr,
                1,
                false,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                out.as_mut_ptr(),
                ptr::null_mut(),
            ),
        )
    };
    out
}
pub(crate) unsafe fn pg_merge_copy_key(
    ptr: *mut u8,
    in_grp: bool,
    key: Datum,
    key_len: i16,
    out: &mut Datum,
    bytes_out: &mut usize,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let ps = merge_ctx_ptrs(ptr);
        let old = switch_cx(if in_grp { ps[1].cast() } else { ps[0].cast() });
        let res = datum_copy(key, false, key_len, err);
        switch_cx(old.cast());
        match res {
            Ok((d, sz)) => {
                *out = d;
                *bytes_out = sz;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub(crate) unsafe fn pg_merge_cmp_key(
    ptr: *mut u8,
    a: Datum,
    b: Datum,
    cmp_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let cmp_fn = merge_ctx_ptrs(ptr)[2];
        if cmp_fn.is_null() {
            *cmp_out = 0;
            return SiftStatus::Ok;
        }
        match cmp2_c_coll(cmp_fn.cast(), a, b, err) {
            Ok(c) => {
                *cmp_out = c;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub(crate) unsafe fn pg_merge_sort_begin(
    mut ptr: *mut u8,
    has_key: bool,
    key_type: Oid,
) -> Result<(), sift_host::SiftError> {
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
        )
    }
}
pub(crate) unsafe fn pg_merge_sort_put(
    ptr: *mut u8,
    has_key: bool,
    mut key: Datum,
    mut month: i32,
    mut pay: *const u8,
    mut pay_len: usize,
) -> Result<(), sift_host::SiftError> {
    let mut got = false;
    unsafe {
        f2s_pg_merge_sort_io(
            ptr.cast(),
            true,
            has_key,
            &mut key,
            &mut month,
            &mut pay,
            &mut pay_len,
            &mut got,
        )
    }
}
pub(crate) unsafe fn pg_merge_sort_perform(mut ptr: *mut u8) -> Result<(), sift_host::SiftError> {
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
        )
    }
}
pub(crate) unsafe fn pg_merge_sort_next(
    ptr: *mut u8,
    has_key: bool,
    key_out: &mut Datum,
    mo_out: &mut i32,
    pay_out: &mut *const u8,
    pay_len: &mut usize,
    got_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        f2s_pg_merge_sort_io(
            ptr.cast(),
            false,
            has_key,
            key_out,
            mo_out,
            pay_out,
            pay_len,
            got_out,
        )
    }
}
pub(crate) unsafe fn pg_merge_reset_buf(ptr: *mut u8) {
    unsafe {
        let ps = merge_ctx_ptrs(ptr);
        pg_mcxt_reset(ps[0].cast());
    }
}
pub(crate) unsafe fn pg_merge_reset_grp(ptr: *mut u8) {
    unsafe {
        let ps = merge_ctx_ptrs(ptr);
        pg_mcxt_reset(ps[1].cast());
    }
}
pub(crate) unsafe fn pg_merge_scube_distinct(
    cube: *const SiftScopeCubeAccC,
    d: u32,
    n_out: &mut u32,
    ids_out: &mut *const i64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|_err| unsafe {
        let n = scube_distinct(cube, d);
        {
            *n_out = n;
            let ds = (*cube).dset[d as usize];
            *ids_out = if ds.is_null() { ptr::null() } else { (*ds).ids };
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn pg_merge_scube_init(
    dst: &mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| match unsafe { scube_init(dst, shape, err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    })
}
pub(crate) unsafe fn pg_merge_scube_dset_append(
    dst: *mut SiftScopeCubeAccC,
    d: u32,
    ids: *const i64,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { scube_dset_append(dst, d, ids, n) };
    Ok(())
}
pub(crate) unsafe fn pg_merge_scube_merge(
    dst: &mut SiftScopeCubeAccC,
    src: &SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| match unsafe { scube_merge(dst, src, err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    })
}
pub(crate) unsafe fn pg_merge_emit_cb(
    emit_fn: *const u8,
    arg: *mut PgCustomScanState,
    key: Datum,
    month: i32,
    cube: &mut SiftScopeCubeAccC,
    nkeys_out: *mut i64,
    nkeys: i64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        sift_pg_base::guard::write_opt(nkeys_out, nkeys);
        let res = if emit_fn as usize == 1 {
            add_row(arg, cube, key as i64, month, err)
        } else {
            emit_row(arg, key, month, cube, err)
        };
        scube_free(cube);
        match res {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    })
}
pub(crate) unsafe fn pg_scope_pk_table_view(
    ext_p: *const CSiftScopeDimExt,
    j: i32,
    out: &mut PkTableView,
) {
    let je = unsafe { &*(*ext_p).joins.add(j as usize) };
    *out = PkTableView {
        n_out: je.n_out,
        pk_mask: je.pk_mask,
        pk_used: je.pk_used,
        pk_keys: je.pk_keys,
        pk_vals: je.pk_vals,
        pk_nulls: je.pk_nulls,
    };
}
pub(crate) unsafe fn pg_scope_dim_group_meta(
    sp_p: *const CScopeSpec,
    sc_p: *const HostScope,
    ext_p: *const CSiftScopeDimExt,
    s: i32,
    out: &mut DimGroupMeta,
) {
    unsafe {
        let sp = &*sp_p;
        let dg = &*sp.dim_groups.add(s as usize);
        let sv = scope_view(sc_p);
        let is_dict = (*sv.meta).dim_desc[dg.dim as usize].kind == 1;
        let left_join = dg.join >= 0 && (*sp.dim_joins.add(dg.join as usize)).left;
        let (null_val, null_isnull) = if !ext_p.is_null() {
            let ex = &*ext_p;
            if !ex.groups.is_null() {
                let g = &*ex.groups.add(s as usize);
                (g.null_val, g.null_isnull)
            } else {
                (0, true)
            }
        } else {
            (0, true)
        };
        *out = DimGroupMeta {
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
pub(crate) unsafe fn pg_scope_eval_derived_dim(
    sc: *const HostScope,
    ext: &CSiftScopeDimExt,
    slot: i32,
    keys: *const i64,
    dim_slot: *const i32,
    val_out: &mut Datum,
    null_out: &mut bool,
    inexact: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mut ds = [-1i32; SIFT_SCOPE_DIMS_CAP];
        ds.copy_from_slice(slice::from_raw_parts(dim_slot, SIFT_SCOPE_DIMS_CAP));
        let mut inex = *inexact;
        let r = eval_derived_dim(sc, ext, slot as usize, keys, &ds, &mut inex, err);
        *inexact |= inex;
        match r {
            Ok((v, n)) => {
                *val_out = v;
                *null_out = n;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub(crate) unsafe fn pg_scope_dim_group_datum(
    sp_p: *const CScopeSpec,
    sc: *const HostScope,
    s: i32,
    gkey: i64,
    v: &mut Datum,
    n: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let dg = &*(*sp_p).dim_groups.add(s as usize);
        match dim_input_datum(sc, dg.dim, dg.r#type, gkey, err) {
            Ok((dv, dn)) => {
                *v = dv;
                *n = dn;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub(crate) unsafe fn pg_scope_ext_group_hash(
    ext: *const CSiftScopeDimExt,
    s: i32,
    val: Datum,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let g = &*(*ext).groups.add(s as usize);
        match hash1_coll(g.hash.cast(), g.coll, val, err) {
            Ok(h) => {
                *out = h;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub(crate) unsafe fn pg_scope_ext_group_eq(
    ext: *const CSiftScopeDimExt,
    s: i32,
    a: Datum,
    b: Datum,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let g = &*(*ext).groups.add(s as usize);
        match eq2_coll(g.eq.cast(), g.coll, a, b, err) {
            Ok(eq) => {
                *out = eq;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub(crate) unsafe fn pg_scope_emit_row_ext(
    sp_p: *const CScopeSpec,
    sc: *const HostScope,
    ext_p: *const CSiftScopeDimExt,
    shape: SiftScopeShapeC,
    key: Datum,
    bucket: i32,
    grain: u32,
    gkey: i64,
    ov: *const Datum,
    on: *const bool,
    has_rows: bool,
    aggs: *const ScopeAggAccC,
    _emit_fn: *const u8,
    arg: *mut PgCustomScanState,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let sp = &*sp_p;
        let ext = ext_p.as_ref();
        let ov_sl = crate::guard::opt_slice(ov, sp.ngroup_dims.max(0) as usize);
        let on_sl = crate::guard::opt_slice(on, sp.ngroup_dims.max(0) as usize);
        let aggs_sl = crate::guard::opt_slice(aggs, sp.naggs.max(0) as usize);

        match emit_row_ext(
            arg, sp, sc, ext, shape, key, bucket, grain, gkey, ov_sl, on_sl, has_rows, aggs_sl, err,
        ) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    })
}
pub(crate) unsafe fn pg_scope_read_non_month_grain(
    sc: *mut HostScope,
    sp_p: *const CScopeSpec,
    grain: u32,
    root: *const sift_abi::HostPlannerInfo,
    key: i64,
    q: *const CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
    _add_row_fn: *const u8,
    add_arg: *mut PgCustomScanState,
    inexact: &mut bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut cb = |c: &SiftScopeCubeAccC, k: i64, bk: i32, eb: &mut sift_abi::SiftErrBuf| {
            add_row(add_arg, c, k, bk, eb)
        };
        let mut inex = *inexact;
        let res = read_non_month_grain(
            sc,
            &*sp_p,
            grain,
            root.cast(),
            key,
            *q,
            w,
            &mut inex,
            &mut cb,
            err,
        );
        let st_inex = *inexact || inex;
        *inexact = st_inex;
        match res {
            Ok(ok) => {
                *ok_out = ok && !st_inex;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub(crate) unsafe fn pg_scope_key_months(
    sc: *mut HostScope,
    root: *const sift_abi::HostPlannerInfo,
    key: i64,
    q: *const CSiftScopeQueryNeeds,
    w: *const ScopeMonthWindowC,
    m_out: &mut *mut i32,
    nm_out: &mut u32,
    inexact: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut inex = *inexact;
        let res = unsafe { key_months(sc, root.cast(), key, &*q, w.as_ref(), &mut inex, err) };
        {
            *inexact |= inex
        };
        match res {
            Ok(ms) => {
                if ms.is_empty() {
                    {
                        *m_out = ptr::null_mut();
                        *nm_out = 0;
                    }
                    SiftStatus::Ok
                } else {
                    match unsafe { pg_alloc(ms.len() * core::mem::size_of::<i32>(), false, err) } {
                        Ok(buf) => {
                            unsafe {
                                sift_pg_base::guard::write_slice(buf.cast::<i32>(), ms.as_ref());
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
    })
}
pub unsafe fn eval_derived_dim(
    sc: *const HostScope,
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
    unsafe { crate::scope::exec::run::pg::two_slot_op(dd.slot.cast(), -1, 0, 0, err)? };
    for &inp in unsafe { opt_slice(dd.inputs, n) } {
        let d = inp.dim as usize;
        let dv = unsafe { *keys.add(dim_slot[d] as usize) };
        if u32::from(m.dim_desc[d].kind) == 1
            && dv == sift_f2_agg::scope::merge_lookup::SIFT_SCOPE_DIM_DICT_UNSEEN
        {
            *inexact = true;
            return Ok((0, true));
        }
        let (val, isnull) = unsafe { dim_input_datum(sc, inp.dim, inp.in_type, dv, err)? };
        if !isnull {
            unsafe {
                crate::scope::exec::run::pg::two_slot_op(
                    dd.slot.cast(),
                    inp.dim,
                    0,
                    val as i64,
                    err,
                )?
            };
        }
    }
    unsafe { crate::scope::exec::run::pg::two_slot_op(dd.slot.cast(), 0, 1, 0, err)? };
    let (mut res, isnull) =
        unsafe { crate::scope::exec::run::pg::eval_expr(dd.state.cast(), dd.ectx.cast(), err)? };
    let grp = unsafe { &*ext.groups.add(slot) };
    if !isnull && !grp.typbyval {
        res = unsafe { datum_copy(res, false, grp.typlen, err)?.0 };
    }
    let _ = unsafe { crate::scope::exec::run::pg::reset_expression_context(dd.ectx.cast(), err) };
    Ok((res, isnull))
}
#[inline]
pub fn sorted_has_i64(ptr: &[i64], n: i32, key: i64) -> bool {
    if ptr.is_empty() || n <= 0 {
        return false;
    }
    let sl = ptr;
    sl.binary_search(&key).is_ok()
}
pub(crate) use crate::scope::exec::run::lookup::*;
pub(crate) use crate::scope::exec::run::read::*;
