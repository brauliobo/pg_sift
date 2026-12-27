//! Rust port of `src/host_pg/agg_plan_unnest_jsonb.c`.
//!
//! Lateral `unnest` / `jsonb_to_recordset` / `jsonb_each*` / `jsonb_object_keys`
//! RTE recognition, leaf seeding, and element column resolution.

use crate::plan::unnest::host::requests;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID, VARCHAROID};
use sift_host::SiftError;

use crate::hooks::{sift_agg_leaf_holds, sift_agg_unnest_group_of, sift_agg_unnest_member_leaf};
use crate::plan::abi::join::CSiftAggElemRte;
use crate::plan::abi::unnest::{
    F_JSONB_ARRAY_ELEMENTS, F_JSONB_ARRAY_ELEMENTS_TEXT, F_JSONB_EACH, F_JSONB_EACH_TEXT,
    F_JSONB_OBJECT_KEYS, F_JSONB_TO_RECORDSET, PARAM_EXEC, RELOPT_BASEREL, RTE_FUNCTION,
    SAGG_E_PATH, SAGG_E_RECORDSET,
};
use crate::plan::common::{pg_call, pg_call_ret};
use crate::plan::consts::{
    F_JSONB_OBJECT_FIELD, F_UNNEST_ANYARRAY, SAGG_E_EACH, SAGG_E_EACH_TEXT, SAGG_E_OBJECT_KEYS,
    SAGG_E_UNNEST,
};
use crate::plan::unnest::elements::members_rte_inner;
use crate::plan::unnest::host::{
    TAG_SUBSCRIPTING, UNNEST_TAG_CONST as TAG_CONST, UNNEST_TAG_FUNCEXPR as TAG_FUNCEXPR,
    UNNEST_TAG_OPEXPR as TAG_OPEXPR, UNNEST_TAG_PARAM as TAG_PARAM, UNNEST_TAG_PHV as TAG_PHV,
    UNNEST_TAG_VAR as TAG_VAR, bms_equal, bms_is_empty, bms_make_singleton, cb_finish,
    check_stack_and_interrupts, expr_type, get_element_type, get_opcode, lappend, lappend_int,
    lappend_oid, list_len, list_nth, list_nth_int, list_nth_oid, make_string_cstr, mutator_recurse,
    node_inspect, pg_copy, pg_equal, pull_varnos, text_datum_to_cstr,
};
use crate::plan::unnest::host_plan::{agg_plan_view, rel_info, rte_fetch};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_agg_abi::agg::{CSiftAggXElem, SIFT_AGG_XELEM_COLS};

pub use crate::plan::unnest::jsonb_seed::{
    each_kind_slot_inner, each_value_inner, unnest_column_inner, unnest_doc_leaf_inner,
    unnest_elem_seed_inner, unnest_member_type_inner, unnest_seed_inner,
};
pub fn unnest_rte_inner(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut c_void,
    rel: *mut c_void,
    out: &mut CSiftAggElemRte,
) -> Result<bool, SiftError> {
    let mut rr = requests::RelationPaths::default();
    rr.arg0 = rel;
    if !rr.execute()?.arg2.is_null() {
        return Ok(false);
    }
    unnest_rte_joined_inner(root, fact, rel, out)
}

fn unwrap_unnulled_phv(mut e: *const c_void) -> Result<*const c_void, SiftError> {
    loop {
        if e.is_null() {
            return Ok(e);
        }
        let ni = node_inspect(e)?;
        if ni.tag != TAG_PHV || ni.i32s[0] != 0 || !bms_is_empty(ni.ptrs[1])? {
            return Ok(e);
        }
        check_stack_and_interrupts()?;
        e = ni.ptrs[0];
    }
}

