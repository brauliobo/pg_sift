//! Rust port of `src/host_pg/agg_plan_unnest_path.c`.
//!
//! Jsonpath filters, JSONB containment (`@>`/`<@`), and key-existence (`?`/`?|`/`?&`)
//! compiled to element predicates and CNF clauses via `sift_agg_exec::unnest_path`.

use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::pg::{BOOLOID, INT8OID, JSONBOID, TEXTOID};
use sift_host::SiftError;

use crate::agg::plan::abi::unnest::{
    DEFAULT_COLLATION_OID, F_JSONB_CONTAINED, F_JSONB_CONTAINS, F_JSONB_EXISTS, F_JSONB_EXISTS_ALL,
    F_JSONB_EXISTS_ANY, F_JSONB_PATH_EXISTS, F_JSONB_PATH_EXISTS_OPR, JBV_BINARY, JBV_NUMERIC,
    JBV_STRING, SAGG_E_ELEMS_INT, SAGG_E_ELEMS_TEXT, SAGG_E_PATH, SAGG_E_UNNEST, SIFT_AGG_XPARTS,
    UN_JPI_ANY_ARRAY, UN_JPI_KEY, UN_JPI_ROOT, WJB_ELEM, WJB_END_OBJECT, WJB_KEY, WJB_VALUE,
};
use crate::agg::plan::common::pg_call_ret;
use crate::agg::plan::unnest::elements::{array_test_array_inner, array_test_call_inner};
use crate::agg::plan::unnest::host::{
    SiftUnPgReq, TAG_CONST, TAG_FUNCEXPR, TAG_OPEXPR, cat_op, exec_op, func_args, get_commutator,
    get_opcode, jb_iter_init, jb_iter_next, lappend, list_nth, make_const, make_opclause,
    node_inspect, pg_copy, strip_relabel,
};

pub(crate) use crate::agg::plan::unnest::path_filter::{
    unnest_cmp_pred_inner, unnest_path_quals_inner,
};
pub(crate) const PATH_CNF_CLAUSES: usize = 32;
pub(crate) const PATH_CNF_TERMS: usize = 16;
pub(crate) const PATH_AST_MAX_NODES: usize = 256;
pub(crate) const PATH_AST_MAX_ATOMS: usize = 128;

pub(crate) fn call_func(e: *const c_void) -> Result<u32, SiftError> {
    let ni = node_inspect(e)?;
    if ni.tag == TAG_FUNCEXPR {
        Ok(ni.u32s[0])
    } else if ni.tag == TAG_OPEXPR {
        get_opcode(ni.u32s[0])
    } else {
        Ok(0)
    }
}

pub(crate) fn exists_call(fid: u32) -> bool {
    fid == F_JSONB_EXISTS || fid == F_JSONB_EXISTS_ANY || fid == F_JSONB_EXISTS_ALL
}

pub(crate) fn contains_call(fid: u32) -> bool {
    fid == F_JSONB_CONTAINS || fid == F_JSONB_CONTAINED
}

pub(crate) fn pattern_array(e: *const c_void) -> Result<Option<(*mut c_void, i32)>, SiftError> {
    let args = func_args(e)?;
    let fid = call_func(e)?;
    let rhs = strip_relabel(list_nth(args, i32::from(fid != F_JSONB_CONTAINED))?)?;
    let rn = node_inspect(rhs)?;
    if rn.tag != TAG_CONST || rn.i32s[2] != 0 {
        return Ok(None);
    }
    let mut jr = SiftUnPgReq::default();
    jr.i32s[0] = 0;
    jr.u64s[0] = rn.u64s[0];
    let ji = exec_op(9, jr)?;
    if (ji.u32s[0] & 1) != 0 && (ji.u32s[0] & 4) == 0 && ji.i32s[0] > 0 {
        Ok(Some((ji.p[0], ji.i32s[0])))
    } else {
        Ok(None)
    }
}

pub(crate) fn unnest_path_call_inner(e: *const c_void, table: bool) -> Result<bool, SiftError> {
    let fid = call_func(e)?;
    if fid == F_JSONB_PATH_EXISTS || fid == F_JSONB_PATH_EXISTS_OPR || exists_call(fid) {
        return Ok(true);
    }
    if contains_call(fid) && (table || pattern_array(e)?.is_some()) {
        return Ok(true);
    }
    Ok(!table && array_test_call_inner(e)?)
}

pub(crate) fn numeric_int(num: *mut c_void) -> Result<Option<i64>, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 2;
    r.p[0] = num;
    let out = exec_op(4, r)?;
    if out.u64s[0] != 0 {
        Ok(Some(out.i64s[0]))
    } else {
        Ok(None)
    }
}

