//! Rust implementation of `agg_exec_inset_bounds.c` (`agg/inset/bounds_host.c`
//! and `agg/exists_raise.c`), backed by `sift_col_am::bounds_eval` and
//! `sift_agg_vexpr::exists_raise_ops`.

use super::native;
use crate::plan::host::client::bitmap;
use core::ffi::{c_char, c_int, c_void};
use sift_pg_agg_exec::shared::fields;

use sift_abi::pg::{INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_agg_vexpr::ast::PgPtr;
use sift_agg_vexpr::exists_raise::ExistsDimSnap;
use sift_agg_vexpr::exists_raise::ExistsRaiseHost;
use sift_agg_vexpr::exists_raise::ExistsShapeSnap;
use sift_agg_vexpr::exists_raise::keyed_dim_may_raise;
use sift_col_am::bounds_eval::{
    date_in_range_depth, run_date_op_safe, run_extract_date_range, run_int_const_in,
    run_int_op_overflows, run_interval_day_bounds, run_iso_date_cast_bounds, run_time_in_range,
    ts_safe_depth,
};
use sift_host::SiftError;

use crate::guard::cstr_or_empty;
use crate::hooks::pg_op;
use crate::ile_pg_entry;
use crate::plan::abi::join::{CSiftAggElemRte, CSiftAggExistsTestDim, CSiftAggJoinShape};
use crate::plan::bridge::ast::{
    PgAstBridge, impl_lateral_keys_host_forward, impl_pg_ast_host_forward,
};

use super::safety::{planned_expr_may_raise_impl, planned_query_may_raise_impl};
use crate::ile::pg::TAG_CUSTOM_PATH;
use crate::ile::pg::TAG_NEST_PATH;
use crate::ile::pg::cstr_ref;
use crate::ile::pg::expr_type;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::node_tag;
use crate::ile::pg::nodes_equal;
use crate::ile::pg::ptr_u64;
use crate::ile::pg::u64_ptr;

const BOUNDS_EXISTS_TAG_MEMOIZE_PATH: i32 = 72;

use super::bounds::IleBoundsHost;
use crate::abi::consts::{BMS_SINGLETON, SAGG_E_RECORDSET};
use crate::abi::consts::{RTE_FUNCTION, RTE_VALUES};
pub fn int_op_overflows_impl(
    name: &str,
    args: *mut c_void,
    quals: *mut c_void,
    rtable: *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    let h = IleBoundsHost::new()?;
    run_int_op_overflows(&h, name, ptr_u64(args), ptr_u64(quals), ptr_u64(rtable))
}

pub unsafe fn agg_int_op_overflows(
    name: *const c_char,
    args: *mut c_void,
    quals: *mut c_void,
    rtable: *mut sift_abi::PgList,
) -> bool {
    ile_pg_entry!(true, {
        // SAFETY: `name` is a valid C string.
        let nm = unsafe { cstr_or_empty(name) };
        int_op_overflows_impl(nm, args, quals, rtable)
    })
}

pub fn int_const_in_impl(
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

pub fn series_raises_impl(args: *mut c_void) -> Result<bool, SiftError> {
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

pub unsafe fn agg_series_raises(args: *mut c_void) -> bool {
    ile_pg_entry!(true, { series_raises_impl(args) })
}

pub fn iso_date_cast_bounds_impl(c: *const c_void) -> Result<Option<(i32, i32, bool)>, SiftError> {
    let h = IleBoundsHost::new()?;
    run_iso_date_cast_bounds(&h, ptr_u64(c))
}

pub unsafe fn agg_iso_date_cast_bounds(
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
            sift_pg_base::guard::write_opt(has_date, any);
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

pub fn interval_day_bounds_impl(
    n: *mut c_void,
    rtable: *mut sift_abi::PgList,
    queries: *mut sift_abi::PgList,
) -> Result<Option<(i64, i64)>, SiftError> {
    let h = IleBoundsHost::new()?;
    run_interval_day_bounds(&h, ptr_u64(n), ptr_u64(rtable), ptr_u64(queries))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_interval_day_bounds(
    n: *mut c_void,
    rtable: *mut sift_abi::PgList,
    queries: *mut sift_abi::PgList,
    min_days: *mut i64,
    max_days: *mut i64,
) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: `min_days` and `max_days` are nullable or writable.
        Ok(unsafe {
            crate::ile::pg::write_opt_pair(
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
    rtable: *mut sift_abi::PgList,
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

pub fn time_in_range_impl(
    n: *mut c_void,
    lo_us: i64,
    hi_us: i64,
    allow_inf: bool,
    quals: *mut c_void,
    rtable: *mut sift_abi::PgList,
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

pub unsafe fn agg_time_in_range(
    n: *mut c_void,
    lo_us: i64,
    hi_us: i64,
    allow_inf: bool,
    quals: *mut c_void,
    rtable: *mut sift_abi::PgList,
) -> bool {
    ile_pg_entry!(false, {
        time_in_range_impl(n, lo_us, hi_us, allow_inf, quals, rtable)
    })
}

pub fn ts_arg_safe_in_quals_impl(
    ts_arg: *const c_void,
    quals: *mut c_void,
    rtable: *mut sift_abi::PgList,
    queries: *mut sift_abi::PgList,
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

pub unsafe fn agg_ts_arg_safe_in_quals(
    ts_arg: *const c_void,
    quals: *mut c_void,
    rtable: *mut sift_abi::PgList,
    queries: *mut sift_abi::PgList,
    check_hi: bool,
) -> bool {
    ile_pg_entry!(false, {
        ts_arg_safe_in_quals_impl(ts_arg, quals, rtable, queries, check_hi)
    })
}

pub fn extract_date_range_impl(
    args: *mut c_void,
    quals: *mut c_void,
    rtable: *mut sift_abi::PgList,
) -> Result<Option<(i64, i64)>, SiftError> {
    let h = IleBoundsHost::new()?;
    run_extract_date_range(&h, ptr_u64(args), ptr_u64(quals), ptr_u64(rtable))
}

pub unsafe fn agg_extract_date_range(
    args: *mut c_void,
    quals: *mut c_void,
    rtable: *mut sift_abi::PgList,
    lo: *mut i64,
    hi: *mut i64,
) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: `lo` and `hi` are nullable or writable.
        Ok(unsafe {
            crate::ile::pg::write_opt_pair(extract_date_range_impl(args, quals, rtable)?, lo, hi)
        })
    })
}

pub fn date_op_safe_impl(
    name: &str,
    args: *mut c_void,
    quals: *mut c_void,
    rtable: *mut sift_abi::PgList,
    queries: *mut sift_abi::PgList,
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

pub unsafe fn agg_date_op_safe(
    name: *const c_char,
    args: *mut c_void,
    quals: *mut c_void,
    rtable: *mut sift_abi::PgList,
    queries: *mut sift_abi::PgList,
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
    let ni = list_len(inner.names.cast())?;
    let no = list_len(outer.names.cast())?;
    for i in 0..ni {
        let iname = cstr_ref(
            native::string_value_ptr((ptr_u64(list_nth(inner.names.cast(), i)?)) as *mut _)?.cast(),
        );
        let itype = crate::plan::host::client::list_oid(inner.types, i as i64) as u32;
        if itype == TEXTOID || itype == JSONBOID {
            continue;
        }
        let mut found = false;
        for j in 0..no {
            let oname = cstr_ref(
                native::string_value_ptr((ptr_u64(list_nth(outer.names.cast(), j)?)) as *mut _)?
                    .cast(),
            );
            let otype = crate::plan::host::client::list_oid(outer.types, j as i64) as u32;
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
    let mut p = native::checked_ptr(
        2,
        keys_root,
        core::ptr::null_mut(),
        0,
        core::ptr::null_mut(),
    )?;
    while !p.is_null() {
        let w = native::checked_ptr(
            0,
            ptr_u64(p),
            core::ptr::null_mut(),
            0,
            core::ptr::null_mut(),
        )?;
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
    let npw = native::checked_raw(
        3,
        ptr_u64(p),
        core::ptr::null_mut(),
        0,
        core::ptr::null_mut(),
    )?;
    if npw[0] != 0 || npw[1] != 0 {
        return Ok(false);
    }
    let mut inn = u64_ptr::<c_void>(npw[2]);
    let outer = u64_ptr::<c_void>(npw[3]);
    while !inn.is_null() {
        if node_tag(inn)? == BOUNDS_EXISTS_TAG_MEMOIZE_PATH {
            inn = u64_ptr(
                native::checked_raw(
                    3,
                    ptr_u64(inn),
                    core::ptr::null_mut(),
                    0,
                    core::ptr::null_mut(),
                )?[0],
            );
            continue;
        }
        let w = native::checked_ptr(
            0,
            ptr_u64(inn),
            core::ptr::null_mut(),
            0,
            core::ptr::null_mut(),
        )?;
        if w.is_null() {
            break;
        }
        inn = w;
    }
    if inn.is_null() || outer.is_null() {
        return Ok(false);
    }
    let in_relids = native::checked_raw(
        3,
        ptr_u64(inn),
        core::ptr::null_mut(),
        0,
        core::ptr::null_mut(),
    )?[1];
    let out_relids = native::checked_raw(
        3,
        ptr_u64(outer),
        core::ptr::null_mut(),
        0,
        core::ptr::null_mut(),
    )?[1];
    if in_relids == 0 || out_relids == 0 {
        return Ok(false);
    }
    Ok(bitmap(u64_ptr(in_relids)).membership() == BMS_SINGLETON
        && native::bitmap_bool(in_relids, 1, u64::from(fn_rti))?
        && !native::bitmap_bool(out_relids, 1, u64::from(fn_rti))?)
}

struct IleExistsBridge(PgAstBridge);
impl_pg_ast_host_forward!(IleExistsBridge);
impl_lateral_keys_host_forward!(IleExistsBridge);

impl ExistsRaiseHost for IleExistsBridge {
    fn kld_subroots(
        &mut self,
        kld_subroot: PgPtr,
    ) -> Result<(PgPtr, PgPtr, PgPtr, PgPtr), SiftError> {
        let rw = fields::planner(kld_subroot);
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
        let s1 = fields::relation(ptr_u64(r1))[2];
        let s2 = fields::relation(ptr_u64(r2))[2];
        if s1 == 0 || s2 == 0 {
            return Ok((0, 0, 0, 0));
        }
        let s1_parse = fields::planner(s1)[1];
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
        native::may_raise_bool(keys_root as *mut _, u64::from(fn_rti), fn_rte as *mut _)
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
        native::checked_bool(
            4,
            root,
            fact as *mut _,
            arg,
            (ptr_u64(buf.as_ptr())) as *mut _,
        )
    }
    fn elem_last_in_keys_plan(&mut self, keys_root: PgPtr, fn_rti: u32) -> Result<bool, SiftError> {
        elem_last_in_keys_plan(keys_root, fn_rti)
    }
    fn exists_shape_snap(&mut self, root: PgPtr, sh: PgPtr) -> Result<ExistsShapeSnap, SiftError> {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
        unsafe {
            let s = &*u64_ptr::<CSiftAggJoinShape>(sh);
            let fact_relid = native::rel_info_raw(s.fact as *mut _)?[0] as u32;
            let elem_relid = if s.elem.is_null() {
                0
            } else {
                native::rel_info_raw(s.elem as *mut _)?[0] as u32
            };
            let mut same = false;
            if !s.semi && !s.elem.is_null() && !s.elem_left && !s.test_dims.is_null() {
                let td_len = list_len(s.test_dims.cast())?;
                if td_len > 0 {
                    let td =
                        &*list_nth(s.test_dims.cast(), td_len - 1)?.cast::<CSiftAggExistsTestDim>();
                    if !td.elem_rel.is_null() {
                        let td_relid = native::rel_info_raw(td.elem_rel as *mut _)?[0] as u32;
                        let er1 = native::rte_ptr(root as *mut _, u64::from(elem_relid))?;
                        let er2 = native::rte_ptr(root as *mut _, u64::from(td_relid))?;
                        let w1 = fields::rte(ptr_u64(er1));
                        let w2 = fields::rte(ptr_u64(er2));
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
                let ew = fields::relation(ptr_u64(s.elem));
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
            let vnos = native::varnos_ptr(root as *mut _, (ptr_u64(jd.probe[k])) as *mut _)?;
            if native::bitmap_bool(ptr_u64(vnos), 2, left_rels)? {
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
        if d.lateral || bitmap(u64_ptr(d.rels)).membership() != BMS_SINGLETON {
            return Ok(false);
        }
        let rti = bitmap(u64_ptr(d.rels)).next(-1) as u64;
        let rte = native::rte_ptr(root as *mut _, rti)?;
        let rw = fields::rte(ptr_u64(rte));
        if rw[0] != RTE_VALUES {
            return Ok(false);
        }
        let alias = native::rte_alias(ptr_u64(rte))?.cast::<c_char>();
        Ok(cstr_ref(alias) == Some("_sift_ub"))
    }
    fn is_test_dim_elem(&mut self, sh: PgPtr, rel: PgPtr) -> Result<bool, SiftError> {
        // SAFETY: `sh` points to `CSiftAggJoinShape`.
        let tds = unsafe { (*u64_ptr::<CSiftAggJoinShape>(sh)).test_dims };
        for i in 0..list_len(tds.cast())? {
            // SAFETY: element is `CSiftAggExistsTestDim`.
            let td = unsafe { &*list_nth(tds.cast(), i)?.cast::<CSiftAggExistsTestDim>() };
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
        let riw = native::restriction_raw(ri as *mut _)?;
        let is_this = this_sp != 0
            && (riw[0] == this_sp
                || native::checked(1, root, fact as *mut _, ri, core::ptr::null_mut())? == this_sp);
        let is_clone = (riw[6] & 8) != 0;
        let pushed = (riw[6] & 4) != 0;
        Ok((is_this || is_clone, pushed, is_this, riw[1]))
    }
    fn root_eq_classes(&mut self, root: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(native::planner_raw(root as *mut _)?[2])
    }
    fn ec_info(&mut self, ec: PgPtr) -> Result<(bool, PgPtr, PgPtr, bool, PgPtr), SiftError> {
        let w = native::equivalence_raw(ec as *mut _)?;
        Ok((w[0] != 0 || w[2] == 0, w[1], w[2], (w[5] & 2) != 0, w[3]))
    }
    fn em_info(&mut self, em: PgPtr) -> Result<(bool, PgPtr, PgPtr), SiftError> {
        let w = native::member_raw(em as *mut _)?;
        Ok((w[0] != 0, w[2], w[1]))
    }
    fn mark_outer_covered(&mut self, sh: PgPtr) -> Result<(), SiftError> {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
        unsafe {
            let s = &mut *u64_ptr::<CSiftAggJoinShape>(sh);
            if !s.semi && !s.test_dims.is_null() {
                let n = list_len(s.test_dims.cast())?;
                if n > 0 {
                    let td =
                        &mut *list_nth(s.test_dims.cast(), n - 1)?.cast::<CSiftAggExistsTestDim>();
                    td.outer_covered = true;
                }
            } else {
                s.outer_covered = true;
            }
            Ok(())
        }
    }
}

pub unsafe extern "C" fn sift_agg_keyed_dim_may_raise(
    root: *mut sift_abi::HostPlannerInfo,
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
