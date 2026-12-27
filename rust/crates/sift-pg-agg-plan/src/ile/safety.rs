//! Rust implementation of `agg_exec_inset_safety.c` (`sort_raises`, `safety_rls`,
//! `safety_expr`, `safety`, `node_trivially_safe`, `indexed_expr`, `lut_subplan_ok`,
//! `initplan_ok`, and the `RaiseHost`/`TreeHost` implementation replacing
//! `sift_agg_safety_*` C callbacks).

use super::native;
use crate::abi::consts::RTE_RELATION;
use crate::ile::leaf;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_agg_exec::shared::fields;

use sift_abi::pg::{DATEOID, FIRST_NORMAL_OID, TEXTOID, VARHDRSZ};
use sift_agg_vexpr::agg_root::agg_json_value_type_safe as json_value_type_safe;
use sift_col_am::agg_heavy::tree::query_has_rls;
use sift_host::SiftError;

use crate::hooks::pg_op;
use crate::hooks::{
    agg_fn_raises, sift_rs_agg_float8_widened_fn, sift_rs_agg_winfunc_always_safe,
    sift_rs_rls_memo_evict, sift_rs_rls_memo_get, sift_rs_rls_memo_put,
};
use crate::ile_pg_entry;

use super::bounds::{int_const_in_impl, iso_date_cast_bounds_impl};
use super::safety_host::IleSafetyHost;
use crate::ile::pg::TAG_FUNCEXPR;
use crate::ile::pg::TAG_RANGETBLREF;
use crate::ile::pg::TAG_VAR;
use crate::ile::pg::expr_type;
use crate::ile::pg::list_append;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::node_tag;
use crate::ile::pg::ptr_u64;
use crate::ile::pg::u64_ptr;

const FRAMEOPTION_RANGE: u32 = 0x0000_0002;
const TYPTYPE_BASE: u64 = b'b' as u64;
const TYPTYPE_RANGE: u64 = b'r' as u64;
use crate::abi::consts::RLS_ENABLED;
const RLS_NONE: u64 = 0;

use crate::plan::consts::F_AVG_FLOAT4;
use crate::plan::consts::F_AVG_FLOAT8;
use crate::plan::consts::F_SUM_FLOAT8_OID as F_SUM_FLOAT8;
use crate::plan::consts::F_SUM_NUMERIC;
const F_AVG_NUMERIC: u32 = 2103;
const F_JSON_AGG: u32 = 3175;
const F_JSON_AGG_STRICT: u32 = 6276;

/* ---- 1. sort_raises ---- */