pub(crate) fn pattern_scalars(e: *const c_void, want_type: i32) -> Result<*mut c_void, SiftError> {
    if !contains_call(call_func(e)?) {
        return Ok(ptr::null_mut());
    }
    let Some((arr, sz)) = pattern_array(e)? else {
        return Ok(ptr::null_mut());
    };
    if sz as usize > SIFT_AGG_XPARTS {
        return Ok(ptr::null_mut());
    }
    let mut it = jb_iter_init(arr)?;
    // skip WJB_BEGIN_ARRAY
    it = jb_iter_next(it, ptr::null_mut(), true)?.p[0];
    let mut seen_str: Vec<Vec<u8>> = Vec::new();
    let mut seen_int: Vec<i64> = Vec::new();
    let mut out = ptr::null_mut();
    loop {
        let step = jb_iter_next(it, ptr::null_mut(), true)?;
        it = step.p[0];
        if step.i32s[0] != WJB_ELEM {
            break;
        }
        if step.i32s[1] != want_type {
            return Ok(ptr::null_mut());
        }
        if want_type == JBV_STRING {
            // SAFETY: `step.p[1]` points to `step.i32s[2]` bytes.
            let sl = unsafe {
                core::slice::from_raw_parts(step.p[1].cast::<u8>(), step.i32s[2] as usize)
            };
            if seen_str.iter().any(|s| s.as_slice() == sl) {
                continue;
            }
            seen_str.push(sl.to_vec());
            let mut tr = SiftUnPgReq::default();
            tr.i32s[0] = 3;
            tr.i32s[1] = step.i32s[2];
            tr.p[0] = step.p[1];
            out = lappend(out, exec_op(3, tr)?.p[0])?;
        } else {
            let Some(iv) = numeric_int(step.p[1])? else {
                return Ok(ptr::null_mut());
            };
            if seen_int.contains(&iv) {
                continue;
            }
            seen_int.push(iv);
            let mc = make_const(INT8OID, -1, 0, 8, iv as u64, false, true)?;
            out = lappend(out, mc)?;
        }
    }
    Ok(out)
}

pub(crate) fn unnest_path_fn_inner(e: *const c_void) -> Result<u32, SiftError> {
    if array_test_call_inner(e)? {
        return Ok(SAGG_E_UNNEST);
    }
    if exists_call(call_func(e)?) || !pattern_scalars(e, JBV_STRING)?.is_null() {
        return Ok(SAGG_E_ELEMS_TEXT);
    }
    if !pattern_scalars(e, JBV_NUMERIC)?.is_null() {
        Ok(SAGG_E_ELEMS_INT)
    } else {
        Ok(SAGG_E_PATH)
    }
}

pub(crate) fn jpi_size() -> Result<usize, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 11;
    Ok(exec_op(10, r)?.u64s[0] as usize)
}

pub(crate) fn path_head(
    jp: *mut c_void,
    any_buf: &mut [u8],
    key_out: &mut *mut c_char,
) -> Result<bool, SiftError> {
    let mut root_buf = vec![0u8; any_buf.len()];
    let mut r1 = SiftUnPgReq::default();
    r1.i32s[0] = 1;
    r1.p[0] = jp;
    r1.p[1] = root_buf.as_mut_ptr().cast();
    let rt = exec_op(10, r1)?.i32s[0];
    *key_out = ptr::null_mut();
    if rt != UN_JPI_ROOT {
        return Ok(false);
    }
    let mut r2 = SiftUnPgReq::default();
    r2.i32s[0] = 2;
    r2.p[0] = root_buf.as_mut_ptr().cast();
    r2.p[1] = any_buf.as_mut_ptr().cast();
    let o2 = exec_op(10, r2)?;
    if o2.u64s[0] == 0 {
        return Ok(false);
    }
    let mut cur_t = o2.i32s[0];
    if cur_t == UN_JPI_KEY {
        let mut sr = SiftUnPgReq::default();
        sr.i32s[0] = 6;
        sr.p[0] = any_buf.as_mut_ptr().cast();
        let so = exec_op(10, sr)?;
        let mut dr = SiftUnPgReq::default();
        dr.i32s[0] = 4;
        dr.i32s[1] = so.i32s[0];
        dr.p[0] = so.p[0];
        *key_out = exec_op(3, dr)?.p[0].cast();
        let item_buf = any_buf.to_vec();
        let mut r3 = SiftUnPgReq::default();
        r3.i32s[0] = 2;
        r3.p[0] = item_buf.as_ptr().cast_mut().cast();
        r3.p[1] = any_buf.as_mut_ptr().cast();
        let o3 = exec_op(10, r3)?;
        if o3.u64s[0] == 0 {
            return Ok(false);
        }
        cur_t = o3.i32s[0];
    }
    Ok(cur_t == UN_JPI_ANY_ARRAY)
}