fn field_key(e_in: *const c_void, doc: &mut *const c_void) -> Result<*const c_char, SiftError> {
    let e = unwrap_unnulled_phv(e_in)?;
    if e.is_null() {
        return Ok(ptr::null());
    }
    let ni = node_inspect(e)?;
    if ni.tag == TAG_SUBSCRIPTING {
        let mut jr = requests::PlanCosts::default();
        jr.arg0 = e.cast_mut();
        jr.i32s[0] = 0;
        let out = jr.execute()?;
        if out.u64s[0] == 0 {
            return Ok(ptr::null());
        }
        *doc = out.arg0;
        return Ok(out.arg1.cast());
    }
    if ni.tag != TAG_OPEXPR
        || get_opcode(ni.u32s[0])? != F_JSONB_OBJECT_FIELD
        || list_len(ni.ptrs[0])? != 2
    {
        return Ok(ptr::null());
    }
    let kn = node_inspect(list_nth(ni.ptrs[0], 1)?)?;
    if kn.tag != TAG_CONST || kn.i32s[2] != 0 || kn.u32s[0] != TEXTOID {
        return Ok(ptr::null());
    }
    *doc = unwrap_unnulled_phv(list_nth(ni.ptrs[0], 0)?)?;
    Ok(text_datum_to_cstr(kn.u64s[0])?)
}

pub fn unnest_rte_col_inner(
    rte: &mut CSiftAggElemRte,
    name: *const c_char,
    typid: u32,
    kind: bool,
) -> Result<c_int, SiftError> {
    // SAFETY: `name` is a valid NUL-terminated C string.
    let target = unsafe { CStr::from_ptr(name).to_bytes() };
    let n = list_len(rte.names.cast())?;
    for at in 0..n {
        let ns = node_inspect(list_nth(rte.names.cast(), at)?)?.cstr;
        // SAFETY: `ns` is a PG String node value.
        let cur = unsafe { CStr::from_ptr(ns).to_bytes() };
        let k = !rte.kinds.is_null() && list_nth_int(rte.kinds.cast(), at)? != 0;
        if cur == target && list_nth_oid(rte.types.cast(), at)? == typid && k == kind {
            return Ok(at);
        }
    }
    if n as usize == SIFT_AGG_XELEM_COLS {
        return Ok(-1);
    }
    rte.names = lappend(rte.names.cast(), make_string_cstr(name)?)?.cast();
    rte.types = lappend_oid(rte.types.cast(), typid)?.cast();
    rte.kinds = lappend_int(rte.kinds.cast(), i32::from(kind))?.cast();
    Ok(n)
}

pub fn unnest_array_rte_inner(
    array_in: *const c_void,
    out: &mut CSiftAggElemRte,
) -> Result<(), SiftError> {
    let array = unwrap_unnulled_phv(array_in)?;
    *out = CSiftAggElemRte::zeroed();
    out.r#fn = SAGG_E_PATH;
    out.array = array;
    out.base = array;
    out.elem = get_element_type(expr_type(array)?)?;
    out.key = field_key(array, &mut out.base)?;
    Ok(())
}

/// Exported C-ABI replacement for `sift_agg_unnest_array_rte`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/jsonb.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_unnest_array_rte(
    array: *const c_void,
    out: *mut CSiftAggElemRte,
) {
    pg_call(|| {
        // SAFETY: `out` is valid.
        unsafe { unnest_array_rte_inner(array, &mut *out) }
    });
}

