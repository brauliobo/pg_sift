use crate::pg::NodeOpt;
use crate::plan::abi::unnest::{
    JBV_BINARY, JBV_NUMERIC, JBV_STRING, SAGG_E_ELEMS_INT, SAGG_E_ELEMS_TEXT, SAGG_E_PATH, SIFT_AGG_XPARTS,
    UN_JPI_ANY_ARRAY, UN_JPI_KEY, UN_JPI_ROOT, WJB_ELEM, WJB_END_OBJECT, WJB_KEY, WJB_VALUE,
};
use crate::plan::consts::{
    DEFAULT_COLLATION_OID, F_JSONB_CONTAINED, F_JSONB_CONTAINS, F_JSONB_EXISTS, F_JSONB_EXISTS_ALL, F_JSONB_EXISTS_ANY,
    F_JSONB_PATH_EXISTS, F_JSONB_PATH_EXISTS_OPR, SAGG_E_UNNEST,
};
use crate::plan::host::pg;
use crate::plan::unnest::elements::{array_test_array_inner, array_test_call_inner};
use crate::plan::unnest::host::{
    TAG_CONST, TAG_FUNCEXPR, TAG_OPEXPR, func_args, get_commutator, get_opcode, jb_iter_init, jb_iter_next, lappend,
    list_nth, make_const, make_opclause, node_inspect, pg_copy, strip_relabel,
};
pub use crate::plan::unnest::path_filter::{unnest_cmp_pred_inner, unnest_path_quals_inner};
use crate::plan::unnest::{NodeList, PlanResult};
use core::ffi::c_char;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{BOOLOID, INT8OID, JSONBOID, TEXTOID};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
pub const PATH_CNF_CLAUSES: usize = 32;
pub const PATH_CNF_TERMS: usize = 16;
pub const PATH_AST_MAX_NODES: usize = 256;
pub const PATH_AST_MAX_ATOMS: usize = 128;
pub fn call_func(e: NodeOpt<'_>) -> PlanResult<u32> {
    let ni = node_inspect(e)?;
    if ni.tag == TAG_FUNCEXPR {
        Ok(ni.u32s[0])
    } else if ni.tag == TAG_OPEXPR {
        get_opcode(ni.u32s[0])
    } else {
        Ok(0)
    }
}
pub fn pattern_array<'un>(e: NodeOpt<'un>) -> PlanResult<Option<(NodeOpt<'un>, i32)>> {
    let args = func_args(e);
    let fid = call_func(e)?;
    let rhs = strip_relabel(crate::pg::opt_abi(args.get(usize::from(fid != F_JSONB_CONTAINED))))?;
    let rn = node_inspect(rhs)?;
    if rn.tag != TAG_CONST || rn.i32s[2] != 0 {
        return Ok(None);
    }
    let ji = pg::json_root(rn.u64s[0], None)?;
    if (ji.flags & 1) != 0 && (ji.flags & 4) == 0 && ji.count > 0 {
        Ok(Some((unsafe { PgRef::from_raw(ji.root) }, ji.count as i32)))
    } else {
        Ok(None)
    }
}
pub fn unnest_path_call_inner(e: NodeOpt<'_>, table: bool) -> PlanResult<bool> {
    let fid = call_func(e)?;
    if fid == F_JSONB_PATH_EXISTS || fid == F_JSONB_PATH_EXISTS_OPR || exists_call(fid) {
        return Ok(true);
    }
    if contains_call(fid) && (table || pattern_array(e)?.is_some()) {
        return Ok(true);
    }
    Ok(!table && array_test_call_inner(e)?)
}
pub fn numeric_int(num: NodeOpt<'_>) -> PlanResult<Option<i64>> {
    let out = pg::exact_integer(num.as_ptr())?;
    Ok((out.exact != 0).then_some(out.integer))
}
pub fn pattern_scalars<'un>(e: NodeOpt<'un>, want_type: i32) -> PlanResult<NodeList<'un>> {
    if !contains_call(call_func(e)?) {
        return Ok(PgListRef::NIL);
    }
    let Some((arr, sz)) = pattern_array(e)? else { return Ok(PgListRef::NIL) };
    if sz as usize > SIFT_AGG_XPARTS {
        return Ok(PgListRef::NIL);
    }
    let mut it = jb_iter_init(arr.as_ptr())?;
    it = jb_iter_next(unsafe { PgRef::from_raw(it) }, None, true)?.iterator;
    let mut seen_str: Vec<Vec<u8>> = Vec::new();
    let mut seen_int: Vec<i64> = Vec::new();
    let mut out = ptr::null_mut();
    loop {
        let step = jb_iter_next(unsafe { PgRef::from_raw(it) }, None, true)?;
        it = step.iterator;
        if step.token != WJB_ELEM {
            break;
        }
        if step.kind != want_type {
            return Ok(PgListRef::NIL);
        }
        if want_type == JBV_STRING {
            let sl = unsafe { sift_pg_base::guard::opt_slice(step.data.cast::<u8>(), step.len.max(0) as usize) };
            if seen_str.iter().any(|s| s.as_slice() == sl) {
                continue;
            }
            seen_str.push(sl.to_vec());
            out = lappend(out, pg::text_with_len(step.data, step.len.into())?)?;
        } else {
            let Some(iv) = numeric_int(unsafe { PgRef::from_raw(step.data) })? else { return Ok(PgListRef::NIL) };
            if seen_int.contains(&iv) {
                continue;
            }
            seen_int.push(iv);
            let mc = make_const(INT8OID, -1, 0, 8, iv as u64, false, true)?.as_ptr();
            out = lappend(out, mc)?;
        }
    }
    Ok(unsafe { PgListRef::from_raw(out.cast()) })
}
pub fn unnest_path_fn_inner(e: NodeOpt<'_>) -> PlanResult<u32> {
    if array_test_call_inner(e)? {
        return Ok(SAGG_E_UNNEST);
    }
    if exists_call(call_func(e)?) || !pattern_scalars(e, JBV_STRING)?.as_ptr().is_null() {
        return Ok(SAGG_E_ELEMS_TEXT);
    }
    if !pattern_scalars(e, JBV_NUMERIC)?.as_ptr().is_null() { Ok(SAGG_E_ELEMS_INT) } else { Ok(SAGG_E_PATH) }
}
pub fn jpi_size() -> PlanResult<usize> {
    Ok(pg::json_sizes()?.item as usize)
}
pub fn path_head<'un>(
    jp: NodeOpt<'un>,
    any_buf: &mut [u8],
    key_out: &mut Option<PgRef<'un, c_char>>,
) -> PlanResult<bool> {
    let mut root_buf = vec![0u8; any_buf.len()];
    let rt = pg::path_init(jp.as_ptr(), root_buf.as_mut_ptr().cast())? as i32;
    *key_out = None;
    if rt != UN_JPI_ROOT {
        return Ok(false);
    }
    let o2 = pg::path_next(root_buf.as_mut_ptr().cast(), any_buf.as_mut_ptr().cast())?;
    if o2.found == 0 {
        return Ok(false);
    }
    let mut cur_t = o2.kind as i32;
    if cur_t == UN_JPI_KEY {
        let so = pg::path_string(any_buf.as_mut_ptr().cast())?;
        *key_out = unsafe { PgRef::from_raw(pg::duplicate_n(so.data, so.len as i32 as u64)?.cast()) };
        let item_buf = any_buf.to_vec();
        let o3 = pg::path_next(item_buf.as_ptr() as *mut PgNode, any_buf.as_mut_ptr().cast())?;
        if o3.found == 0 {
            return Ok(false);
        }
        cur_t = o3.kind as i32;
    }
    Ok(cur_t == UN_JPI_ANY_ARRAY)
}
pub fn call_path<'un>(e: NodeOpt<'un>) -> PlanResult<Option<(NodeOpt<'un>, u32)>> {
    let args = func_args(e);
    let p = strip_relabel(crate::pg::opt_abi(args.get(1)))?;
    let pn = node_inspect(p)?;
    if pn.tag != TAG_CONST || pn.i32s[2] != 0 {
        return Ok(None);
    }
    let o = pg::json_path(pn.u64s[0])?;
    Ok(Some((unsafe { PgRef::from_raw(o.path) }, o.header as u32)))
}
pub fn unnest_path_keyed_inner(e: NodeOpt<'_>) -> PlanResult<bool> {
    let fid = call_func(e)?;
    if fid != F_JSONB_PATH_EXISTS && fid != F_JSONB_PATH_EXISTS_OPR {
        return Ok(false);
    }
    let Some((jp, _)) = call_path(e)? else { return Ok(false) };
    let mut any_buf = vec![0u8; jpi_size()?];
    let mut key = None;
    Ok(path_head(jp, &mut any_buf, &mut key)? && key.is_some())
}
fn json_field<'un>(doc: NodeOpt<'un>, key: u64) -> PlanResult<NodeOpt<'un>> {
    let opno = pg::lookup_operator(JSONBOID.into(), TEXTOID.into(), 1, c"->".as_ptr() as *mut PgNode)? as u32;
    let kc = make_const(TEXTOID, -1, DEFAULT_COLLATION_OID, -1, key, false, false)?;
    make_opclause(opno, JSONBOID, false, pg_copy(doc)?, kc, 0, DEFAULT_COLLATION_OID, true)
}
pub fn unnest_path_array_inner<'un>(e: NodeOpt<'un>, table: bool) -> PlanResult<NodeOpt<'un>> {
    if !unnest_path_call_inner(e, table)? {
        return Ok(None);
    }
    if array_test_call_inner(e)? {
        return array_test_array_inner(e);
    }
    let args = func_args(e);
    let fid = call_func(e)?;
    if contains_call(fid) || exists_call(fid) {
        return Ok(strip_relabel(crate::pg::opt_abi(args.get(usize::from(fid == F_JSONB_CONTAINED))))?);
    }
    let Some((jp, _)) = call_path(e)? else { return Ok(None) };
    let mut any_buf = vec![0u8; jpi_size()?];
    let mut key = None;
    if !path_head(jp, &mut any_buf, &mut key)? {
        return Ok(None);
    }
    let doc = strip_relabel(crate::pg::opt_abi(args.get(0)))?;
    if key.is_none() {
        Ok(doc)
    } else {
        let klen = unsafe { core::ffi::CStr::from_ptr(key.as_ptr()).to_bytes().len() as i32 };
        let kt = pg::text_with_len(key.as_ptr().cast(), klen.into())?;
        json_field(doc, kt as u64)
    }
}
fn object_pattern<'un>(clause: NodeOpt<'un>) -> PlanResult<Option<(NodeOpt<'un>, NodeOpt<'un>, u32)>> {
    let fid = call_func(clause)?;
    let cn = node_inspect(clause)?;
    if cn.tag != TAG_OPEXPR || !contains_call(fid) {
        return Ok(None);
    }
    let args = unsafe { PgRef::from_raw(cn.ptrs[0].cast()) };
    let doc = strip_relabel(list_nth(args, i32::from(fid != F_JSONB_CONTAINS))?)?;
    let opno = if fid == F_JSONB_CONTAINS { cn.u32s[0] } else { get_commutator(cn.u32s[0])? };
    let pat = strip_relabel(list_nth(args, i32::from(fid == F_JSONB_CONTAINS))?)?;
    let pn = node_inspect(pat)?;
    if pn.tag != TAG_CONST || pn.i32s[2] != 0 {
        return Ok(None);
    }
    let ji = pg::json_root(pn.u64s[0], None)?;
    if (ji.flags & 2) != 0 { Ok(Some((unsafe { PgRef::from_raw(ji.root) }, doc, opno))) } else { Ok(None) }
}
pub(crate) fn unnest_path_doc_impl<'un>(clause: NodeOpt<'un>) -> PlanResult<Option<PgRef<'un, sift_pg_sys::pg::Expr>>> {
    Ok(object_pattern(clause)?.and_then(|(_, doc, _)| unsafe { PgRef::from_raw(doc.as_ptr().cast()) }))
}
fn member_contains<'un>(
    doc: NodeOpt<'un>,
    opno: u32,
    key_ptr: NodeOpt<'un>,
    key_len: i32,
    val_jbv: NodeOpt<'un>,
) -> PlanResult<NodeOpt<'un>> {
    let kt = pg::text_with_len(key_ptr.as_ptr(), key_len.into())?;
    let jb_d = pg::json_datum(val_jbv.as_ptr())?;
    let rhs = make_const(JSONBOID, -1, 0, -1, jb_d, false, false)?;
    make_opclause(opno, BOOLOID, false, json_field(doc, kt as u64)?, rhs, 0, 0, true)
}
pub fn unnest_path_members_inner<'un>(clause: NodeOpt<'un>, rest: &mut NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    let Some((pat_root, doc, opno)) = object_pattern(clause)? else { return Ok(None) };
    let jbv_sz = { pg::json_sizes()?.value as usize };
    let bld_sz = { pg::json_sizes()?.build as usize };
    let mut st_buf = vec![0u8; bld_sz];
    let mut k_buf = vec![0u8; jbv_sz];
    let mut v_buf = vec![0u8; jbv_sz];
    let mut it = jb_iter_init(pat_root.as_ptr())?;
    let o0 = jb_iter_next(unsafe { PgRef::from_raw(it) }, unsafe { PgRef::from_raw(k_buf.as_mut_ptr().cast()) }, true)?;
    it = o0.iterator;
    pg::json_push(st_buf.as_mut_ptr().cast(), o0.token.into(), ptr::null_mut())?;
    let mut tests = ptr::null_mut();
    loop {
        let ok =
            jb_iter_next(unsafe { PgRef::from_raw(it) }, unsafe { PgRef::from_raw(k_buf.as_mut_ptr().cast()) }, true)?;
        it = ok.iterator;
        if ok.token != WJB_KEY {
            break;
        }
        let ov =
            jb_iter_next(unsafe { PgRef::from_raw(it) }, unsafe { PgRef::from_raw(v_buf.as_mut_ptr().cast()) }, true)?;
        it = ov.iterator;
        let test = if ov.kind == JBV_BINARY && (ov.flags & 2) != 0 {
            member_contains(doc, opno, unsafe { PgRef::from_raw(ok.data) }, ok.len, unsafe {
                PgRef::from_raw(v_buf.as_mut_ptr().cast())
            })?
            .as_ptr()
        } else {
            ptr::null_mut()
        };
        if !test.is_null()
            && (!pattern_scalars(unsafe { PgRef::from_raw(test.cast()) }, JBV_STRING)?.as_ptr().is_null()
                || !pattern_scalars(unsafe { PgRef::from_raw(test.cast()) }, JBV_NUMERIC)?.as_ptr().is_null())
        {
            tests = lappend(tests, test)?;
        } else {
            pg::json_push(st_buf.as_mut_ptr().cast(), WJB_KEY.into(), k_buf.as_mut_ptr().cast())?;
            pg::json_push(st_buf.as_mut_ptr().cast(), WJB_VALUE.into(), v_buf.as_mut_ptr().cast())?;
        }
    }
    let oe = pg::json_push(st_buf.as_mut_ptr().cast(), WJB_END_OBJECT.into(), ptr::null_mut())?;
    *rest = if tests.is_null() || oe.pairs as i32 == 0 {
        None
    } else {
        let jb_d = pg::json_datum(oe.value)?;
        let rhs = make_const(JSONBOID, -1, 0, -1, jb_d, false, false)?;
        make_opclause(opno, BOOLOID, false, pg_copy(doc)?, rhs, 0, 0, true)?
    };
    Ok(unsafe { PgRef::from_raw(tests) })
}
pub fn exists_call(fid: u32) -> bool {
    fid == F_JSONB_EXISTS || fid == F_JSONB_EXISTS_ANY || fid == F_JSONB_EXISTS_ALL
}
pub fn contains_call(fid: u32) -> bool {
    fid == F_JSONB_CONTAINS || fid == F_JSONB_CONTAINED
}