pub(crate) fn call_path(e: *const c_void) -> Result<Option<(*mut c_void, u32)>, SiftError> {
    let args = func_args(e)?;
    let p = strip_relabel(list_nth(args, 1)?)?;
    let pn = node_inspect(p)?;
    if pn.tag != TAG_CONST || pn.i32s[2] != 0 {
        return Ok(None);
    }
    let mut r = SiftUnPgReq::default();
    r.i32s[0] = 0;
    r.u64s[0] = pn.u64s[0];
    let o = exec_op(10, r)?;
    Ok(Some((o.p[0], o.u32s[0])))
}

pub(crate) fn unnest_path_keyed_inner(e: *const c_void) -> Result<bool, SiftError> {
    let fid = call_func(e)?;
    if fid != F_JSONB_PATH_EXISTS && fid != F_JSONB_PATH_EXISTS_OPR {
        return Ok(false);
    }
    let Some((jp, _)) = call_path(e)? else {
        return Ok(false);
    };
    let mut any_buf = vec![0u8; jpi_size()?];
    let mut key = ptr::null_mut();
    Ok(path_head(jp, &mut any_buf, &mut key)? && !key.is_null())
}

fn json_field(doc: *const c_void, key_text: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut or = SiftUnPgReq::default();
    or.p[0] = c"->".as_ptr().cast_mut().cast();
    or.u32s[0] = JSONBOID;
    or.u32s[1] = TEXTOID;
    let opno = cat_op(22, or)?.u64s[0] as u32;
    let kc = make_const(
        TEXTOID,
        -1,
        DEFAULT_COLLATION_OID,
        -1,
        key_text as usize as u64,
        false,
        false,
    )?;
    make_opclause(
        opno,
        JSONBOID,
        false,
        pg_copy(doc)?,
        kc,
        0,
        DEFAULT_COLLATION_OID,
        true,
    )
}

pub(crate) fn unnest_path_array_inner(
    e: *const c_void,
    table: bool,
) -> Result<*const c_void, SiftError> {
    if !unnest_path_call_inner(e, table)? {
        return Ok(ptr::null());
    }
    if array_test_call_inner(e)? {
        return array_test_array_inner(e);
    }
    let args = func_args(e)?;
    let fid = call_func(e)?;
    if contains_call(fid) || exists_call(fid) {
        return Ok(strip_relabel(list_nth(
            args,
            i32::from(fid == F_JSONB_CONTAINED),
        )?)?);
    }
    let Some((jp, _)) = call_path(e)? else {
        return Ok(ptr::null());
    };
    let mut any_buf = vec![0u8; jpi_size()?];
    let mut key = ptr::null_mut();
    if !path_head(jp, &mut any_buf, &mut key)? {
        return Ok(ptr::null());
    }
    let doc = strip_relabel(list_nth(args, 0)?)?;
    if key.is_null() {
        Ok(doc)
    } else {
        // SAFETY: `key` is NUL-terminated.
        let klen = unsafe { core::ffi::CStr::from_ptr(key).to_bytes().len() as i32 };
        let mut tr = SiftUnPgReq::default();
        tr.i32s[0] = 3;
        tr.i32s[1] = klen;
        tr.p[0] = key.cast();
        let kt = exec_op(3, tr)?.p[0];
        Ok(json_field(doc, kt)?)
    }
}

