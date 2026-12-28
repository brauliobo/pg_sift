use crate::plan::abi::unnest::{
    JBV_BINARY, JBV_NUMERIC, JBV_STRING, SAGG_E_ELEMS_INT, SAGG_E_ELEMS_TEXT, SAGG_E_PATH,
    SIFT_AGG_XPARTS, UN_JPI_ANY_ARRAY, UN_JPI_KEY, UN_JPI_ROOT, WJB_ELEM, WJB_END_OBJECT, WJB_KEY,
    WJB_VALUE,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::{
    DEFAULT_COLLATION_OID, F_JSONB_CONTAINED, F_JSONB_CONTAINS, F_JSONB_EXISTS, F_JSONB_EXISTS_ALL,
    F_JSONB_EXISTS_ANY, F_JSONB_PATH_EXISTS, F_JSONB_PATH_EXISTS_OPR, SAGG_E_UNNEST,
};
use crate::plan::unnest::elements::{array_test_array_inner, array_test_call_inner};
use crate::plan::unnest::host::UNNEST_TAG_CONST as TAG_CONST;
use crate::plan::unnest::host::UNNEST_TAG_FUNCEXPR as TAG_FUNCEXPR;
use crate::plan::unnest::host::UNNEST_TAG_OPEXPR as TAG_OPEXPR;
use crate::plan::unnest::host::requests;
use crate::plan::unnest::host::{
    MakeOpclauseArgs, func_args, get_commutator, get_opcode, jb_iter_init, jb_iter_next, lappend,
    list_nth, make_const, make_opclause, node_inspect, pg_copy, strip_relabel,
};
pub use crate::plan::unnest::path_filter::{unnest_cmp_pred_inner, unnest_path_quals_inner};
use core::ffi::c_char;
use core::ptr;
use core::slice;
use sift_abi::pg::{BOOLOID, INT8OID, JSONBOID, TEXTOID};
use sift_host::SiftError;
pub const PATH_CNF_CLAUSES: usize = 32;
pub const PATH_CNF_TERMS: usize = 16;
pub const PATH_AST_MAX_NODES: usize = 256;
pub const PATH_AST_MAX_ATOMS: usize = 128;
pub fn call_func(e: *const sift_abi::PgNode) -> Result<u32, SiftError> {
    let ni = node_inspect(e.cast())?;
    if ni.tag == TAG_FUNCEXPR {
        Ok(ni.u32s[0])
    } else if ni.tag == TAG_OPEXPR {
        get_opcode(ni.u32s[0])
    } else {
        Ok(0)
    }
}
pub fn exists_call(fid: u32) -> bool {
    fid == F_JSONB_EXISTS || fid == F_JSONB_EXISTS_ANY || fid == F_JSONB_EXISTS_ALL
}
pub fn contains_call(fid: u32) -> bool {
    fid == F_JSONB_CONTAINS || fid == F_JSONB_CONTAINED
}
pub fn pattern_array(
    e: *const sift_abi::PgNode,
) -> Result<Option<(*mut sift_abi::PgNode, i32)>, SiftError> {
    let args = func_args(e.cast())?;
    let fid = call_func(e.cast())?;
    let rhs = strip_relabel(list_nth(args.cast(), i32::from(fid != F_JSONB_CONTAINED))?.cast())?;
    let rn = node_inspect(rhs.cast())?;
    if rn.tag != TAG_CONST || rn.i32s[2] != 0 {
        return Ok(None);
    }
    let mut jr = requests::JsonValue::default();
    jr.i32s[0] = 0;
    jr.u64s[0] = rn.u64s[0];
    let ji = jr.execute()?;
    if (ji.u32s[0] & 1) != 0 && (ji.u32s[0] & 4) == 0 && ji.i32s[0] > 0 {
        Ok(Some((ji.arg0, ji.i32s[0])))
    } else {
        Ok(None)
    }
}
pub fn unnest_path_call_inner(e: *const sift_abi::PgNode, table: bool) -> Result<bool, SiftError> {
    let fid = call_func(e.cast())?;
    if fid == F_JSONB_PATH_EXISTS || fid == F_JSONB_PATH_EXISTS_OPR || exists_call(fid) {
        return Ok(true);
    }
    if contains_call(fid) && (table || pattern_array(e.cast())?.is_some()) {
        return Ok(true);
    }
    Ok(!table && array_test_call_inner(e)?)
}
pub fn numeric_int(num: *mut sift_abi::PgNode) -> Result<Option<i64>, SiftError> {
    let mut r = requests::Array::default();
    r.i32s[0] = 2;
    r.arg0 = num;
    let out = r.execute()?;
    if out.u64s[0] != 0 {
        Ok(Some(out.i64s[0]))
    } else {
        Ok(None)
    }
}
pub fn pattern_scalars(
    e: *const sift_abi::PgNode,
    want_type: i32,
) -> Result<*mut sift_abi::PgList, SiftError> {
    if !contains_call(call_func(e.cast())?) {
        return Ok(ptr::null_mut());
    }
    let Some((arr, sz)) = pattern_array(e)? else {
        return Ok(ptr::null_mut());
    };
    if sz as usize > SIFT_AGG_XPARTS {
        return Ok(ptr::null_mut());
    }
    let mut it = jb_iter_init(arr)?;
    it = jb_iter_next(it, ptr::null_mut(), true)?.arg0;
    let mut seen_str: Vec<Vec<u8>> = Vec::new();
    let mut seen_int: Vec<i64> = Vec::new();
    let mut out = ptr::null_mut();
    loop {
        let step = jb_iter_next(it, ptr::null_mut(), true)?;
        it = step.arg0;
        if step.i32s[0] != WJB_ELEM {
            break;
        }
        if step.i32s[1] != want_type {
            return Ok(ptr::null_mut());
        }
        if want_type == JBV_STRING {
            let sl =
                unsafe { slice::from_raw_parts(step.arg1.cast::<u8>(), step.i32s[2] as usize) };
            if seen_str.iter().any(|s| s.as_slice() == sl) {
                continue;
            }
            seen_str.push(sl.to_vec());
            let mut tr = requests::Datum::default();
            tr.i32s[0] = 3;
            tr.i32s[1] = step.i32s[2];
            tr.arg0 = step.arg1;
            out = lappend(out, tr.execute()?.arg0)?;
        } else {
            let Some(iv) = numeric_int(step.arg1)? else {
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
    Ok(out.cast())
}
pub fn unnest_path_fn_inner(e: *const sift_abi::PgNode) -> Result<u32, SiftError> {
    if array_test_call_inner(e)? {
        return Ok(SAGG_E_UNNEST);
    }
    if exists_call(call_func(e.cast())?) || !pattern_scalars(e.cast(), JBV_STRING)?.is_null() {
        return Ok(SAGG_E_ELEMS_TEXT);
    }
    if !pattern_scalars(e.cast(), JBV_NUMERIC)?.is_null() {
        Ok(SAGG_E_ELEMS_INT)
    } else {
        Ok(SAGG_E_PATH)
    }
}
pub fn jpi_size() -> Result<usize, SiftError> {
    let mut r = requests::JsonPath::default();
    r.i32s[0] = 11;
    Ok(r.execute()?.u64s[0] as usize)
}
pub fn path_head(
    jp: *mut sift_abi::PgNode,
    any_buf: &mut [u8],
    key_out: &mut *mut c_char,
) -> Result<bool, SiftError> {
    let mut root_buf = vec![0u8; any_buf.len()];
    let mut r1 = requests::JsonPath::default();
    r1.i32s[0] = 1;
    r1.arg0 = jp;
    r1.arg1 = root_buf.as_mut_ptr().cast();
    let rt = r1.execute()?.i32s[0];
    *key_out = ptr::null_mut();
    if rt != UN_JPI_ROOT {
        return Ok(false);
    }
    let mut r2 = requests::JsonPath::default();
    r2.i32s[0] = 2;
    r2.arg0 = root_buf.as_mut_ptr().cast();
    r2.arg1 = any_buf.as_mut_ptr().cast();
    let o2 = r2.execute()?;
    if o2.u64s[0] == 0 {
        return Ok(false);
    }
    let mut cur_t = o2.i32s[0];
    if cur_t == UN_JPI_KEY {
        let mut sr = requests::JsonPath::default();
        sr.i32s[0] = 6;
        sr.arg0 = any_buf.as_mut_ptr().cast();
        let so = sr.execute()?;
        let mut dr = requests::Datum::default();
        dr.i32s[0] = 4;
        dr.i32s[1] = so.i32s[0];
        dr.arg0 = so.arg0;
        *key_out = dr.execute()?.arg0.cast();
        let item_buf = any_buf.to_vec();
        let mut r3 = requests::JsonPath::default();
        r3.i32s[0] = 2;
        r3.arg0 = item_buf.as_ptr().cast_mut().cast();
        r3.arg1 = any_buf.as_mut_ptr().cast();
        let o3 = r3.execute()?;
        if o3.u64s[0] == 0 {
            return Ok(false);
        }
        cur_t = o3.i32s[0];
    }
    Ok(cur_t == UN_JPI_ANY_ARRAY)
}
pub fn call_path(
    e: *const sift_abi::PgNode,
) -> Result<Option<(*mut sift_abi::PgNode, u32)>, SiftError> {
    let args = func_args(e.cast())?;
    let p = strip_relabel(list_nth(args.cast(), 1)?.cast())?;
    let pn = node_inspect(p.cast())?;
    if pn.tag != TAG_CONST || pn.i32s[2] != 0 {
        return Ok(None);
    }
    let mut r = requests::JsonPath::default();
    r.i32s[0] = 0;
    r.u64s[0] = pn.u64s[0];
    let o = r.execute()?;
    Ok(Some((o.arg0, o.u32s[0])))
}
pub fn unnest_path_keyed_inner(e: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let fid = call_func(e.cast())?;
    if fid != F_JSONB_PATH_EXISTS && fid != F_JSONB_PATH_EXISTS_OPR {
        return Ok(false);
    }
    let Some((jp, _)) = call_path(e.cast())? else {
        return Ok(false);
    };
    let mut any_buf = vec![0u8; jpi_size()?];
    let mut key = ptr::null_mut();
    Ok(path_head(jp, &mut any_buf, &mut key)? && !key.is_null())
}
fn json_field(
    doc: *const sift_abi::handles::Expr,
    key_text: *mut sift_abi::handles::Varlena,
) -> Result<*mut sift_abi::handles::Expr, SiftError> {
    let mut or = requests::AttributeName::default();
    or.arg0 = c"->".as_ptr().cast_mut().cast();
    or.u32s[0] = JSONBOID;
    or.u32s[1] = TEXTOID;
    let opno = or.execute()?.u64s[0] as u32;
    let kc = make_const(
        TEXTOID,
        -1,
        DEFAULT_COLLATION_OID,
        -1,
        (key_text) as usize as u64,
        false,
        false,
    )?;
    make_opclause(MakeOpclauseArgs {
        opno,
        resulttype: JSONBOID,
        retset: false,
        left: pg_copy(doc.cast())?,
        right: kc,
        opcollid: 0,
        inputcollid: DEFAULT_COLLATION_OID,
        set_funcid: true,
    })
    .map(|p| p.cast())
}
pub fn unnest_path_array_inner(
    e: *const sift_abi::PgNode,
    table: bool,
) -> Result<*const sift_abi::PgNode, SiftError> {
    if !unnest_path_call_inner(e, table)? {
        return Ok(ptr::null());
    }
    if array_test_call_inner(e)? {
        return array_test_array_inner(e);
    }
    let args = func_args(e.cast())?;
    let fid = call_func(e.cast())?;
    if contains_call(fid) || exists_call(fid) {
        return Ok(strip_relabel(
            list_nth(args.cast(), i32::from(fid == F_JSONB_CONTAINED))?.cast(),
        )?
        .cast());
    }
    let Some((jp, _)) = call_path(e.cast())? else {
        return Ok(ptr::null());
    };
    let mut any_buf = vec![0u8; jpi_size()?];
    let mut key = ptr::null_mut();
    if !path_head(jp, &mut any_buf, &mut key)? {
        return Ok(ptr::null());
    }
    let doc = strip_relabel(list_nth(args.cast(), 0)?.cast())?;
    if key.is_null() {
        Ok(doc.cast())
    } else {
        let klen = unsafe { core::ffi::CStr::from_ptr(key).to_bytes().len() as i32 };
        let mut tr = requests::Datum::default();
        tr.i32s[0] = 3;
        tr.i32s[1] = klen;
        tr.arg0 = key.cast();
        let kt = tr.execute()?.arg0;
        Ok(json_field(doc.cast(), kt.cast())?.cast())
    }
}
fn object_pattern(
    clause: *const sift_abi::PgNode,
) -> Result<Option<(*mut sift_abi::PgNode, *mut sift_abi::PgNode, u32)>, SiftError> {
    let fid = call_func(clause)?;
    let cn = node_inspect(clause.cast())?;
    if cn.tag != TAG_OPEXPR || !contains_call(fid) {
        return Ok(None);
    }
    let args = cn.ptrs[0];
    let doc = strip_relabel(list_nth(args.cast(), i32::from(fid != F_JSONB_CONTAINS))?.cast())?;
    let opno = if fid == F_JSONB_CONTAINS {
        cn.u32s[0]
    } else {
        get_commutator(cn.u32s[0])?
    };
    let pat = strip_relabel(list_nth(args.cast(), i32::from(fid == F_JSONB_CONTAINS))?.cast())?;
    let pn = node_inspect(pat.cast())?;
    if pn.tag != TAG_CONST || pn.i32s[2] != 0 {
        return Ok(None);
    }
    let mut jr = requests::JsonValue::default();
    jr.i32s[0] = 0;
    jr.u64s[0] = pn.u64s[0];
    let ji = jr.execute()?;
    if (ji.u32s[0] & 2) != 0 {
        Ok(Some((ji.arg0, doc.cast(), opno)))
    } else {
        Ok(None)
    }
}
pub unsafe extern "C" fn sift_agg_unnest_path_doc(
    clause: *const sift_abi::PgNode,
) -> *const sift_abi::handles::Expr {
    pg_call_ret(ptr::null(), || {
        Ok(object_pattern(clause.cast())?.map_or(ptr::null(), |(_, doc, _)| doc.cast()))
    })
}
fn member_contains(
    doc: *const sift_abi::PgNode,
    opno: u32,
    key_ptr: *mut sift_abi::PgNode,
    key_len: i32,
    val_jbv: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut tr = requests::Datum::default();
    tr.i32s[0] = 3;
    tr.i32s[1] = key_len;
    tr.arg0 = key_ptr;
    let kt = tr.execute()?.arg0;
    let mut vr = requests::JsonValue::default();
    vr.i32s[0] = 4;
    vr.arg0 = val_jbv;
    let jb_d = vr.execute()?.u64s[0];
    let rhs = make_const(JSONBOID, -1, 0, -1, jb_d, false, false)?;
    make_opclause(MakeOpclauseArgs {
        opno,
        resulttype: BOOLOID,
        retset: false,
        left: json_field(doc.cast(), kt.cast())?.cast(),
        right: rhs,
        opcollid: 0,
        inputcollid: 0,
        set_funcid: true,
    })
}
pub fn unnest_path_members_inner(
    clause: *const sift_abi::PgNode,
    rest: *mut *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let Some((pat_root, doc, opno)) = object_pattern(clause.cast())? else {
        return Ok(ptr::null_mut());
    };
    let jbv_sz = {
        let mut r = requests::JsonValue::default();
        r.i32s[0] = 7;
        r.execute()?.u64s[0] as usize
    };
    let bld_sz = {
        let mut r = requests::JsonValue::default();
        r.i32s[0] = 8;
        r.execute()?.u64s[0] as usize
    };
    let mut st_buf = vec![0u8; bld_sz];
    let mut k_buf = vec![0u8; jbv_sz];
    let mut v_buf = vec![0u8; jbv_sz];
    let mut it = jb_iter_init(pat_root)?;
    let o0 = jb_iter_next(it, k_buf.as_mut_ptr().cast(), true)?;
    it = o0.arg0;
    let mut p0 = requests::JsonValue::default();
    p0.i32s[0] = 5;
    p0.i32s[1] = o0.i32s[0];
    p0.arg0 = st_buf.as_mut_ptr().cast();
    p0.execute()?;
    let mut tests = ptr::null_mut();
    loop {
        let ok = jb_iter_next(it, k_buf.as_mut_ptr().cast(), true)?;
        it = ok.arg0;
        if ok.i32s[0] != WJB_KEY {
            break;
        }
        let ov = jb_iter_next(it, v_buf.as_mut_ptr().cast(), true)?;
        it = ov.arg0;
        let test = if ov.i32s[1] == JBV_BINARY && (ov.u32s[0] & 2) != 0 {
            member_contains(doc, opno, ok.arg1, ok.i32s[2], v_buf.as_mut_ptr().cast())?
        } else {
            ptr::null_mut()
        };
        if !test.is_null()
            && (!pattern_scalars(test.cast(), JBV_STRING)?.is_null()
                || !pattern_scalars(test.cast(), JBV_NUMERIC)?.is_null())
        {
            tests = lappend(tests, test)?;
        } else {
            let mut pk = requests::JsonValue::default();
            pk.i32s[0] = 5;
            pk.i32s[1] = WJB_KEY;
            pk.arg0 = st_buf.as_mut_ptr().cast();
            pk.arg1 = k_buf.as_mut_ptr().cast();
            pk.execute()?;
            let mut pv = requests::JsonValue::default();
            pv.i32s[0] = 5;
            pv.i32s[1] = WJB_VALUE;
            pv.arg0 = st_buf.as_mut_ptr().cast();
            pv.arg1 = v_buf.as_mut_ptr().cast();
            pv.execute()?;
        }
    }
    let mut pe = requests::JsonValue::default();
    pe.i32s[0] = 5;
    pe.i32s[1] = WJB_END_OBJECT;
    pe.arg0 = st_buf.as_mut_ptr().cast();
    let oe = pe.execute()?;
    unsafe {
        *rest = if tests.is_null() || oe.i32s[0] == 0 {
            ptr::null_mut()
        } else {
            let mut vr = requests::JsonValue::default();
            vr.i32s[0] = 4;
            vr.arg0 = oe.arg0;
            let jb_d = vr.execute()?.u64s[0];
            let rhs = make_const(JSONBOID, -1, 0, -1, jb_d, false, false)?;
            make_opclause(MakeOpclauseArgs {
                opno,
                resulttype: BOOLOID,
                retset: false,
                left: pg_copy(doc)?,
                right: rhs,
                opcollid: 0,
                inputcollid: 0,
                set_funcid: true,
            })?
        };
    }
    Ok(tests)
}
pub unsafe extern "C" fn sift_agg_unnest_path_members(
    clause: *const sift_abi::PgNode,
    rest: *mut *mut sift_abi::handles::Expr,
) -> *mut sift_abi::PgList {
    pg_call_ret(ptr::null_mut(), || {
        unnest_path_members_inner(clause.cast(), rest.cast()).map(|p| p.cast())
    })
}