pub fn unnest_rte_function_inner(
    rtf: *const c_void,
    v_in: *const c_void,
    out: &mut CSiftAggElemRte,
) -> Result<bool, SiftError> {
    let v = unwrap_unnulled_phv(v_in)?;
    if v.is_null() {
        return Ok(false);
    }
    let rt = node_inspect(rtf)?;
    let fe = node_inspect(rt.ptrs[0])?;
    let vartype = expr_type(v)?;
    *out = CSiftAggElemRte::zeroed();
    out.array = v;
    out.base = v;
    if fe.u32s[0] != F_UNNEST_ANYARRAY {
        out.key = field_key(v, &mut out.base)?;
    }
    if fe.u32s[0] == F_UNNEST_ANYARRAY {
        out.r#fn = SAGG_E_UNNEST;
        out.elem = get_element_type(vartype)?;
        return Ok(rt.i32s[0] == 1
            && fe.u32s[1] == out.elem
            && matches!(out.elem, TEXTOID | VARCHAROID | INT2OID | INT4OID | INT8OID));
    }
    if fe.u32s[0] == F_JSONB_ARRAY_ELEMENTS_TEXT {
        let mut r = requests::PlanAction::default();
        r.arg0 = rtf.cast_mut();
        r.arg1 = v.cast_mut();
        r.arg2 = core::ptr::from_mut(out).cast();
        return Ok(r.execute(49)?.u64s[0] != 0);
    }
    if fe.u32s[0] == F_JSONB_OBJECT_KEYS {
        out.r#fn = SAGG_E_OBJECT_KEYS;
        return Ok(vartype == JSONBOID && rt.i32s[0] == 1);
    }
    if fe.u32s[0] == F_JSONB_ARRAY_ELEMENTS {
        return members_rte_inner(rtf, v, out);
    }
    if fe.u32s[0] == F_JSONB_EACH || fe.u32s[0] == F_JSONB_EACH_TEXT {
        out.r#fn = if fe.u32s[0] == F_JSONB_EACH {
            SAGG_E_EACH
        } else {
            SAGG_E_EACH_TEXT
        };
        return Ok(vartype == JSONBOID && rt.i32s[0] == 2);
    }
    if fe.u32s[0] != F_JSONB_TO_RECORDSET
        || vartype != JSONBOID
        || rt.i32s[0] < 1
        || rt.i32s[0] as usize > SIFT_AGG_XELEM_COLS
    {
        return Ok(false);
    }
    out.r#fn = SAGG_E_RECORDSET;
    out.names = rt.ptrs[1].cast();
    for c in 0..rt.i32s[0] {
        let t = list_nth_oid(rt.ptrs[2], c)?;
        if list_nth_int(rt.ptrs[3], c)? != -1 {
            return Ok(false);
        }
        out.types = lappend_oid(out.types.cast(), t)?.cast();
    }
    Ok(true)
}

/// Exported C-ABI replacement for `sift_agg_unnest_rte_function`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/jsonb.h`.
pub unsafe fn sift_agg_unnest_rte_function(
    rtf: *const c_void,
    v: *const c_void,
    out: *mut CSiftAggElemRte,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: `out` is valid.
        unsafe { unnest_rte_function_inner(rtf, v, &mut *out) }
    })
}

pub fn unnest_array_ok_inner(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *const c_void,
    e: *const c_void,
) -> Result<bool, SiftError> {
    let mut fr = requests::RelationPaths::default();
    fr.arg0 = fact.cast_mut();
    let fact_id = fr.execute()?.i32s[0];
    let en = node_inspect(e)?;
    if en.tag == TAG_VAR {
        return Ok(en.i32s[0] == fact_id && en.i32s[2] == 0);
    }
    bms_equal(pull_varnos(root, e)?, bms_make_singleton(fact_id)?)
}

/// Exported C-ABI replacement for `sift_agg_unnest_array_ok`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/jsonb.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_unnest_array_ok(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *const c_void,
    e: *const c_void,
) -> bool {
    pg_call_ret(false, || unnest_array_ok_inner(root, fact, e))
}

pub fn unnest_rte_joined_inner(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut c_void,
    rel: *mut c_void,
    out: &mut CSiftAggElemRte,
) -> Result<bool, SiftError> {
    let ri = rel_info(rel)?;
    let fact_id = rel_info(fact)?.i32s[0];
    let rte = node_inspect(rte_fetch(root, ri.i32s[0] as u32)?)?;
    if ri.i32s[1] != RELOPT_BASEREL
        || rte.i32s[0] != RTE_FUNCTION
        || list_len(rte.ptrs[0])? != 1
        || !bms_equal(ri.arg1, bms_make_singleton(fact_id)?)?
    {
        return Ok(false);
    }
    let rtf_ptr = list_nth(rte.ptrs[0], 0)?;
    let rtf = node_inspect(rtf_ptr)?;
    let fe = node_inspect(rtf.ptrs[0])?;
    if fe.tag != TAG_FUNCEXPR || list_len(fe.ptrs[0])? != 1 {
        return Ok(false);
    }
    let arg = list_nth(fe.ptrs[0], 0)?;
    if !unnest_array_ok_inner(root, fact, arg)? || !unnest_rte_function_inner(rtf_ptr, arg, out)? {
        return Ok(false);
    }
    if rte.i32s[2] != 0 && out.r#fn == SAGG_E_UNNEST {
        return Ok(false);
    }
    out.ord_attno = if rte.i32s[2] != 0 { rtf.i32s[0] + 1 } else { 0 };
    Ok(true)
}