fn object_pattern(
    clause: *const c_void,
) -> Result<Option<(*mut c_void, *mut c_void, u32)>, SiftError> {
    let fid = call_func(clause)?;
    let cn = node_inspect(clause)?;
    if cn.tag != TAG_OPEXPR || !contains_call(fid) {
        return Ok(None);
    }
    let args = cn.ptrs[0];
    let doc = strip_relabel(list_nth(args, i32::from(fid != F_JSONB_CONTAINS))?)?;
    let opno = if fid == F_JSONB_CONTAINS {
        cn.u32s[0]
    } else {
        get_commutator(cn.u32s[0])?
    };
    let pat = strip_relabel(list_nth(args, i32::from(fid == F_JSONB_CONTAINS))?)?;
    let pn = node_inspect(pat)?;
    if pn.tag != TAG_CONST || pn.i32s[2] != 0 {
        return Ok(None);
    }
    let mut jr = SiftUnPgReq::default();
    jr.i32s[0] = 0;
    jr.u64s[0] = pn.u64s[0];
    let ji = exec_op(9, jr)?;
    if (ji.u32s[0] & 2) != 0 {
        Ok(Some((ji.p[0], doc, opno)))
    } else {
        Ok(None)
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_path_doc`.
///
/// # Safety
/// `clause` must be valid PG `Node` or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_unnest_path_doc(clause: *const c_void) -> *const c_void {
    pg_call_ret(ptr::null(), || {
        Ok(object_pattern(clause)?.map_or(ptr::null(), |(_, doc, _)| doc))
    })
}

fn member_contains(
    doc: *const c_void,
    opno: u32,
    key_ptr: *mut c_void,
    key_len: i32,
    val_jbv: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut tr = SiftUnPgReq::default();
    tr.i32s[0] = 3;
    tr.i32s[1] = key_len;
    tr.p[0] = key_ptr;
    let kt = exec_op(3, tr)?.p[0];
    let mut vr = SiftUnPgReq::default();
    vr.i32s[0] = 4;
    vr.p[0] = val_jbv;
    let jb_d = exec_op(9, vr)?.u64s[0];
    let rhs = make_const(JSONBOID, -1, 0, -1, jb_d, false, false)?;
    make_opclause(opno, BOOLOID, false, json_field(doc, kt)?, rhs, 0, 0, true)
}

pub(crate) fn unnest_path_members_inner(
    clause: *const c_void,
    rest: *mut *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let Some((pat_root, doc, opno)) = object_pattern(clause)? else {
        return Ok(ptr::null_mut());
    };
    let jbv_sz = {
        let mut r = SiftUnPgReq::default();
        r.i32s[0] = 7;
        exec_op(9, r)?.u64s[0] as usize
    };
    let bld_sz = {
        let mut r = SiftUnPgReq::default();
        r.i32s[0] = 8;
        exec_op(9, r)?.u64s[0] as usize
    };
    let mut st_buf = vec![0u8; bld_sz];
    let mut k_buf = vec![0u8; jbv_sz];
    let mut v_buf = vec![0u8; jbv_sz];
    let mut it = jb_iter_init(pat_root)?;
    let o0 = jb_iter_next(it, k_buf.as_mut_ptr().cast(), true)?;
    it = o0.p[0];
    let mut p0 = SiftUnPgReq::default();
    p0.i32s[0] = 5;
    p0.i32s[1] = o0.i32s[0];
    p0.p[0] = st_buf.as_mut_ptr().cast();
    exec_op(9, p0)?;
    let mut tests = ptr::null_mut();
    loop {
        let ok = jb_iter_next(it, k_buf.as_mut_ptr().cast(), true)?;
        it = ok.p[0];
        if ok.i32s[0] != WJB_KEY {
            break;
        }
        let ov = jb_iter_next(it, v_buf.as_mut_ptr().cast(), true)?;
        it = ov.p[0];
        let test = if ov.i32s[1] == JBV_BINARY && (ov.u32s[0] & 2) != 0 {
            member_contains(doc, opno, ok.p[1], ok.i32s[2], v_buf.as_mut_ptr().cast())?
        } else {
            ptr::null_mut()
        };
        if !test.is_null()
            && (!pattern_scalars(test, JBV_STRING)?.is_null()
                || !pattern_scalars(test, JBV_NUMERIC)?.is_null())
        {
            tests = lappend(tests, test)?;
        } else {
            let mut pk = SiftUnPgReq::default();
            pk.i32s[0] = 5;
            pk.i32s[1] = WJB_KEY;
            pk.p[0] = st_buf.as_mut_ptr().cast();
            pk.p[1] = k_buf.as_mut_ptr().cast();
            exec_op(9, pk)?;
            let mut pv = SiftUnPgReq::default();
            pv.i32s[0] = 5;
            pv.i32s[1] = WJB_VALUE;
            pv.p[0] = st_buf.as_mut_ptr().cast();
            pv.p[1] = v_buf.as_mut_ptr().cast();
            exec_op(9, pv)?;
        }
    }
    let mut pe = SiftUnPgReq::default();
    pe.i32s[0] = 5;
    pe.i32s[1] = WJB_END_OBJECT;
    pe.p[0] = st_buf.as_mut_ptr().cast();
    let oe = exec_op(9, pe)?;
    // SAFETY: `rest` is a valid writable pointer.
    unsafe {
        *rest = if tests.is_null() || oe.i32s[0] == 0 {
            ptr::null_mut()
        } else {
            let mut vr = SiftUnPgReq::default();
            vr.i32s[0] = 4;
            vr.p[0] = oe.p[0];
            let jb_d = exec_op(9, vr)?.u64s[0];
            let rhs = make_const(JSONBOID, -1, 0, -1, jb_d, false, false)?;
            make_opclause(opno, BOOLOID, false, pg_copy(doc)?, rhs, 0, 0, true)?
        };
    }
    Ok(tests)
}

/// Exported C-ABI replacement for `sift_agg_unnest_path_members`.
///
/// # Safety
/// `clause` and `rest` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_unnest_path_members(
    clause: *const c_void,
    rest: *mut *mut c_void,
) -> *mut c_void {
    pg_call_ret(ptr::null_mut(), || unnest_path_members_inner(clause, rest))
}
