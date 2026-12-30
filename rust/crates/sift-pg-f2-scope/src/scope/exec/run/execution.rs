use crate::f2::scope::common::{Datum, Oid, ScopeAggAccC, ScopeViewBorrowed};
use crate::f2::scope::exec::dimension_filter::{DimGroupMeta, PkTableView};
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::scope::exec::run::abi::{CSiftScopeDimExec, CSiftScopeDimExt};
use crate::scope::exec::run::core::{bucket_ok, date_utc_bucket_safe};
use crate::scope::exec::run::dim_fetch::dim_input_datum;
use crate::scope::exec::run::exec::{add_row, emit_row, emit_row_ext};
use crate::scope::exec::run::pg::{
    PV_MAP_DIM, PV_MERGE_SORT, cmp2_c_coll, datum_copy, eq2_coll, f2s_pg_merge_op,
    f2s_pg_merge_sort_io, f2s_pg_phase_visit, hash1_coll, list_int_pair, pg_alloc, pg_mcxt_reset,
    scube_distinct, scube_dset_append, scube_free, scube_init, scube_merge,
};
use crate::scope::exec::run::time_member::{key_months, read_non_month_grain};
use crate::shared::{CScopeSpec, SiftScopeCubeAccC, SiftScopeShapeC};
use core::ffi::c_char;
use core::ptr;
use sift_abi::{HostScope, PgCustomScanState};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;

#[inline]
pub(crate) unsafe fn pg_scope_fclause_info(ext: *const CSiftScopeDimExt, j: i32) -> (i64, bool) {
    unsafe {
        let ex = &*ext;
        let code = if ex.fclause_code.is_null() {
            0
        } else {
            *ex.fclause_code.add(j as usize)
        };
        let missing = !ex.fclause_missing.is_null() && *ex.fclause_missing.add(j as usize);
        (code, missing)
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
    unsafe { ext.as_ref().map_or(ptr::null(), |e| e.w_cur) }
}

#[inline]
pub(crate) unsafe fn pg_scope_ext_lookup_ptr(ext: *const CSiftScopeDimExt) -> *const u8 {
    unsafe {
        ext.as_ref()
            .map_or(ptr::null(), |e| e.lookup.cast_const().cast())
    }
}

#[inline]
pub(crate) unsafe fn pg_scope_bucket_ok(sp: *const CScopeSpec, grain: u32, bucket: i32) -> bool {
    unsafe { bucket_ok(&*sp, grain, bucket) }.unwrap_or(false)
}

#[inline]
pub(crate) fn pg_scope_date_utc_safe(grain: u32, bucket: i32) -> bool {
    unsafe { date_utc_bucket_safe(grain, bucket) }.unwrap_or(false)
}

pub(crate) use crate::scope::exec::run::abi::flat_need;
pub(crate) use crate::scope::exec::run::pg::scube_none;


pub(crate) unsafe fn pg_merge_ctx_new(
    has_key: bool,
    key_type: Oid,
) -> Result<(i16, bool, usize, *mut u8), SiftError> {
    let (mut key_len, mut key_byval, mut budget, mut ctx) = (0i16, true, 0usize, ptr::null_mut());
    unsafe {
        f2s_pg_merge_op(
            &mut ctx,
            2,
            has_key,
            key_type,
            &mut key_len,
            &mut key_byval,
            ptr::null_mut(),
            &mut budget,
        )?;
    }
    Ok((key_len, key_byval, budget, ctx))
}

pub(crate) unsafe fn pg_merge_ctx_free(mut ptr: *mut u8) {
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
        )
    };
}

unsafe fn merge_ctx_ptrs(mut ptr: *mut u8) -> [*mut u8; 3] {
    let mut out = [ptr::null_mut(); 3];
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
        )
    };
    out
}

pub(crate) unsafe fn pg_merge_copy_key(
    ptr: *mut u8,
    in_grp: bool,
    key: Datum,
    key_len: i16,
) -> Result<(Datum, usize), SiftError> {
    unsafe {
        let ps = merge_ctx_ptrs(ptr);
        let _mcxt =
            sift_pg_base::pg::PgMcxtGuard::switch(if in_grp { ps[1].cast() } else { ps[0].cast() });
        let res = datum_copy(key, false, key_len);
        drop(_mcxt);
        res
    }
}

pub(crate) unsafe fn pg_merge_cmp_key(ptr: *mut u8, a: Datum, b: Datum) -> Result<i32, SiftError> {
    unsafe {
        let cmp_fn = merge_ctx_ptrs(ptr)[2];
        if cmp_fn.is_null() {
            Ok(0)
        } else {
            cmp2_c_coll(cmp_fn.cast(), a, b)
        }
    }
}