/// Exported C-ABI replacement for `sift_agg_unnest_rte_joined`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/jsonb.h`.
pub unsafe extern "C" fn sift_agg_unnest_rte_joined(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut c_void,
    rel: *mut c_void,
    out: *mut CSiftAggElemRte,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: `out` is valid.
        unsafe { unnest_rte_joined_inner(root, fact, rel, &mut *out) }
    })
}

#[repr(C)]
struct OuterTermsCtx {
    par_param: *mut c_void,
    args: *mut c_void,
    ok: bool,
}

unsafe extern "C" fn outer_terms_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let res = (|| -> Result<*mut c_void, SiftError> {
        if n.is_null() {
            return Ok(ptr::null_mut());
        }
        // SAFETY: `ctx` points to stack `OuterTermsCtx`.
        let c = unsafe { &mut *ctx.cast::<OuterTermsCtx>() };
        let ni = node_inspect(n)?;
        if ni.tag == TAG_PARAM {
            let np = list_len(c.par_param)?;
            for k in 0..np {
                let id = list_nth_int(c.par_param, k)?;
                if ni.i32s[0] == PARAM_EXEC && ni.i32s[1] == id {
                    return pg_copy(list_nth(c.args, k)?);
                }
            }
            c.ok = false;
            return Ok(n);
        }
        mutator_recurse(n, outer_terms_cb as *mut c_void, ctx)
    })();
    // SAFETY: `st` and `err` are valid C callback error slots.
    unsafe { cb_finish(res, n, st, err) }
}

pub fn unnest_exists_rte_inner(
    rte_ptr: *const c_void,
    sp_ptr: *const c_void,
    out: &mut CSiftAggElemRte,
) -> Result<bool, SiftError> {
    let rte = node_inspect(rte_ptr)?;
    if rte.i32s[0] != RTE_FUNCTION || rte.i32s[2] != 0 || list_len(rte.ptrs[0])? != 1 {
        return Ok(false);
    }
    let rtf_ptr = list_nth(rte.ptrs[0], 0)?;
    let rtf = node_inspect(rtf_ptr)?;
    let fe = node_inspect(rtf.ptrs[0])?;
    if fe.tag != TAG_FUNCEXPR || list_len(fe.ptrs[0])? != 1 {
        return Ok(false);
    }
    let sp = node_inspect(sp_ptr)?;
    let mut ctx = OuterTermsCtx {
        par_param: sp.ptrs[1],
        args: sp.ptrs[2],
        ok: true,
    };
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::zeroed();
    let arg0 = list_nth(fe.ptrs[0], 0)?;
    // SAFETY: `outer_terms_cb` uses `SIFT_HOST_TRY` leaves.
    let array = unsafe { outer_terms_cb(arg0, (&raw mut ctx).cast(), &mut st, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(crate::guard::err_from_buf(st, &eb));
    }
    Ok(ctx.ok && unnest_rte_function_inner(rtf_ptr, array, out)?)
}

/// Exported C-ABI replacement for `sift_agg_unnest_exists_rte`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/jsonb.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_unnest_exists_rte(
    rte: *const c_void,
    sp: *const c_void,
    out: *mut CSiftAggElemRte,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: `out` is valid.
        unsafe { unnest_exists_rte_inner(rte, sp, &mut *out) }
    })
}