pub fn window_frame_raises_impl(
    fo: i32,
    s: *const c_void,
    e: *const c_void,
) -> Result<bool, SiftError> {
    let is_range = ((fo as u32) & FRAMEOPTION_RANGE) != 0;
    if !s.is_null() && (is_range || !int_const_in_impl(s.cast_mut(), 0, i64::MAX, false)?) {
        return Ok(true);
    }
    if !e.is_null() && (is_range || !int_const_in_impl(e.cast_mut(), 0, i64::MAX, false)?) {
        return Ok(true);
    }
    Ok(false)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_window_frame_raises(
    fo: c_int,
    s: *const c_void,
    e: *const c_void,
) -> bool {
    ile_pg_entry!(true, { window_frame_raises_impl(fo, s, e) })
}

fn builtin_scalar(typid: u32) -> Result<bool, SiftError> {
    let mut t = pg_op(6, u64::from(typid), 0, 3)? as u32;
    if t < FIRST_NORMAL_OID && leaf::type_kind(t)? == TYPTYPE_RANGE {
        t = leaf::range_subtype(t)? as u32;
    }
    Ok(t < FIRST_NORMAL_OID
        && leaf::type_kind(t)? == TYPTYPE_BASE
        && (pg_op(25, u64::from(t), 0, 7)? & 1) == 0)
}

fn cmp_raises(t: u32, sgc: *const c_void) -> Result<bool, SiftError> {
    let w = fields::sort_group(ptr_u64(sgc));
    Ok(!builtin_scalar(t)?
        || (w[0] as u32) >= FIRST_NORMAL_OID
        || (w[1] as u32) >= FIRST_NORMAL_OID)
}

pub fn cast_raises_impl(c: *const c_void) -> Result<bool, SiftError> {
    let w = native::coercion_raw(c as *mut _)?;
    let res_t = w[1] as u32;
    if res_t == DATEOID && iso_date_cast_bounds_impl(c)?.is_some() {
        return Ok(false);
    }
    Ok(res_t != TEXTOID || !builtin_scalar(expr_type(u64_ptr(w[0]))?)?)
}

pub unsafe fn agg_cast_raises(c: *const c_void) -> bool {
    ile_pg_entry!(true, { cast_raises_impl(c) })
}

pub fn sort_raises_impl(
    clauses: *mut sift_abi::PgList,
    tlist: *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    for i in 0..list_len(clauses.cast())? {
        let sgc = list_nth(clauses.cast(), i)?;
        let ex = u64_ptr::<c_void>(pg_op(24, ptr_u64(sgc), ptr_u64(tlist), 3)?);
        if cmp_raises(expr_type(ex)?, sgc)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_sort_raises(
    clauses: *mut sift_abi::PgList,
    tlist: *mut sift_abi::PgList,
) -> bool {
    ile_pg_entry!(true, { sort_raises_impl(clauses, tlist) })
}

fn set_op_sorts_raise(n: *const c_void) -> Result<bool, SiftError> {
    if n.is_null() || node_tag(n)? == TAG_RANGETBLREF {
        return Ok(false);
    }
    let w = fields::set_columns(ptr_u64(n));
    let ct = u64_ptr::<c_void>(w[0]);
    let gc = u64_ptr::<c_void>(w[1]);
    let nitems = list_len(ct)?.min(list_len(gc)?);
    for i in 0..nitems {
        let oid = crate::plan::host::client::list_oid(ct.cast(), i as i64) as u32;
        if cmp_raises(oid, list_nth(gc, i)?)? {
            return Ok(true);
        }
    }
    Ok(set_op_sorts_raise(u64_ptr(w[2]))? || set_op_sorts_raise(u64_ptr(w[3]))?)
}

pub fn query_sorts_raise_impl(q: *const c_void) -> Result<bool, SiftError> {
    let tl = u64_ptr::<c_void>(pg_op(21, ptr_u64(q), 0, 1)?);
    let wcs = u64_ptr::<c_void>(pg_op(21, ptr_u64(q), 0, 4)?);
    for i in 0..list_len(wcs)? {
        let wc = list_nth(wcs, i)?;
        let w = fields::window_clause(ptr_u64(wc));
        if window_frame_raises_impl(w[0] as u32 as i32, u64_ptr(w[1]), u64_ptr(w[2]))?
            || sort_raises_impl(u64_ptr(w[3]), tl.cast())?
            || sort_raises_impl(u64_ptr(w[4]), tl.cast())?
        {
            return Ok(true);
        }
    }
    let grp = u64_ptr::<c_void>(pg_op(21, ptr_u64(q), 0, 7)?);
    let dst = u64_ptr::<c_void>(pg_op(21, ptr_u64(q), 0, 5)?);
    let srt = u64_ptr::<c_void>(pg_op(21, ptr_u64(q), 0, 6)?);
    let sop = u64_ptr::<c_void>(fields::query(ptr_u64(q))[4]);
    Ok(sort_raises_impl(grp.cast(), tl.cast())?
        || sort_raises_impl(dst.cast(), tl.cast())?
        || sort_raises_impl(srt.cast(), tl.cast())?
        || set_op_sorts_raise(sop)?)
}

pub unsafe extern "C" fn agg_query_sorts_raise(q: *const c_void) -> bool {
    ile_pg_entry!(true, { query_sorts_raise_impl(q) })
}

pub fn aggref_raises_impl(a: *const c_void) -> Result<bool, SiftError> {
    let a0 = pg_op(16, ptr_u64(a), 0, 0)?;
    let fnoid = a0 as u32;
    let flags = pg_op(16, ptr_u64(a), 0, 3)?;
    let kind = flags & 0xff;
    let star = ((flags >> 8) & 1) != 0;
    let variadic = ((flags >> 9) & 1) != 0;
    let aw = fields::aggregate(ptr_u64(a));
    let args = u64_ptr::<c_void>(aw[3]);
    let arg = if list_len(args)? == 1 {
        u64_ptr::<c_void>(pg_op(18, ptr_u64(list_nth(args, 0)?), 0, 0)?)
    } else {
        ptr::null_mut()
    };
    if (kind != AGGKIND_NORMAL && aw[0] != 0)
        || sort_raises_impl(u64_ptr(aw[1]), args.cast())?
        || sort_raises_impl(u64_ptr(aw[2]), args.cast())?
    {
        return Ok(true);
    }
    if fnoid == F_AVG_FLOAT4 {
        return Ok(false);
    }
    if (fnoid == F_AVG_FLOAT8 || fnoid == F_SUM_FLOAT8)
        && !arg.is_null()
        && node_tag(arg)? == TAG_FUNCEXPR
        && sift_rs_agg_float8_widened_fn(pg_op(13, ptr_u64(arg), 0, 0)? as u32)
    {
        return Ok(false);
    }
    if fnoid == F_SUM_NUMERIC || fnoid == F_AVG_NUMERIC {
        return Ok(arg.is_null()
            || node_tag(arg)? != TAG_VAR
            || (pg_op(6, ptr_u64(arg), 0, 1)? as i64 as i32) < VARHDRSZ);
    }
    if (fnoid == F_JSON_AGG || fnoid == F_JSON_AGG_STRICT) && !variadic && !star && !args.is_null()
    {
        let n = list_len(args)?;
        let te0 = list_nth(args, 0)?;
        let mut one = (pg_op(18, ptr_u64(te0), 0, 1)? & 1) == 0;
        for i in 1..n {
            one &= (pg_op(18, ptr_u64(list_nth(args, i)?), 0, 1)? & 1) != 0;
        }
        let ex0 = u64_ptr::<c_void>(pg_op(18, ptr_u64(te0), 0, 0)?);
        return Ok(!one || !json_value_type_safe(expr_type(ex0)?, false));
    }
    Ok(agg_fn_raises(fnoid))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_aggref_raises(a: *const c_void) -> bool {
    ile_pg_entry!(true, { aggref_raises_impl(a) })
}

pub unsafe extern "C" fn agg_aggref_trans_raises(a: *const c_void) -> bool {
    ile_pg_entry!(true, {
        let fnoid = pg_op(16, ptr_u64(a), 0, 0)? as u32;
        if fnoid != F_SUM_NUMERIC && fnoid != F_AVG_NUMERIC {
            return aggref_raises_impl(a);
        }
        let kind = pg_op(16, ptr_u64(a), 0, 3)? & 0xff;
        let aw = fields::aggregate(ptr_u64(a));
        let args = u64_ptr::<c_void>(aw[3]);
        Ok(kind != AGGKIND_NORMAL
            || sort_raises_impl(u64_ptr(aw[1]), args.cast())?
            || sort_raises_impl(u64_ptr(aw[2]), args.cast())?)
    })
}

pub fn winfunc_raises_impl(w: *const c_void) -> Result<bool, SiftError> {
    let ww = fields::window_func(ptr_u64(w));
    let fid = ww[0] as u32;
    if sift_rs_agg_winfunc_always_safe(fid) {
        return Ok(false);
    }
    let args = u64_ptr::<c_void>(ww[2]);
    if (fid == F_JSON_AGG || fid == F_JSON_AGG_STRICT) && ww[1] == 0 && list_len(args)? == 1 {
        return Ok(!json_value_type_safe(expr_type(list_nth(args, 0)?)?, false));
    }
    Ok(agg_fn_raises(fid))
}

pub unsafe fn agg_winfunc_raises(w: *const c_void) -> bool {
    ile_pg_entry!(true, { winfunc_raises_impl(w) })
}

/* ---- 2. safety_rls ---- */

unsafe extern "C" fn rls_memo_cb(arg: *mut c_void) {
    sift_rs_rls_memo_evict(arg);
}

pub fn rte_has_rls_impl(
    q: *const c_void,
    rte: *const c_void,
    invoker_too: bool,
) -> Result<bool, SiftError> {
    if rte.is_null() {
        return Ok(true);
    }
    let rw = fields::rte(ptr_u64(rte));
    if (rw[2] & 1) != 0 || (rw[2] & 8) != 0 {
        return Ok(true);
    }
    if rw[0] != u64::from(RTE_RELATION) {
        return Ok(false);
    }
    let perm_idx = rw[3] as i32;
    let perms = u64_ptr::<c_void>(fields::query(ptr_u64(q))[2]);
    let owner = if perm_idx > 0 && perm_idx <= list_len(perms)? {
        leaf::check_user(perms, rte)?
    } else {
        0
    };
    if leaf::row_security(rw[1], owner)? == RLS_ENABLED as u64 {
        return Ok(true);
    }
    Ok(invoker_too && owner != 0 && leaf::row_security(rw[1], 0)? == RLS_ENABLED as u64)
}

pub unsafe extern "C" fn agg_query_rte_has_rls(q: *const c_void, rte: *const c_void) -> bool {
    ile_pg_entry!(true, { rte_has_rls_impl(q, rte, false) })
}

pub fn root_rte_has_rls_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rte: *const c_void,
) -> Result<bool, SiftError> {
    if root.is_null() {
        return Ok(true);
    }
    let parse = u64_ptr::<c_void>(fields::planner(ptr_u64(root))[1]);
    if parse.is_null() {
        return Ok(true);
    }
    rte_has_rls_impl(parse, rte, true)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_rte_has_rls(
    root: *mut sift_abi::HostPlannerInfo,
    rte: *const c_void,
) -> bool {
    ile_pg_entry!(true, { root_rte_has_rls_impl(root, rte) })
}

pub fn rel_security_ok_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    let rel_id = native::rel_info_raw(rel as *mut _)?[0];
    let rte = native::rte_ptr(root as *mut _, rel_id)?;
    let qsl = fields::planner(ptr_u64(root))[5];
    if root_rte_has_rls_impl(root, rte)? || qsl > 0 {
        return Ok(false);
    }
    let br = u64_ptr::<c_void>(native::rel_info_raw(rel as *mut _)?[6]);
    for i in 0..list_len(br)? {
        if fields::restriction(ptr_u64(list_nth(br, i)?))[0] > 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_rel_security_ok(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> bool {
    ile_pg_entry!(false, { rel_security_ok_impl(root, rel) })
}

pub fn query_has_rls_root_impl(root: *mut sift_abi::HostPlannerInfo) -> Result<bool, SiftError> {
    if root.is_null() {
        return Ok(true);
    }
    let parse = u64_ptr::<c_void>(fields::planner(ptr_u64(root))[1]);
    if parse.is_null() {
        return Ok(true);
    }
    let mut has = false;
    // SAFETY: `has` is writable.
    if unsafe { sift_rs_rls_memo_get(root.cast(), parse, &mut has) } {
        return Ok(has);
    }
    has = query_has_rls(&IleSafetyHost, ptr_u64(parse))?;
    leaf::memoize_rls(root, rls_memo_cb as *const () as usize as u64)?;
    sift_rs_rls_memo_put(root.cast(), parse, has);
    Ok(has)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_query_has_rls(root: *mut sift_abi::HostPlannerInfo) -> bool {
    ile_pg_entry!(true, { query_has_rls_root_impl(root) })
}

pub(crate) fn query_reads_rls_impl(q: *const c_void) -> Result<bool, SiftError> {
    query_has_rls(&IleSafetyHost, ptr_u64(q))
}

pub unsafe extern "C" fn agg_query_reads_rls(q: *const c_void) -> bool {
    ile_pg_entry!(true, { query_reads_rls_impl(q) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_relid_has_rls(relid: u32) -> bool {
    ile_pg_entry!(true, { relid_has_rls_impl(relid) })
}

pub(crate) fn relid_has_rls_impl(relid: u32) -> Result<bool, SiftError> {
    Ok(leaf::row_security(u64::from(relid), 0)? != RLS_NONE)
}

/* ---- 3. safety_expr & safety primitives ---- */

pub fn rinfos_may_raise_impl(rinfos: *const sift_abi::PgList) -> Result<bool, SiftError> {
    let mut r = false;
    for i in 0..list_len(rinfos.cast())? {
        let riw = native::restriction_raw((ptr_u64(list_nth(rinfos.cast(), i)?)) as *mut _)?;
        if (riw[6] & 1) == 0 && node_may_raise_impl(u64_ptr(riw[0]))? {
            r = true;
        }
    }
    Ok(r)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_rinfos_may_raise(rinfos: *const sift_abi::PgList) -> bool {
    ile_pg_entry!(true, { rinfos_may_raise_impl(rinfos) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_planned_qual_may_raise(
    root: *mut sift_abi::HostPlannerInfo,
    n: *mut c_void,
) -> bool {
    ile_pg_entry!(true, {
        planned_expr_may_raise_after_impl(root, n, ptr::null_mut())
    })
}

pub unsafe extern "C" fn agg_planned_rinfos_may_raise(
    root: *mut sift_abi::HostPlannerInfo,
    rinfos: *const sift_abi::PgList,
) -> bool {
    ile_pg_entry!(true, {
        let mut cl: *mut sift_abi::PgList = ptr::null_mut();
        for i in 0..list_len(rinfos.cast())? {
            let riw = native::restriction_raw((ptr_u64(list_nth(rinfos.cast(), i)?)) as *mut _)?;
            if (riw[6] & 1) == 0 {
                cl = list_append(cl, u64_ptr(riw[0]))?;
            }
        }
        Ok(!cl.is_null() && planned_expr_may_raise_after_impl(root, cl.cast(), ptr::null_mut())?)
    })
}

pub fn initplan_of_impl(
    root: *mut sift_abi::HostPlannerInfo,
    prm: *const c_void,
) -> Result<*mut c_void, SiftError> {
    let inits = u64_ptr::<c_void>(fields::planner(ptr_u64(root))[3]);
    let pid = ((pg_op(19, ptr_u64(prm), 0, 0)? >> 8) & 0xffff) as i16 as i32;
    for i in 0..list_len(inits)? {
        let sp = list_nth(inits, i)?;
        let set_p = fields::subplan(ptr_u64(sp))[7];
        if native::expression_bool(set_p, 9, pid as i64 as u64)? {
            return Ok(sp);
        }
    }
    Ok(ptr::null_mut())
}

pub use super::safety_pred::*;
use crate::abi::consts::AGGKIND_NORMAL;