pub(crate) unsafe fn pg_merge_sort_begin(
    mut ptr: *mut u8,
    has_key: bool,
    key_type: Oid,
) -> Result<(), SiftError> {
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
) -> Result<(), SiftError> {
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

pub(crate) unsafe fn pg_merge_sort_perform(mut ptr: *mut u8) -> Result<(), SiftError> {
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
) -> Result<Option<(Datum, i32, *const u8, usize)>, SiftError> {
    let (mut key, mut mo, mut pay, mut pay_len, mut got) =
        (0usize, 0i32, ptr::null(), 0usize, false);
    unsafe {
        f2s_pg_merge_sort_io(
            ptr.cast(),
            false,
            has_key,
            &mut key,
            &mut mo,
            &mut pay,
            &mut pay_len,
            &mut got,
        )?;
    }
    Ok(got.then_some((key, mo, pay, pay_len)))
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
) -> Result<(u32, *const i64), SiftError> {
    unsafe {
        let n = scube_distinct(cube, d);
        let c = &*cube;
        let ids = c.dset[d as usize].as_ref().map_or(ptr::null(), |ds| ds.ids);
        Ok((n, ids))
    }
}

pub(crate) unsafe fn pg_merge_scube_init(
    dst: &mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
) -> Result<(), SiftError> {
    unsafe { scube_init(dst, shape) }
}

pub(crate) unsafe fn pg_merge_scube_dset_append(
    dst: *mut SiftScopeCubeAccC,
    d: u32,
    ids: *const i64,
    n: u32,
) -> Result<(), SiftError> {
    unsafe { scube_dset_append(dst, d, ids, n) };
    Ok(())
}

pub(crate) unsafe fn pg_merge_scube_merge(
    dst: &mut SiftScopeCubeAccC,
    src: &SiftScopeCubeAccC,
) -> Result<(), SiftError> {
    unsafe { scube_merge(dst, src) }
}

pub(crate) unsafe fn pg_merge_emit_cb(
    emit_fn: *const u8,
    arg: *mut PgCustomScanState,
    key: Datum,
    month: i32,
    cube: &mut SiftScopeCubeAccC,
    nkeys_out: *mut i64,
    nkeys: i64,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::guard::write_opt(nkeys_out, nkeys);
        let res = if emit_fn as usize == 1 {
            add_row(arg, cube, key as i64, month)
        } else {
            emit_row(arg, key, month, cube)
        };
        scube_free(cube);
        res
    }
}

pub(crate) unsafe fn pg_scope_pk_table_view(ext_p: *const CSiftScopeDimExt, j: i32) -> PkTableView {
    let je = unsafe { &*(&*ext_p).joins.add(j as usize) };
    PkTableView {
        n_out: je.n_out,
        pk_mask: je.pk_mask,
        pk_used: je.pk_used,
        pk_keys: je.pk_keys,
        pk_vals: je.pk_vals,
        pk_nulls: je.pk_nulls,
    }
}

pub(crate) unsafe fn pg_scope_dim_group_meta(
    sp_p: *const CScopeSpec,
    sc_p: *const HostScope,
    ext_p: *const CSiftScopeDimExt,
    s: i32,
) -> DimGroupMeta {
    unsafe {
        let sp = &*sp_p;
        let dg = &*sp.dim_groups.add(s as usize);
        let sv = ScopeViewBorrowed::from_scope(sc_p);
        let is_dict = sv
            .meta
            .is_some_and(|m| m.dim_desc[dg.dim as usize].kind == 1);
        let left_join = dg.join >= 0 && (*sp.dim_joins.add(dg.join as usize)).left;
        let (null_val, null_isnull) = if let Some(ex) = ext_p.as_ref() {
            if !ex.groups.is_null() {
                let g = &*ex.groups.add(s as usize);
                (g.null_val, g.null_isnull)
            } else {
                (0, true)
            }
        } else {
            (0, true)
        };
        DimGroupMeta {
            dim: dg.dim,
            join: dg.join,
            attr: dg.attr,
            left_join,
            is_dict,
            null_val,
            null_isnull,
        }
    }
}

pub(crate) unsafe fn pg_scope_eval_derived_dim(
    sc: *const HostScope,
    ext: &CSiftScopeDimExt,
    slot: i32,
    keys: *const i64,
    dim_slot: *const i32,
    inexact: &mut bool,
) -> Result<(Datum, bool), SiftError> {
    unsafe {
        let mut ds = [-1i32; SIFT_SCOPE_DIMS_CAP];
        ds.copy_from_slice(opt_slice(dim_slot, SIFT_SCOPE_DIMS_CAP));
        let mut inex = *inexact;
        let r = eval_derived_dim(sc, ext, slot as usize, keys, &ds, &mut inex);
        *inexact |= inex;
        r
    }
}

