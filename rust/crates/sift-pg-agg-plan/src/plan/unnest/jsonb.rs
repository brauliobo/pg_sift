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
use crate::plan::unnest::host::{TAG_SUBSCRIPTING, requests};
use crate::plan::unnest::host::{
    UNNEST_TAG_CONST as TAG_CONST, UNNEST_TAG_FUNCEXPR as TAG_FUNCEXPR,
    UNNEST_TAG_OPEXPR as TAG_OPEXPR, UNNEST_TAG_PARAM as TAG_PARAM, UNNEST_TAG_PHV as TAG_PHV,
    UNNEST_TAG_VAR as TAG_VAR,
};
use crate::plan::unnest::host::{
    bms_equal, bms_is_empty, bms_make_singleton, cb_finish, check_stack_and_interrupts, expr_type,
    get_element_type, get_opcode, lappend, lappend_int, lappend_oid, list_first, list_len,
    list_nth, make_string_cstr, mutator_recurse, node_inspect, pg_copy, pg_equal, pull_varnos,
    text_datum_to_cstr,
};
use crate::plan::unnest::host_plan::{agg_plan_view, rel_info, rte_fetch};
pub use crate::plan::unnest::jsonb_seed::{
    each_kind_slot_inner, each_value_inner, unnest_column_inner, unnest_doc_leaf_inner,
    unnest_elem_seed_inner, unnest_member_type_inner, unnest_seed_inner,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{Expr, RangeTblEntry, SubPlan};
use sift_abi::pg::{INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID, VARCHAROID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggXElem, SIFT_AGG_XELEM_COLS};
pub fn unnest_rte_inner(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    out: &mut CSiftAggElemRte,
) -> Result<bool, SiftError> {
    let mut rr = requests::RelationPaths::default();
    rr.arg0 = rel.cast();
    if !rr.execute()?.arg2.is_null() {
        return Ok(false);
    }
    unnest_rte_joined_inner(root, fact, rel, out)
}
fn unwrap_unnulled_phv(
    mut e: *const sift_abi::PgNode,
) -> Result<*const sift_abi::handles::Expr, SiftError> {
    loop {
        if e.is_null() {
            return Ok(e.cast());
        }
        let ni = node_inspect(e.cast())?;
        if ni.tag != TAG_PHV || ni.i32s[0] != 0 || !bms_is_empty(ni.ptrs[1].cast())? {
            return Ok(e.cast());
        }
        check_stack_and_interrupts()?;
        e = ni.ptrs[0].cast();
    }
}
fn field_key(
    e_in: *const sift_abi::handles::Expr,
    doc: &mut *const sift_abi::PgNode,
) -> Result<*const c_char, SiftError> {
    let e = unwrap_unnulled_phv(e_in.cast())?;
    if e.is_null() {
        return Ok(ptr::null());
    }
    let ni = node_inspect(e.cast())?;
    if ni.tag == TAG_SUBSCRIPTING {
        let mut jr = requests::PlanCosts::default();
        jr.arg0 = e as *mut sift_abi::PgNode;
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
        || list_len(ni.ptrs[0].cast())? != 2
    {
        return Ok(ptr::null());
    }
    let kn = node_inspect(list_nth(ni.ptrs[0].cast(), 1)?)?;
    if kn.tag != TAG_CONST || kn.i32s[2] != 0 || kn.u32s[0] != TEXTOID {
        return Ok(ptr::null());
    }
    *doc = unwrap_unnulled_phv(list_first(ni.ptrs[0].cast())?.cast())?.cast();
    Ok(text_datum_to_cstr(kn.u64s[0])?)
}
pub fn unnest_rte_col_inner(
    rte: &mut CSiftAggElemRte,
    name: *const c_char,
    typid: u32,
    kind: bool,
) -> Result<c_int, SiftError> {
    unsafe {
        let target = sift_pg_base::cstr::cstr_bytes(name);
        let names = crate::plan::unnest::host::list_ptrs(rte.names.cast());
        let n = names.len() as c_int;
        let mut kinds = crate::plan::unnest::host::list_ints(rte.kinds.cast());
        for (at, (nm, typ)) in names
            .zip(crate::plan::unnest::host::list_oids(rte.types.cast()))
            .enumerate()
        {
            let ns = node_inspect(nm)?.cstr;
            let cur = sift_pg_base::cstr::cstr_bytes(ns);
            let k = kinds.next().is_some_and(|v| v != 0);
            if cur == target && typ == typid && k == kind {
                return Ok(at as c_int);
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
}
pub fn unnest_array_rte_inner(
    array_in: *const sift_abi::PgNode,
    out: &mut CSiftAggElemRte,
) -> Result<(), SiftError> {
    let array = unwrap_unnulled_phv(array_in.cast())?;
    *out = CSiftAggElemRte::default();
    out.r#fn = SAGG_E_PATH;
    out.array = array.cast();
    out.base = array.cast();
    out.elem = get_element_type(expr_type(array.cast())?)?;
    out.key = field_key(array, unsafe { &mut *(&raw mut out.base).cast() })?;
    Ok(())
}
pub unsafe extern "C" fn sift_agg_unnest_array_rte(array: *const Expr, out: *mut CSiftAggElemRte) {
    pg_call(|| unsafe { unnest_array_rte_inner(array.cast(), &mut *out) });
}
pub fn unnest_rte_function_inner(
    rtf: *const sift_abi::PgNode,
    v_in: *const sift_abi::PgNode,
    out: &mut CSiftAggElemRte,
) -> Result<bool, SiftError> {
    let v = unwrap_unnulled_phv(v_in.cast())?;
    if v.is_null() {
        return Ok(false);
    }
    let rt = node_inspect(rtf.cast())?;
    let fe = node_inspect(rt.ptrs[0].cast_const().cast())?;
    let vartype = expr_type(v.cast())?;
    *out = CSiftAggElemRte::default();
    out.array = v.cast();
    out.base = v.cast();
    if fe.u32s[0] != F_UNNEST_ANYARRAY {
        out.key = field_key(v, unsafe { &mut *(&raw mut out.base).cast() })?;
    }
    if fe.u32s[0] == F_UNNEST_ANYARRAY {
        out.r#fn = SAGG_E_UNNEST;
        out.elem = get_element_type(vartype)?;
        return Ok(rt.i32s[0] == 1
            && fe.u32s[1] == out.elem
            && matches!(out.elem, TEXTOID | VARCHAROID | INT2OID | INT4OID | INT8OID));
    }
    if fe.u32s[0] == F_JSONB_ARRAY_ELEMENTS_TEXT {
        let r = requests::PlanAction {
            arg0: rtf.cast_mut(),
            arg1: v as *mut sift_abi::PgNode,
            arg2: core::ptr::from_mut(out).cast(),
            ..Default::default()
        };
        return Ok(r.execute(49)?.u64s[0] != 0);
    }
    if fe.u32s[0] == F_JSONB_OBJECT_KEYS {
        out.r#fn = SAGG_E_OBJECT_KEYS;
        return Ok(vartype == JSONBOID && rt.i32s[0] == 1);
    }
    if fe.u32s[0] == F_JSONB_ARRAY_ELEMENTS {
        return members_rte_inner(rtf, v.cast(), out);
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
    for (t, tm) in crate::plan::unnest::host::list_oids(rt.ptrs[2].cast())
        .zip(crate::plan::unnest::host::list_ints(rt.ptrs[3].cast()))
        .take(rt.i32s[0].max(0) as usize)
    {
        if tm != -1 {
            return Ok(false);
        }
        out.types = lappend_oid(out.types.cast(), t)?.cast();
    }
    Ok(true)
}
pub fn unnest_array_ok_inner(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *const sift_abi::PgNode,
    e: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let fact_id = crate::plan::unnest::host::rel_paths(fact.cast_mut())?.i32s[0];
    let en = node_inspect(e.cast())?;
    if en.tag == TAG_VAR {
        return Ok(en.i32s[0] == fact_id && en.i32s[2] == 0);
    }
    bms_equal(
        pull_varnos(root, e.cast())?.cast(),
        bms_make_singleton(fact_id)?.cast(),
    )
}
pub unsafe extern "C" fn sift_agg_unnest_array_ok(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *const sift_abi::HostRelOptInfo,
    e: *const Expr,
) -> bool {
    pg_call_ret(false, || unnest_array_ok_inner(root, fact.cast(), e.cast()))
}
pub fn unnest_rte_joined_inner(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    out: &mut CSiftAggElemRte,
) -> Result<bool, SiftError> {
    let ri = rel_info(rel.cast())?;
    let fact_id = rel_info(fact.cast())?.i32s[0];
    let rte = node_inspect(rte_fetch(root, ri.i32s[0] as u32)?)?;
    if ri.i32s[1] != RELOPT_BASEREL
        || rte.i32s[0] != RTE_FUNCTION
        || list_len(rte.ptrs[0].cast())? != 1
        || !bms_equal(ri.arg1.cast(), bms_make_singleton(fact_id)?.cast())?
    {
        return Ok(false);
    }
    let rtf_ptr = list_first(rte.ptrs[0].cast())?;
    let rtf = node_inspect(rtf_ptr)?;
    let fe = node_inspect(rtf.ptrs[0].cast_const().cast())?;
    if fe.tag != TAG_FUNCEXPR || list_len(fe.ptrs[0].cast())? != 1 {
        return Ok(false);
    }
    let arg = list_first(fe.ptrs[0].cast())?;
    if !unnest_array_ok_inner(root, fact.cast(), arg.cast())?
        || !unnest_rte_function_inner(rtf_ptr.cast(), arg, out)?
    {
        return Ok(false);
    }
    if rte.i32s[2] != 0 && out.r#fn == SAGG_E_UNNEST {
        return Ok(false);
    }
    out.ord_attno = if rte.i32s[2] != 0 { rtf.i32s[0] + 1 } else { 0 };
    Ok(true)
}
pub unsafe extern "C" fn sift_agg_unnest_rte_joined(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    out: *mut CSiftAggElemRte,
) -> bool {
    pg_call_ret(false, || unsafe {
        unnest_rte_joined_inner(root, fact, rel, &mut *out)
    })
}
#[repr(C)]
struct OuterTermsCtx {
    par_param: *mut c_void,
    args: *mut c_void,
    ok: bool,
}
fn outer_terms_node(
    n: *mut sift_abi::PgNode,
    ctx: *mut OuterTermsCtx,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        if n.is_null() {
            return Ok(ptr::null_mut());
        }

        let c = &mut *ctx;
        let ni = node_inspect(n.cast())?;
        if ni.tag == TAG_PARAM {
            for (id, arg) in crate::plan::unnest::host::list_ints(c.par_param.cast())
                .zip(crate::plan::unnest::host::list_ptrs(c.args.cast()))
            {
                if ni.i32s[0] == PARAM_EXEC && ni.i32s[1] == id {
                    return pg_copy(arg);
                }
            }
            c.ok = false;
            return Ok(n.cast());
        }
        mutator_recurse(n.cast(), (outer_terms_cb as *mut u8).cast(), ctx.cast())
    }
}
unsafe extern "C" fn outer_terms_cb(
    n: *mut sift_abi::PgNode,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    sift_pg_base::ffi_catch_or!(core::ptr::null_mut(), unsafe {
        let res = outer_terms_node(n.cast(), ctx.cast());
        cb_finish((res).map(|p| p.cast()), n.cast(), st, err)
    })
}
pub fn unnest_exists_rte_inner(
    rte_ptr: *const sift_abi::PgNode,
    sp_ptr: *const sift_abi::PgNode,
    out: &mut CSiftAggElemRte,
) -> Result<bool, SiftError> {
    let rte = node_inspect(rte_ptr.cast())?;
    let functions = rte.ptrs[0].cast();
    if rte.i32s[0] != RTE_FUNCTION || rte.i32s[2] != 0 || list_len(functions)? != 1 {
        return Ok(false);
    }
    let rtf_ptr = list_first(functions)?;
    let rtf = node_inspect(rtf_ptr)?;
    let fe = node_inspect(rtf.ptrs[0].cast_const().cast())?;
    if fe.tag != TAG_FUNCEXPR || list_len(fe.ptrs[0].cast())? != 1 {
        return Ok(false);
    }
    let sp = node_inspect(sp_ptr.cast())?;
    let mut ctx = OuterTermsCtx {
        par_param: sp.ptrs[1],
        args: sp.ptrs[2],
        ok: true,
    };
    let array = outer_terms_node(list_first(fe.ptrs[0].cast())?, &mut ctx)?;
    Ok(ctx.ok && unnest_rte_function_inner(rtf_ptr.cast(), array.cast_const().cast(), out)?)
}
pub unsafe extern "C" fn sift_agg_unnest_exists_rte(
    rte: *const RangeTblEntry,
    sp: *const SubPlan,
    out: *mut CSiftAggElemRte,
) -> bool {
    pg_call_ret(false, || unsafe {
        unnest_exists_rte_inner(rte.cast(), sp.cast(), &mut *out)
    })
}
pub unsafe fn seed_recordset(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    e: &mut CSiftAggXElem,
    rte: &CSiftAggElemRte,
    key: *const c_char,
    att: c_int,
    names: &mut *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p);
    unsafe {
        let r = &*pv.leaves;
        let len = *pv.sch_natts as usize + 1;
        if !crate::guard::opt_slice(r.json, len)[att as usize] {
            return Ok(false);
        }
        e.group_leaf = sift_agg_unnest_group_of(pv.leaves, att, key);
        if e.group_leaf < 0 {
            return Ok(false);
        }
        let first = crate::guard::opt_slice(r.first, len)[att as usize];
        let nleaves = crate::guard::opt_slice(r.nleaves, len)[att as usize];
        let schema = &*r.schema;
        let cols = schema.cols;
        for d in crate::guard::opt_slice(cols.add(first as usize), nleaves as usize) {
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
        let names_iter = crate::plan::unnest::host::list_ptrs(rte.names.cast());
        let n = names_iter.len() as c_int;
        let mut kinds = crate::plan::unnest::host::list_ints(rte.kinds.cast());
        for (c, (nm, t)) in names_iter
            .zip(crate::plan::unnest::host::list_oids(rte.types.cast()))
            .enumerate()
        {
            let s = node_inspect(nm)?.cstr;
            let leaf = sift_agg_unnest_member_leaf(pv.leaves, att, e.group_leaf, s);
            let kind = kinds.next().is_some_and(|v| v != 0);
            if leaf < 0 || (!kind && !sift_agg_leaf_holds(t, -1, cols.add(leaf as usize))) {
                return Ok(false);
            }
            e.col_leaf[c] = leaf;
            e.col_type[c] = t;
            e.col_kind[c] = kind;
            *names = lappend((*names).cast(), make_string_cstr(s)?)?.cast();
        }
        e.ncols = n;
        Ok(true)
    }
}
fn array_column(
    ix: *const sift_abi::HostIndexOptInfo,
    array: *const sift_abi::PgNode,
    exprs: bool,
) -> Result<c_int, SiftError> {
    let mut r = requests::PathInfo::default();
    r.arg0 = ix as *mut sift_abi::PgNode;
    let info = r.execute()?;
    let ncols = info.i32s[0];
    let keys = info.arg0.cast::<i32>();
    let indexprs = info.arg1;
    let an = node_inspect(array.cast())?;
    let mut k = 0;
    let keys = unsafe { crate::guard::opt_slice(keys, ncols as usize) };
    for (i, &ik) in keys.iter().enumerate() {
        let matched = if ik != 0 {
            an.tag == TAG_VAR && ik == an.i32s[1]
        } else {
            exprs && an.tag != TAG_VAR && pg_equal(array.cast(), list_nth(indexprs.cast(), k)?)?
        };
        if matched {
            return Ok(i as i32);
        }
        if ik == 0 {
            k += 1;
        }
    }
    Ok(-1)
}
pub unsafe fn rte_column(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    rte: &CSiftAggElemRte,
    key_out: &mut *const c_char,
) -> Result<c_int, SiftError> {
    let pv = agg_plan_view(p);
    unsafe {
        let exprs = pv.has_jsonb();
        let mut i = if !rte.key.is_null() {
            array_column((*pv.index).cast(), rte.base.cast(), exprs)?
        } else {
            -1
        };
        *key_out = rte.key;
        if i < 0 {
            i = array_column((*pv.index).cast(), rte.array.cast(), exprs)?;
            *key_out = ptr::null();
        }
        Ok(i)
    }
}
pub unsafe fn table_column(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    rte: &CSiftAggElemRte,
    key_out: &mut *const c_char,
) -> Result<c_int, SiftError> {
    let pv = agg_plan_view(p);
    let vn = node_inspect(rte.base.cast())?;
    *key_out = rte.key;
    let natts = unsafe { *pv.sch_natts };
    if vn.tag == TAG_VAR && vn.i32s[1] > 0 && vn.i32s[1] <= natts {
        Ok(vn.i32s[1])
    } else {
        Ok(0)
    }
}
