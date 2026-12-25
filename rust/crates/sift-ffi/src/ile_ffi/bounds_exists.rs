//! Rust implementation of `agg_exec_inset_bounds.c` (`agg/inset/bounds_host.c`
//! and `agg/exists_raise.c`), backed by `sift_col_am::bounds_eval` and
//! `sift_agg_vexpr::exists_raise_ops`.

use core::ffi::{c_char, c_int, c_void};

use sift_abi::pg::{INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_agg_vexpr::ast_host::PgPtr;
use sift_agg_vexpr::exists_raise_ops::{
    ExistsDimSnap, ExistsRaiseHost, ExistsShapeSnap, keyed_dim_may_raise,
};
use sift_col_am::bounds_eval::{
    date_in_range_depth, run_date_op_safe, run_extract_date_range, run_int_const_in,
    run_int_op_overflows, run_interval_day_bounds, run_iso_date_cast_bounds, run_time_in_range,
    ts_safe_depth,
};
use sift_host::SiftError;

use crate::guard::cstr_or_empty;
use crate::ile_pg_entry;
use crate::r3_apc_ffi::join_abi::{CSiftAggElemRte, CSiftAggExistsTestDim, CSiftAggJoinShape};
use crate::r3_apv_ffi::ast_bridge::{
    PgAstBridge, impl_lateral_keys_host_forward, impl_pg_ast_host_forward,
};
use crate::r3_core_ffi::host_cb::pg_op;

use super::pg_leaf::{
    cstr_ref, expr_type, ile_op, ile_op_bool, ile_op_ptr, ile_op_raw, list_len, list_nth, node_tag,
    nodes_equal, ptr_u64, u64_ptr,
};
use super::safety::{planned_expr_may_raise_impl, planned_query_may_raise_impl};

const RTE_FUNCTION: u64 = 3;
const RTE_VALUES: u64 = 5;
const SAGG_E_RECORDSET: u32 = 1;
const BMS_SINGLETON: u64 = 1;
const TAG_CUSTOM_PATH: i32 = 76;
const TAG_NEST_PATH: i32 = 73;
const TAG_MEMOIZE_PATH: i32 = 72;

use super::bounds::IleBoundsHost;
pub(crate) fn int_op_overflows_impl(
    name: &str,
    args: *mut c_void,
    quals: *mut c_void,
    rtable: *mut c_void,
) -> Result<bool, SiftError> {
    let h = IleBoundsHost::new()?;
    run_int_op_overflows(&h, name, ptr_u64(args), ptr_u64(quals), ptr_u64(rtable))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_int_op_overflows(
    name: *const c_char,
    args: *mut c_void,
    quals: *mut c_void,
    rtable: *mut c_void,
) -> bool {
    ile_pg_entry!(true, {
        // SAFETY: `name` is a valid C string.
        let nm = unsafe { cstr_or_empty(name) };
        int_op_overflows_impl(nm, args, quals, rtable)
    })
}

pub(crate) fn int_const_in_impl(
    n: *mut c_void,
    lo: i64,
    hi: i64,
    null_ok: bool,
) -> Result<bool, SiftError> {
    let h = IleBoundsHost::new()?;
    run_int_const_in(&h, ptr_u64(n), lo, hi, null_ok)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_int_const_in(n: *mut c_void, lo: i64, hi: i64, null_ok: bool) -> bool {
    ile_pg_entry!(false, { int_const_in_impl(n, lo, hi, null_ok) })
}

pub(crate) fn series_raises_impl(args: *mut c_void) -> Result<bool, SiftError> {
    let t = expr_type(list_nth(args, 0)?)?;
    if t != INT4OID && t != INT8OID {
        return Ok(true);
    }
    if list_len(args)? != 3 {
        return Ok(false);
    }
    let step = list_nth(args, 2)?;
    Ok(!int_const_in_impl(step, 1, i64::MAX, false)?
        && !int_const_in_impl(step, i64::MIN, -1, false)?)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_series_raises(args: *mut c_void) -> bool {
    ile_pg_entry!(true, { series_raises_impl(args) })
}

pub(crate) fn iso_date_cast_bounds_impl(
    c: *const c_void,
) -> Result<Option<(i32, i32, bool)>, SiftError> {
    let h = IleBoundsHost::new()?;
    run_iso_date_cast_bounds(&h, ptr_u64(c))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_iso_date_cast_bounds(
    c: *const c_void,
    lo_out: *mut i32,
    hi_out: *mut i32,
    has_date: *mut bool,
) -> bool {
    ile_pg_entry!(false, {
        let Some((lo, hi, any)) = iso_date_cast_bounds_impl(c)? else {
            return Ok(false);
        };
        // SAFETY: out pointers are nullable or writable.
        unsafe {
            if !has_date.is_null() {
                *has_date = any;
            }
            if any && !lo_out.is_null() {
                *lo_out = lo;
            }
            if any && !hi_out.is_null() {
                *hi_out = hi;
            }
        }
        Ok(true)
    })
}

pub(crate) fn interval_day_bounds_impl(
    n: *mut c_void,
    rtable: *mut c_void,
    queries: *mut c_void,
) -> Result<Option<(i64, i64)>, SiftError> {
    let h = IleBoundsHost::new()?;
    run_interval_day_bounds(&h, ptr_u64(n), ptr_u64(rtable), ptr_u64(queries))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_interval_day_bounds(
    n: *mut c_void,
    rtable: *mut c_void,
    queries: *mut c_void,
    min_days: *mut i64,
    max_days: *mut i64,
) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: `min_days` and `max_days` are nullable or writable.
        Ok(unsafe {
            super::pg_leaf::write_opt_pair(
                interval_day_bounds_impl(n, rtable, queries)?,
                min_days,
                max_days,
            )
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_date_in_range(
    n: *mut c_void,
    lo: i32,
    hi: i32,
    allow_inf: bool,
    quals: *mut c_void,
    rtable: *mut c_void,
) -> bool {
    ile_pg_entry!(false, {
        let h = IleBoundsHost::new()?;
        date_in_range_depth(
            &h,
            ptr_u64(n),
            lo,
            hi,
            allow_inf,
            ptr_u64(quals),
            ptr_u64(rtable),
            0,
        )
    })
}

pub(crate) fn time_in_range_impl(
    n: *mut c_void,
    lo_us: i64,
    hi_us: i64,
    allow_inf: bool,
    quals: *mut c_void,
    rtable: *mut c_void,
) -> Result<bool, SiftError> {
    let h = IleBoundsHost::new()?;
    run_time_in_range(
        &h,
        ptr_u64(n),
        lo_us,
        hi_us,
        allow_inf,
        ptr_u64(quals),
        ptr_u64(rtable),
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_time_in_range(
    n: *mut c_void,
    lo_us: i64,
    hi_us: i64,
    allow_inf: bool,
    quals: *mut c_void,
    rtable: *mut c_void,
) -> bool {
    ile_pg_entry!(false, {
        time_in_range_impl(n, lo_us, hi_us, allow_inf, quals, rtable)
    })
}

pub(crate) fn ts_arg_safe_in_quals_impl(
    ts_arg: *const c_void,
    quals: *mut c_void,
    rtable: *mut c_void,
    queries: *mut c_void,
    check_hi: bool,
) -> Result<bool, SiftError> {
    let h = IleBoundsHost::new()?;
    ts_safe_depth(
        &h,
        ptr_u64(ts_arg),
        ptr_u64(quals),
        ptr_u64(rtable),
        ptr_u64(queries),
        check_hi,
        0,
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_ts_arg_safe_in_quals(
    ts_arg: *const c_void,
    quals: *mut c_void,
    rtable: *mut c_void,
    queries: *mut c_void,
    check_hi: bool,
) -> bool {
    ile_pg_entry!(false, {
        ts_arg_safe_in_quals_impl(ts_arg, quals, rtable, queries, check_hi)
    })
}

pub(crate) fn extract_date_range_impl(
    args: *mut c_void,
    quals: *mut c_void,
    rtable: *mut c_void,
) -> Result<Option<(i64, i64)>, SiftError> {
    let h = IleBoundsHost::new()?;
    run_extract_date_range(&h, ptr_u64(args), ptr_u64(quals), ptr_u64(rtable))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_extract_date_range(
    args: *mut c_void,
    quals: *mut c_void,
    rtable: *mut c_void,
    lo: *mut i64,
    hi: *mut i64,
) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: `lo` and `hi` are nullable or writable.
        Ok(unsafe {
            super::pg_leaf::write_opt_pair(extract_date_range_impl(args, quals, rtable)?, lo, hi)
        })
    })
}

pub(crate) fn date_op_safe_impl(
    name: &str,
    args: *mut c_void,
    quals: *mut c_void,
    rtable: *mut c_void,
    queries: *mut c_void,
    ignore_bc_trunc: bool,
) -> Result<bool, SiftError> {
    let h = IleBoundsHost::new()?;
    run_date_op_safe(
        &h,
        name,
        ptr_u64(args),
        ptr_u64(quals),
        ptr_u64(rtable),
        ptr_u64(queries),
        ignore_bc_trunc,
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_date_op_safe(
    name: *const c_char,
    args: *mut c_void,
    quals: *mut c_void,
    rtable: *mut c_void,
    queries: *mut c_void,
    ignore_bc_trunc: bool,
) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: `name` is a valid C string.
        let nm = unsafe { cstr_or_empty(name) };
        date_op_safe_impl(nm, args, quals, rtable, queries, ignore_bc_trunc)
    })
}

/* ---- 2. exists_raise (`sift_agg_keyed_dim_may_raise`) ---- */

fn same_srf_contract(outer: &CSiftAggElemRte, inner: &CSiftAggElemRte) -> Result<bool, SiftError> {
    if outer.r#fn != inner.r#fn || !nodes_equal(outer.array, inner.array)? {
        return Ok(false);
    }
    if outer.r#fn != SAGG_E_RECORDSET {
        return Ok(true);
    }
    let ni = list_len(inner.names)?;
    let no = list_len(outer.names)?;
    for i in 0..ni {
        let iname = cstr_ref(ile_op_ptr(14, &[ptr_u64(list_nth(inner.names, i)?)])?.cast());
        let itype = ile_op(38, &[ptr_u64(inner.types), 10, i as u64])? as u32;
        if itype == TEXTOID || itype == JSONBOID {
            continue;
        }
        let mut found = false;
        for j in 0..no {
            let oname = cstr_ref(ile_op_ptr(14, &[ptr_u64(list_nth(outer.names, j)?)])?.cast());
            let otype = ile_op(38, &[ptr_u64(outer.types), 10, j as u64])? as u32;
            if oname == iname && otype == itype {
                found = true;
                break;
            }
        }
        if !found {
            return Ok(false);
        }
    }
    Ok(true)
}

fn elem_last_in_keys_plan(keys_root: PgPtr, fn_rti: u32) -> Result<bool, SiftError> {
    let mut p = ile_op_ptr(222, &[2, keys_root])?;
    while !p.is_null() {
        let w = ile_op_ptr(222, &[0, ptr_u64(p)])?;
        if w.is_null() {
            break;
        }
        p = w;
    }
    if !p.is_null() && node_tag(p)? == TAG_CUSTOM_PATH {
        return Ok(true);
    }
    if p.is_null() || node_tag(p)? != TAG_NEST_PATH {
        return Ok(false);
    }
    let npw = ile_op_raw(222, &[3, ptr_u64(p)])?;
    if npw[0] != 0 || npw[1] != 0 {
        return Ok(false);
    }
    let mut inn = u64_ptr::<c_void>(npw[2]);
    let outer = u64_ptr::<c_void>(npw[3]);
    while !inn.is_null() {
        if node_tag(inn)? == TAG_MEMOIZE_PATH {
            inn = u64_ptr(ile_op_raw(222, &[3, ptr_u64(inn)])?[0]);
            continue;
        }
        let w = ile_op_ptr(222, &[0, ptr_u64(inn)])?;
        if w.is_null() {
            break;
        }
        inn = w;
    }
    if inn.is_null() || outer.is_null() {
        return Ok(false);
    }
    let in_relids = ile_op_raw(222, &[3, ptr_u64(inn)])?[1];
    let out_relids = ile_op_raw(222, &[3, ptr_u64(outer)])?[1];
    if in_relids == 0 || out_relids == 0 {
        return Ok(false);
    }
    Ok(ile_op(23, &[in_relids, 0])? == BMS_SINGLETON
        && ile_op_bool(23, &[in_relids, 1, u64::from(fn_rti)])?
        && !ile_op_bool(23, &[out_relids, 1, u64::from(fn_rti)])?)
}

struct IleExistsBridge(PgAstBridge);
impl_pg_ast_host_forward!(IleExistsBridge);
impl_lateral_keys_host_forward!(IleExistsBridge);

impl ExistsRaiseHost for IleExistsBridge {
    fn kld_subroots(
        &mut self,
        kld_subroot: PgPtr,
    ) -> Result<(PgPtr, PgPtr, PgPtr, PgPtr), SiftError> {
        let rw = ile_op_raw(37, &[kld_subroot, 18])?;
        if (rw[7] as i32) < 3 {
            return Ok((0, 0, 0, 0));
        }
        // SAFETY: `simple_rel_array` has at least 3 slots.
        let (r1, r2) = unsafe {
            let arr = u64_ptr::<*mut c_void>(rw[6]);
            (*arr.add(1), *arr.add(2))
        };
        if r1.is_null() || r2.is_null() {
            return Ok((0, 0, 0, 0));
        }
        let s1 = ile_op_raw(37, &[ptr_u64(r1), 22])?[2];
        let s2 = ile_op_raw(37, &[ptr_u64(r2), 22])?[2];
        if s1 == 0 || s2 == 0 {
            return Ok((0, 0, 0, 0));
        }
        let s1_parse = ile_op_raw(37, &[s1, 18])?[1];
        let kld_tl = pg_op(21, rw[1], 0, 1)?;
        Ok((s1, s2, s1_parse, kld_tl))
    }
    fn planned_query_raises(&mut self, subroot: PgPtr) -> Result<bool, SiftError> {
        planned_query_may_raise_impl(u64_ptr(subroot))
    }
    fn planned_expr_raises(&mut self, subroot: PgPtr, node: PgPtr) -> Result<bool, SiftError> {
        planned_expr_may_raise_impl(u64_ptr(subroot), u64_ptr(node))
    }
    fn keys_copy_without_fn_raises(
        &mut self,
        keys_root: PgPtr,
        fn_rti: u32,
        fn_rte: PgPtr,
    ) -> Result<bool, SiftError> {
        ile_op_bool(222, &[5, keys_root, u64::from(fn_rti), fn_rte])
    }
    fn expr_typeof_checked(
        &mut self,
        root: PgPtr,
        fact: PgPtr,
        arg: PgPtr,
        want: &str,
    ) -> Result<bool, SiftError> {
        let mut buf = Vec::with_capacity(want.len() + 1);
        buf.extend_from_slice(want.as_bytes());
        buf.push(0);
        ile_op_bool(222, &[4, root, fact, arg, ptr_u64(buf.as_ptr())])
    }
    fn elem_last_in_keys_plan(&mut self, keys_root: PgPtr, fn_rti: u32) -> Result<bool, SiftError> {
        elem_last_in_keys_plan(keys_root, fn_rti)
    }
    fn exists_shape_snap(&mut self, root: PgPtr, sh: PgPtr) -> Result<ExistsShapeSnap, SiftError> {
        // SAFETY: `sh` points to `CSiftAggJoinShape`.
        let s = unsafe { &*u64_ptr::<CSiftAggJoinShape>(sh) };
        let fact_relid = ile_op_raw(204, &[ptr_u64(s.fact)])?[0] as u32;
        let elem_relid = if s.elem.is_null() {
            0
        } else {
            ile_op_raw(204, &[ptr_u64(s.elem)])?[0] as u32
        };
        let mut same = false;
        if !s.semi && !s.elem.is_null() && !s.elem_left && !s.test_dims.is_null() {
            let td_len = list_len(s.test_dims)?;
            if td_len > 0 {
                // SAFETY: last element of `test_dims` is `CSiftAggExistsTestDim`.
                let td =
                    unsafe { &*list_nth(s.test_dims, td_len - 1)?.cast::<CSiftAggExistsTestDim>() };
                if !td.elem_rel.is_null() {
                    let td_relid = ile_op_raw(204, &[ptr_u64(td.elem_rel)])?[0] as u32;
                    let er1 = ile_op_ptr(207, &[root, u64::from(elem_relid)])?;
                    let er2 = ile_op_ptr(207, &[root, u64::from(td_relid)])?;
                    let w1 = ile_op_raw(37, &[ptr_u64(er1), 16])?;
                    let w2 = ile_op_raw(37, &[ptr_u64(er2), 16])?;
                    if w1[0] == RTE_FUNCTION
                        && w2[0] == RTE_FUNCTION
                        && ((w1[2] >> 16) & 1) == ((w2[2] >> 16) & 1)
                    {
                        same = same_srf_contract(&s.rte, &td.rte)?;
                    }
                }
            }
        }
        let elem_has_quals = if s.elem.is_null() {
            false
        } else {
            let ew = ile_op_raw(37, &[ptr_u64(s.elem), 22])?;
            ew[4] != 0 || ew[5] != 0
        };
        Ok(ExistsShapeSnap {
            fact: ptr_u64(s.fact),
            fact_relid,
            elem: ptr_u64(s.elem),
            elem_relid,
            semi: s.semi,
            elem_left: s.elem_left,
            has_splits: !s.splits.is_null(),
            has_test_dims: !s.test_dims.is_null(),
            same_srf: same,
            elem_has_quals,
            nmain: s.nmain as usize,
            resid: ptr_u64(s.resid),
        })
    }
    fn exists_dim_snap(&mut self, sh: PgPtr, d: usize) -> Result<ExistsDimSnap, SiftError> {
        // SAFETY: `sh` points to `CSiftAggJoinShape`.
        let jd = unsafe { &(*u64_ptr::<CSiftAggJoinShape>(sh)).dim[d] };
        Ok(ExistsDimSnap {
            rels: ptr_u64(jd.rels),
            mode: jd.mode as i32,
            lateral: jd.lateral,
            closing: jd.closing,
            on: ptr_u64(jd.on),
            nkeys: jd.nkeys as usize,
        })
    }
    fn dim_probe_overlaps(
        &mut self,
        root: PgPtr,
        sh: PgPtr,
        d: usize,
        left_rels: PgPtr,
    ) -> Result<bool, SiftError> {
        // SAFETY: `sh` points to `CSiftAggJoinShape`.
        let jd = unsafe { &(*u64_ptr::<CSiftAggJoinShape>(sh)).dim[d] };
        for k in 0..(jd.nkeys.max(0) as usize) {
            let vnos = ile_op_ptr(26, &[root, ptr_u64(jd.probe[k])])?;
            if ile_op_bool(23, &[ptr_u64(vnos), 2, left_rels])? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn is_union_collapse_values(
        &mut self,
        root: PgPtr,
        d: &ExistsDimSnap,
    ) -> Result<bool, SiftError> {
        if d.lateral || ile_op(23, &[d.rels, 0])? != BMS_SINGLETON {
            return Ok(false);
        }
        let rti = ile_op(23, &[d.rels, 4, (-1i64) as u64])?;
        let rte = ile_op_ptr(207, &[root, rti])?;
        let rw = ile_op_raw(37, &[ptr_u64(rte), 16])?;
        if rw[0] != RTE_VALUES {
            return Ok(false);
        }
        let alias = ile_op_ptr(39, &[ptr_u64(rte), 6])?.cast::<c_char>();
        Ok(cstr_ref(alias) == Some("_sift_ub"))
    }
    fn is_test_dim_elem(&mut self, sh: PgPtr, rel: PgPtr) -> Result<bool, SiftError> {
        // SAFETY: `sh` points to `CSiftAggJoinShape`.
        let tds = unsafe { (*u64_ptr::<CSiftAggJoinShape>(sh)).test_dims };
        for i in 0..list_len(tds)? {
            // SAFETY: element is `CSiftAggExistsTestDim`.
            let td = unsafe { &*list_nth(tds, i)?.cast::<CSiftAggExistsTestDim>() };
            if ptr_u64(td.elem_rel) == rel {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn ri_extra(
        &mut self,
        root: PgPtr,
        fact: PgPtr,
        ri: PgPtr,
        this_sp: PgPtr,
    ) -> Result<(bool, bool, bool, PgPtr), SiftError> {
        let riw = ile_op_raw(19, &[ri])?;
        let is_this =
            this_sp != 0 && (riw[0] == this_sp || ile_op(222, &[1, root, fact, ri])? == this_sp);
        let is_clone = (riw[6] & 8) != 0;
        let pushed = (riw[6] & 4) != 0;
        Ok((is_this || is_clone, pushed, is_this, riw[1]))
    }
    fn root_eq_classes(&mut self, root: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(ile_op_raw(206, &[root])?[2])
    }
    fn ec_info(&mut self, ec: PgPtr) -> Result<(bool, PgPtr, PgPtr, bool, PgPtr), SiftError> {
        let w = ile_op_raw(20, &[ec])?;
        Ok((w[0] != 0 || w[2] == 0, w[1], w[2], (w[5] & 2) != 0, w[3]))
    }
    fn em_info(&mut self, em: PgPtr) -> Result<(bool, PgPtr, PgPtr), SiftError> {
        let w = ile_op_raw(21, &[em])?;
        Ok((w[0] != 0, w[2], w[1]))
    }
    fn mark_outer_covered(&mut self, sh: PgPtr) -> Result<(), SiftError> {
        // SAFETY: `sh` points to mutable `CSiftAggJoinShape`.
        let s = unsafe { &mut *u64_ptr::<CSiftAggJoinShape>(sh) };
        if !s.semi && !s.test_dims.is_null() {
            let n = list_len(s.test_dims)?;
            if n > 0 {
                // SAFETY: last element is `CSiftAggExistsTestDim`.
                let td =
                    unsafe { &mut *list_nth(s.test_dims, n - 1)?.cast::<CSiftAggExistsTestDim>() };
                td.outer_covered = true;
            }
        } else {
            s.outer_covered = true;
        }
        Ok(())
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_keyed_dim_may_raise(
    root: *mut c_void,
    sh: *mut c_void,
    at: c_int,
    rels: *const c_void,
    kld_subroot: *mut c_void,
    this_sp: *const c_void,
    outer_resid_len: c_int,
) -> bool {
    ile_pg_entry!(true, {
        let mut h = IleExistsBridge(PgAstBridge);
        keyed_dim_may_raise(
            &mut h,
            ptr_u64(root),
            ptr_u64(sh),
            at.max(0) as usize,
            ptr_u64(rels),
            ptr_u64(kld_subroot),
            ptr_u64(this_sp),
            outer_resid_len.max(0) as usize,
        )
    })
}