pub(crate) unsafe fn pg_scope_dim_group_datum(
    sp_p: *const CScopeSpec,
    sc: *const HostScope,
    s: i32,
    gkey: i64,
) -> Result<(Datum, bool), SiftError> {
    unsafe {
        let dg = &*(&*sp_p).dim_groups.add(s as usize);
        dim_input_datum(sc, dg.dim, dg.r#type, gkey)
    }
}

pub(crate) unsafe fn pg_scope_ext_group_hash(
    ext: *const CSiftScopeDimExt,
    s: i32,
    val: Datum,
) -> Result<u32, SiftError> {
    let g = unsafe { &*(&*ext).groups.add(s as usize) };
    unsafe { hash1_coll(g.hash.cast(), g.coll, val) }
}

pub(crate) unsafe fn pg_scope_ext_group_eq(
    ext: *const CSiftScopeDimExt,
    s: i32,
    a: Datum,
    b: Datum,
) -> Result<bool, SiftError> {
    let g = unsafe { &*(&*ext).groups.add(s as usize) };
    unsafe { eq2_coll(g.eq.cast(), g.coll, a, b) }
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
) -> Result<(), SiftError> {
    unsafe {
        let sp = &*sp_p;
        let ext = ext_p.as_ref();
        let ov_sl = crate::guard::opt_slice(ov, sp.ngroup_dims.max(0) as usize);
        let on_sl = crate::guard::opt_slice(on, sp.ngroup_dims.max(0) as usize);
        let aggs_sl = crate::guard::opt_slice(aggs, sp.naggs.max(0) as usize);
        emit_row_ext(
            arg, sp, sc, ext, shape, key, bucket, grain, gkey, ov_sl, on_sl, has_rows, aggs_sl,
        )
    }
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
) -> Result<bool, SiftError> {
    unsafe {
        let mut cb = |c: &SiftScopeCubeAccC, k: i64, bk: i32| add_row(add_arg, c, k, bk);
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
        );
        let st_inex = *inexact || inex;
        *inexact = st_inex;
        Ok(res? && !st_inex)
    }
}

pub(crate) unsafe fn pg_scope_key_months(
    sc: *mut HostScope,
    root: *const sift_abi::HostPlannerInfo,
    key: i64,
    q: *const CSiftScopeQueryNeeds,
    w: *const ScopeMonthWindowC,
    inexact: &mut bool,
) -> Result<(*mut i32, u32), SiftError> {
    unsafe {
        let mut inex = *inexact;
        let res = key_months(sc, root.cast(), key, &*q, w.as_ref(), &mut inex);
        *inexact |= inex;
        let ms = res?;
        if ms.is_empty() {
            Ok((ptr::null_mut(), 0))
        } else {
            let buf = pg_alloc(ms.len() * core::mem::size_of::<i32>(), false)?;
            sift_pg_base::guard::write_slice(buf.cast::<i32>(), ms.as_ref());
            Ok((buf.cast(), ms.len() as u32))
        }
    }
}

pub unsafe fn eval_derived_dim(
    sc: *const HostScope,
    ext: &CSiftScopeDimExt,
    slot: usize,
    keys: *const i64,
    dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
    inexact: &mut bool,
) -> Result<(Datum, bool), SiftError> {
    let dd = unsafe { &*ext.derived.add(slot) };
    let sv = unsafe { ScopeViewBorrowed::from_scope(sc) };
    let Some(m) = sv.meta else {
        *inexact = true;
        return Ok((0, true));
    };
    let n = dd.ninputs.max(0) as usize;
    unsafe { crate::scope::exec::run::pg::two_slot_op(dd.slot.cast(), -1, 0, 0)? };
    for &inp in unsafe { opt_slice(dd.inputs, n) } {
        let d = inp.dim as usize;
        let dv = unsafe { *keys.add(dim_slot[d] as usize) };
        if u32::from(m.dim_desc[d].kind) == 1
            && dv == sift_f2_agg::scope::merge_lookup::SIFT_SCOPE_DIM_DICT_UNSEEN
        {
            *inexact = true;
            return Ok((0, true));
        }
        let (val, isnull) = unsafe { dim_input_datum(sc, inp.dim, inp.in_type, dv)? };
        if !isnull {
            unsafe {
                crate::scope::exec::run::pg::two_slot_op(dd.slot.cast(), inp.dim, 0, val as i64)?
            };
        }
    }
    unsafe { crate::scope::exec::run::pg::two_slot_op(dd.slot.cast(), 0, 1, 0)? };
    let (mut res, isnull) =
        unsafe { crate::scope::exec::run::pg::eval_expr(dd.state.cast(), dd.ectx.cast())? };
    let grp = unsafe { &*ext.groups.add(slot) };
    if !isnull && !grp.typbyval {
        res = unsafe { datum_copy(res, false, grp.typlen)?.0 };
    }
    unsafe {
        crate::scope::exec::run::pg::reset_expression_context(dd.ectx.cast());
    }
    Ok((res, isnull))
}

#[inline]
pub fn sorted_has_i64(ptr: &[i64], n: i32, key: i64) -> bool {
    if ptr.is_empty() || n <= 0 {
        return false;
    }
    ptr.binary_search(&key).is_ok()
}

pub(crate) use crate::scope::exec::run::lookup::*;
pub(crate) use crate::scope::exec::run::read::*;