pub unsafe fn seed_recordset(
    p: *mut c_void,
    e: &mut CSiftAggXElem,
    rte: &CSiftAggElemRte,
    key: *const c_char,
    att: c_int,
    names: &mut *mut c_void,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv.leaves` is valid.
    unsafe {
        let r = &*pv.leaves;
        if !*r.json.add(att as usize) {
            return Ok(false);
        }
        e.group_leaf = sift_agg_unnest_group_of(pv.leaves, att, key);
        if e.group_leaf < 0 {
            return Ok(false);
        }
        let first = *r.first.add(att as usize);
        let nleaves = *r.nleaves.add(att as usize);
        let cols = (*r.schema).cols;
        for i in first..first + nleaves {
            let d = &*cols.add(i as usize);
            if i32::from(d.attno) == att && i32::from(d.parent) == e.group_leaf && !d.path.is_null()
            {
                if CStr::from_ptr(d.path)
                    .to_bytes()
                    .windows(4)
                    .any(|w| w == b"#key")
                {
                    return Ok(false);
                }
            }
        }
        let n = list_len(rte.names.cast())?;
        for c in 0..n as usize {
            let s = node_inspect(list_nth(rte.names.cast(), c as i32)?)?.cstr;
            let leaf = sift_agg_unnest_member_leaf(pv.leaves, att, e.group_leaf, s);
            let t = list_nth_oid(rte.types.cast(), c as i32)?;
            let kind = !rte.kinds.is_null() && list_nth_int(rte.kinds.cast(), c as i32)? != 0;
            if leaf < 0 || (!kind && !sift_agg_leaf_holds(t, -1, cols.add(leaf as usize))) {
                return Ok(false);
            }
            e.col_leaf[c] = leaf;
            e.col_type[c] = t;
            e.col_kind[c] = kind;
            *names = lappend(*names, make_string_cstr(s)?)?;
        }
        e.ncols = n;
        Ok(true)
    }
}

fn array_column(ix: *const c_void, array: *const c_void, exprs: bool) -> Result<c_int, SiftError> {
    let mut r = requests::PathInfo::default();
    r.arg0 = ix.cast_mut();
    let info = r.execute()?;
    let ncols = info.i32s[0];
    let keys = info.arg0.cast::<i32>();
    let indexprs = info.arg1;
    let an = node_inspect(array)?;
    let mut k = 0;
    for i in 0..ncols {
        // SAFETY: `i < ncols`.
        let ik = unsafe { *keys.add(i as usize) };
        let matched = if ik != 0 {
            an.tag == TAG_VAR && ik == an.i32s[1]
        } else {
            exprs && an.tag != TAG_VAR && pg_equal(array, list_nth(indexprs, k)?)?
        };
        if matched {
            return Ok(i);
        }
        if ik == 0 {
            k += 1;
        }
    }
    Ok(-1)
}

pub unsafe fn rte_column(
    p: *mut c_void,
    rte: &CSiftAggElemRte,
    key_out: &mut *const c_char,
) -> Result<c_int, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv.index` is valid.
    unsafe {
        let exprs = pv.has_jsonb();
        let mut i = if !rte.key.is_null() {
            array_column(*pv.index, rte.base, exprs)?
        } else {
            -1
        };
        *key_out = rte.key;
        if i < 0 {
            i = array_column(*pv.index, rte.array, exprs)?;
            *key_out = ptr::null();
        }
        Ok(i)
    }
}

pub unsafe fn table_column(
    p: *mut c_void,
    rte: &CSiftAggElemRte,
    key_out: &mut *const c_char,
) -> Result<c_int, SiftError> {
    let pv = agg_plan_view(p)?;
    let vn = node_inspect(rte.base)?;
    *key_out = rte.key;
    // SAFETY: `pv.sch_natts` is valid.
    let natts = unsafe { *pv.sch_natts };
    if vn.tag == TAG_VAR && vn.i32s[1] > 0 && vn.i32s[1] <= natts {
        Ok(vn.i32s[1])
    } else {
        Ok(0)
    }
}
