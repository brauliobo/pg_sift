use crate::hooks::{
    SiftRsUnPathCompileCnfArgs, sift_rs_un_path_commute_op, sift_rs_un_path_compile_cnf, sift_rs_un_path_expand_atom,
    sift_rs_un_path_validate_ints,
};
use crate::pg::NodeOpt;
use crate::plan::abi::join::CSiftAggElemRte;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::unnest::{
    BOOL_BTREE_FAM_OID, CLit, CSiftAggPathBound, INDEX_VAR, JBV_BINARY, JBV_NUMERIC, JBV_STRING, JSONPATH_LAX, OR_EXPR,
    SIFT_AGG_ELEM_VATT, SIFT_AGG_XPARTS, TEXT_BTREE_FAM_OID, UN_JPI_AND, UN_JPI_FILTER, UN_JPI_NOT, UN_JPI_OR,
    WJB_BEGIN_OBJECT, WJB_ELEM, WJB_KEY, WJB_VALUE,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::{
    DEFAULT_COLLATION_OID, F_JSONB_EXISTS, F_JSONB_EXISTS_ANY, F_JSONB_PATH_EXISTS, INTEGER_BTREE_FAM_OID,
};
use crate::plan::fields::Child;
use crate::plan::host::pg;
use crate::plan::qual::exports::sift_agg_json_text_unambiguous;
use crate::plan::unnest::elements::{array_test_call_inner, array_test_parts_inner};
use crate::plan::unnest::host::{
    TAG_CONST, TAG_OPEXPR, TAG_VAR, check_stack_and_interrupts, func_args, get_negator, get_typlenbyvalalign,
    jb_iter_init, jb_iter_next_buf, jb_lit_buf, lappend, list_first, list_len, list_make1, list_member, list_nodes,
    list_nth, list_ptrs, make_bool_expr, make_const, make_opclause, make_var, mcxt_alloc, node_append, node_children,
    node_inspect, node_list_ref, node_list1, strip_relabel,
};
use crate::plan::unnest::jsonb::unnest_rte_col_inner;
use crate::plan::unnest::jsonb_seed::unnest_member_type_inner;
use crate::plan::unnest::path::{
    PATH_AST_MAX_ATOMS, PATH_AST_MAX_NODES, PATH_CNF_CLAUSES, PATH_CNF_TERMS, call_func, call_path, contains_call,
    exists_call, jpi_size, numeric_int, path_head, pattern_array, pattern_scalars,
};
use crate::plan::unnest::{NodeList, PlanResult};
use core::ffi::{CStr, c_char, c_int};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::agg::{SCMP_EQ, SCMP_NE};
use sift_abi::pg::{
    BOOLOID, BTEQUAL_STRATEGY_NUMBER, BTGREATER_STRATEGY_NUMBER, BTGREATEREQUAL_STRATEGY_NUMBER,
    BTLESS_STRATEGY_NUMBER, BTLESSEQUAL_STRATEGY_NUMBER, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID,
};
use sift_abi::{PgList, PgNode};
use sift_agg_exec::unnest::path::{PathAtomSpec, PathExprNode, PathPredTerm};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggExt;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
fn lit_datum(typid: u32, lit: Option<&CLit>, iv: i64, fv: f64) -> PlanResult<u64> {
    match typid {
        TEXTOID => {
            let l = lit.ok_or_else(|| SiftError::invariant("missing text literal"))?;
            Ok(pg::text_with_len(l.s as *mut PgNode, l.len.into())? as usize as u64)
        }
        BOOLOID => Ok(u64::from(lit.is_some_and(|l| l.b))),
        FLOAT8OID => Ok(fv.to_bits()),
        _ => Ok(sift_abi::datum::from_int(typid, iv) as u64),
    }
}
pub fn unnest_cmp_pred_inner<'un>(col: c_int, typid: u32, op: i32, value: u64) -> PlanResult<NodeOpt<'un>> {
    const STRAT: [i32; 6] = [
        BTEQUAL_STRATEGY_NUMBER,
        0,
        BTLESS_STRATEGY_NUMBER,
        BTLESSEQUAL_STRATEGY_NUMBER,
        BTGREATER_STRATEGY_NUMBER,
        BTGREATEREQUAL_STRATEGY_NUMBER,
    ];
    let family = if typid == FLOAT8OID {
        crate::plan::host::pg::type_cache(u64::from(typid), 0x200)?.btree_family as u32
    } else if typid == TEXTOID {
        TEXT_BTREE_FAM_OID
    } else if typid == BOOLOID {
        BOOL_BTREE_FAM_OID
    } else {
        INTEGER_BTREE_FAM_OID
    };
    let coll = if typid == TEXTOID { DEFAULT_COLLATION_OID } else { 0 };
    let eq = crate::plan::host::pg::family_member(
        u64::from(family),
        u64::from(typid),
        u64::from(typid),
        i64::from(BTEQUAL_STRATEGY_NUMBER),
    )? as u32;
    let opno = if op == SCMP_NE {
        get_negator(eq)?
    } else {
        crate::plan::host::pg::family_member(
            u64::from(family),
            u64::from(typid),
            u64::from(typid),
            i64::from(STRAT[op as usize]),
        )? as u32
    };
    let (len, byval, _) = get_typlenbyvalalign(typid)?;
    let lhs = make_var(INDEX_VAR as u32, SIFT_AGG_ELEM_VATT + col, typid, -1, coll, 0)?;
    let rhs = make_const(typid, -1, coll, i32::from(len), value, false, byval)?;
    make_opclause(opno, BOOLOID, false, lhs, rhs, 0, coll, true)
}
struct PathCtx<'a> {
    p: &'a CAggPlan,
    rte: &'a mut CSiftAggElemRte,
    vars: NodeOpt<'a>,
    strict: bool,
    keyed: bool,
    ok: bool,
}
fn fill_atom_spec(c: &mut PathCtx<'_>, key: &CStr, op: i32, lit: &CLit, out: &mut PathAtomSpec) -> PlanResult<bool> {
    let mut astext = false;
    let typ = unnest_member_type_inner(c.p, c.rte, Some(key), &mut astext)?;
    *out = PathAtomSpec {
        num_int_val: 0,
        num_f8_val: 0.0,
        member_type: typ,
        op,
        vcol: -1,
        kcol: -1,
        lit_kind: lit.kind as u8,
        astext,
        text_unambiguous: false,
        num_int_ok: false,
        num_f8_ok: false,
        _pad: [0; 3],
    };
    if typ == 0 {
        return Ok(false);
    }
    if lit.kind as u8 == b's' && astext {
        let dup = pg::duplicate_n(lit.s as *mut PgNode, lit.len as u64)?;
        // SAFETY: `dup` is the NUL-terminated copy of the literal made above.
        out.text_unambiguous = unsafe { sift_agg_json_text_unambiguous(dup.cast()) };
    } else if lit.kind as u8 == b'n' {
        if typ == FLOAT8OID {
            let fo = pg::finite_double(lit.num.cast())?;
            out.num_f8_val = fo.value;
            out.num_f8_ok = fo.finite != 0;
        } else if matches!(typ, INT2OID | INT4OID | INT8OID)
            && let Some(iv) = numeric_int(unsafe { PgRef::from_raw(lit.num.cast()) })?
        {
            out.num_int_val = iv;
            out.num_int_ok = true;
        }
    }
    out.vcol = unnest_rte_col_inner(c.rte, key, typ, false)?;
    out.kcol = unnest_rte_col_inner(c.rte, key, INT8OID, true)?;
    Ok(out.vcol >= 0 && out.kcol >= 0)
}
fn term_to_expr<'un>(t: &PathPredTerm, atoms: &[PathAtomSpec], lits: &[CLit]) -> PlanResult<NodeOpt<'un>> {
    if t.is_kind {
        unnest_cmp_pred_inner(t.col, INT8OID, SCMP_EQ, t.arg as u64)
    } else {
        let idx = t.arg as usize;
        let d = lit_datum(t.typid, Some(&lits[idx]), atoms[idx].num_int_val, atoms[idx].num_f8_val)?;
        unnest_cmp_pred_inner(t.col, t.typid, t.op, d)
    }
}
fn path_atom_spec_zero() -> PathAtomSpec {
    let mut spec: PathAtomSpec = PathAtomSpec::default();
    spec.vcol = -1;
    spec.kcol = -1;
    spec
}
fn atom_clause<'un>(c: &mut PathCtx<'_>, key: &CStr, op: i32, lit: &CLit, neg: bool) -> PlanResult<NodeList<'un>> {
    let mut spec = path_atom_spec_zero();
    let mut terms = [PathPredTerm { col: 0, typid: 0, op: 0, arg: 0, is_kind: false, _pad: [0; 3] }; 4];
    if !(fill_atom_spec(c, key, op, lit, &mut spec)?) {
        c.ok = false;
        return Ok(PgListRef::NIL);
    }
    let nt = sift_rs_un_path_expand_atom(&spec, 0, neg, &mut terms[..4]);
    if nt < 0 {
        c.ok = false;
        return Ok(PgListRef::NIL);
    }
    let mut out = None;
    for t in &terms[..nt as usize] {
        out = node_append(out, term_to_expr(t, slice::from_ref(&spec), slice::from_ref(lit))?)?;
    }
    Ok(node_list_ref(out))
}
fn parse_filter_ast(
    c: &mut PathCtx<'_>,
    nodes: &mut Vec<PathExprNode>,
    atoms: &mut Vec<PathAtomSpec>,
    lits: &mut Vec<CLit>,
    v_buf: &mut [u8],
    v_type: i32,
) -> PlanResult<i32> {
    unsafe {
        check_stack_and_interrupts()?;
        if pg::path_has_next(v_buf.as_mut_ptr().cast())? != 0 || nodes.len() >= PATH_AST_MAX_NODES {
            c.ok = false;
            return Ok(-1);
        }
        let sz = v_buf.len();
        if v_type == UN_JPI_NOT {
            let mut l_buf = vec![0u8; sz];
            let lt = pg::path_arg(v_buf.as_mut_ptr().cast(), l_buf.as_mut_ptr().cast())? as i32;
            let li = parse_filter_ast(c, nodes, atoms, lits, &mut l_buf, lt)?;
            if !c.ok || nodes.len() >= PATH_AST_MAX_NODES {
                c.ok = false;
                return Ok(-1);
            }
            let idx = nodes.len() as i32;
            nodes.push(PathExprNode { lhs: li as u16, rhs: 0, kind: 1, _pad: 0 });
            return Ok(idx);
        }
        let mut op = pg::path_compare(v_buf.as_mut_ptr().cast())? as i32;
        if op < 0 && v_type != UN_JPI_AND && v_type != UN_JPI_OR {
            c.ok = false;
            return Ok(-1);
        }
        let mut l_buf = vec![0u8; sz];
        let mut r_buf = vec![0u8; sz];
        let lo = pg::path_args(v_buf.as_mut_ptr().cast(), l_buf.as_mut_ptr().cast(), r_buf.as_mut_ptr().cast())?;
        if op < 0 {
            let li = parse_filter_ast(c, nodes, atoms, lits, &mut l_buf, lo.lhs as i32)?;
            let ri = if c.ok { parse_filter_ast(c, nodes, atoms, lits, &mut r_buf, lo.rhs as i32)? } else { -1 };
            if !c.ok || nodes.len() >= PATH_AST_MAX_NODES {
                c.ok = false;
                return Ok(-1);
            }
            let idx = nodes.len() as i32;
            nodes.push(PathExprNode {
                lhs: li as u16,
                rhs: ri as u16,
                kind: if v_type == UN_JPI_AND { 2 } else { 3 },
                _pad: 0,
            });
            return Ok(idx);
        }
        let mut lit = CLit { kind: 0, s: ptr::null(), len: 0, num: ptr::null_mut(), b: false };
        let get_key = |buf: &mut [u8]| -> PlanResult<*mut c_char> { Ok(pg::path_key(buf.as_mut_ptr().cast())?.cast()) };
        let get_lit = |buf: &mut [u8], vars: NodeOpt<'_>, out: &mut CLit| -> PlanResult<bool> {
            Ok(pg::path_literal(buf.as_mut_ptr().cast(), vars.as_ptr(), ptr::from_mut(out).cast())? != 0)
        };
        let lk = get_key(&mut l_buf)?;
        let key = if !lk.is_null() && get_lit(&mut r_buf, c.vars, &mut lit)? {
            CStr::from_ptr(lk)
        } else {
            let rk = get_key(&mut r_buf)?;
            if !rk.is_null() && get_lit(&mut l_buf, c.vars, &mut lit)? {
                op = sift_rs_un_path_commute_op(op);
                CStr::from_ptr(rk)
            } else {
                c.ok = false;
                return Ok(-1);
            }
        };
        if atoms.len() >= PATH_AST_MAX_ATOMS || nodes.len() >= PATH_AST_MAX_NODES {
            c.ok = false;
            return Ok(-1);
        }
        let mut spec = path_atom_spec_zero();
        if !fill_atom_spec(c, key, op, &lit, &mut spec)? {
            c.ok = false;
            return Ok(-1);
        }
        let atom_idx = atoms.len() as u16;
        atoms.push(spec);
        lits.push(lit);
        let idx = nodes.len() as i32;
        nodes.push(PathExprNode { lhs: atom_idx, rhs: 0, kind: 4, _pad: 0 });
        Ok(idx)
    }
}
fn path_clauses<'un>(c: &mut PathCtx<'_>, e: NodeOpt<'un>) -> PlanResult<NodeList<'un>> {
    let args = func_args(e);
    let mut silent = true;
    if call_func(e)? == F_JSONB_PATH_EXISTS {
        if args.len() != 4 {
            return Ok(PgListRef::NIL);
        }
        let arg = node_inspect(strip_relabel(crate::pg::opt_abi(args.get(3)))?)?;
        if arg.tag != TAG_CONST || arg.i32s[2] != 0 {
            return Ok(PgListRef::NIL);
        }
        silent = arg.u64s[0] != 0;
        let vo = pg::path_vars(args.get(2).as_ptr().cast())?;
        c.vars = unsafe { PgRef::from_raw(vo.vars.cast()) };
        c.ok = vo.ok != 0;
    }
    let Some((jp, hdr)) = call_path(e)? else { return Ok(PgListRef::NIL) };
    if !c.ok {
        return Ok(PgListRef::NIL);
    }
    c.strict = (hdr & JSONPATH_LAX) == 0;
    let sz = jpi_size()?;
    let mut any_buf = vec![0u8; sz];
    let mut filt_buf = vec![0u8; sz];
    let mut expr_buf = vec![0u8; sz];
    let mut key = None;
    if !path_head(jp, &mut any_buf, &mut key)? || (c.strict && key.is_some() && !silent) {
        return Ok(PgListRef::NIL);
    }
    let no = pg::path_next(any_buf.as_mut_ptr().cast(), filt_buf.as_mut_ptr().cast())?;
    if no.found == 0 || no.kind as i32 != UN_JPI_FILTER {
        return Ok(PgListRef::NIL);
    }
    if pg::path_has_next(filt_buf.as_mut_ptr().cast())? != 0 {
        return Ok(PgListRef::NIL);
    }
    c.keyed = key.is_some();
    let et = pg::path_arg(filt_buf.as_mut_ptr().cast(), expr_buf.as_mut_ptr().cast())? as i32;
    let mut nodes = Vec::new();
    let mut atoms = Vec::new();
    let mut lits = Vec::new();
    let root = parse_filter_ast(c, &mut nodes, &mut atoms, &mut lits, &mut expr_buf, et)?;
    drop((any_buf, filt_buf, expr_buf));
    let mut offs = [0i32; PATH_CNF_CLAUSES + 1];
    let mut terms = vec![
        PathPredTerm { col: 0, typid: 0, op: 0, arg: 0, is_kind: false, _pad: [0; 3] };
        PATH_CNF_CLAUSES * PATH_CNF_TERMS
    ];
    let mut nclauses = 0i32;
    if !c.ok
        || root < 0
        || !sift_rs_un_path_compile_cnf(SiftRsUnPathCompileCnfArgs {
            nodes: &nodes,
            atoms: &atoms,
            root_idx: root,
            strict: c.strict,
            clause_offs_out: &mut offs,
            max_clauses: PATH_CNF_CLAUSES as i32,
            terms_out: &mut terms,
            nclauses_out: &mut nclauses,
        })
    {
        c.ok = false;
        return Ok(PgListRef::NIL);
    }
    let mut out = None;
    for ci in 0..nclauses as usize {
        let mut cl = None;
        for ti in offs[ci] as usize..offs[ci + 1] as usize {
            cl = node_append(cl, term_to_expr(&terms[ti], &atoms, &lits)?)?;
        }
        out = node_append(out, cl)?;
    }
    Ok(node_list_ref(out))
}
fn object_clauses<'un>(c: &mut PathCtx<'_>, obj: NodeOpt<'un>, jbv_sz: usize) -> PlanResult<NodeOpt<'un>> {
    let mut it = jb_iter_init(obj)?;
    let mut k_buf = vec![0u8; jbv_sz];
    let mut v_buf = vec![0u8; jbv_sz];
    let o0 = jb_iter_next_buf(it, Some(&mut v_buf), true)?;
    it = o0.iterator;
    if o0.token != WJB_BEGIN_OBJECT {
        return Ok(None);
    }
    let mut out = None;
    loop {
        let ok = jb_iter_next_buf(it, Some(&mut k_buf), true)?;
        it = ok.iterator;
        if ok.token != WJB_KEY {
            break;
        }
        let ov = jb_iter_next_buf(it, Some(&mut v_buf), true)?;
        it = ov.iterator;
        if ov.token != WJB_VALUE {
            return Ok(None);
        }
        let Some(lit) = jb_lit_buf(&v_buf)? else { return Ok(None) };
        let key_cstr: *mut c_char = pg::duplicate_n(ok.data.as_ptr(), ok.len as u64)?.cast();
        if key_cstr.is_null() {
            return Ok(None);
        }
        let clause = unsafe { atom_clause(c, CStr::from_ptr(key_cstr), SCMP_EQ, &lit, false)? };
        if !c.ok {
            return Ok(None);
        }
        out = node_append(out, clause.node_opt())?;
    }
    Ok(out)
}
fn contains_parts<'un>(c: &mut PathCtx<'_>, e: NodeOpt<'un>) -> PlanResult<NodeList<'un>> {
    let Some((arr, sz)) = pattern_array(e)? else { return Ok(PgListRef::NIL) };
    if sz as usize > SIFT_AGG_XPARTS {
        return Ok(PgListRef::NIL);
    }
    let jbv_sz = { pg::json_sizes()?.value as usize };
    let mut it = jb_iter_init(arr)?;
    it = jb_iter_next_buf(it, None, true)?.iterator;
    let mut parts = None;
    loop {
        let o = jb_iter_next_buf(it, None, true)?;
        it = o.iterator;
        if o.token != WJB_ELEM {
            break;
        }
        let part = if o.kind == JBV_BINARY { object_clauses(c, o.data, jbv_sz)? } else { None };
        if part.is_none() {
            return Ok(PgListRef::NIL);
        }
        parts = node_append(parts, part)?;
    }
    Ok(node_list_ref(parts))
}
fn part_quals<'un>(clauses: NodeList<'un>) -> PlanResult<NodeList<'un>> {
    let mut quals = None;
    for clause in list_nodes(clauses.node_opt()) {
        let q = if list_len(clause)? == 1 { list_first(clause)? } else { make_bool_expr(OR_EXPR, clause, -1)? };
        quals = node_append(quals, q)?;
    }
    Ok(node_list_ref(quals))
}
fn exists_keys<'un>(e: NodeOpt<'un>) -> PlanResult<NodeList<'un>> {
    let args = func_args(e);
    let k = node_inspect(strip_relabel(crate::pg::opt_abi(args.get(1)))?)?;
    if k.tag != TAG_CONST || k.i32s[2] != 0 {
        return Ok(PgListRef::NIL);
    }
    if call_func(e)? == F_JSONB_EXISTS {
        return list_make1(core::ptr::with_exposed_provenance_mut(k.u64s[0] as usize))
            .map(|p| unsafe { PgListRef::from_raw(p.cast()) });
    }
    let dec = unsafe { sift_pg_base::pg::planner::array_values(k.u64s[0] as usize)? };
    let n = dec.count;
    let (el, nl) = unsafe {
        (crate::guard::opt_slice::<u64>(dec.values.cast(), n as usize), crate::guard::opt_slice(dec.nulls, n as usize))
    };
    let mut keys = ptr::null_mut();
    for (&is_null, &val) in nl.iter().zip(el) {
        if is_null {
            return Ok(PgListRef::NIL);
        }
        keys = lappend(keys, core::ptr::with_exposed_provenance_mut(val as usize))?;
    }
    Ok(unsafe { PgListRef::from_raw(keys.cast()) })
}
fn string_parts<'un>(c: &PathCtx<'_>, strings: NodeList<'un>, any: bool) -> PlanResult<NodeList<'un>> {
    let mut astext = false;
    let mt = unnest_member_type_inner(c.p, c.rte, None, &mut astext)?;
    let strings_iter = list_ptrs(strings.as_ptr().cast());
    if strings.is_empty() || strings_iter.len() > SIFT_AGG_XPARTS || mt != TEXTOID || astext {
        return Ok(PgListRef::NIL);
    }
    let mut preds = None;
    for s in strings_iter {
        preds = node_append(preds, unnest_cmp_pred_inner(0, TEXTOID, SCMP_EQ, (s) as usize as u64)?)?;
    }
    if any {
        return Ok(node_list_ref(node_list1(node_list1(preds)?)?));
    }
    let mut parts = None;
    for item in list_nodes(preds) {
        parts = node_append(parts, node_list1(node_list1(item)?)?)?;
    }
    Ok(node_list_ref(parts))
}
fn int_parts<'un>(c: &PathCtx<'_>, ints: NodeList<'un>) -> PlanResult<NodeList<'un>> {
    let mut astext = false;
    let typ = unnest_member_type_inner(c.p, c.rte, None, &mut astext)?;
    let n = ints.len() as i32;
    if ints.len() > SIFT_AGG_XPARTS {
        return Ok(PgListRef::NIL);
    }
    let mut raw = [0i64; SIFT_AGG_XPARTS];
    let mut valid = [0i64; SIFT_AGG_XPARTS];
    for (i, item) in list_nodes(ints.node_opt()).enumerate() {
        raw[i] = node_inspect(item)?.u64s[0] as i64;
    }
    let nv = sift_rs_un_path_validate_ints(&raw[..n as usize], typ, &mut valid[..SIFT_AGG_XPARTS]);
    if nv <= 0 {
        return Ok(PgListRef::NIL);
    }
    let mut parts = None;
    for &v in &valid[..nv as usize] {
        let d = lit_datum(typ, None, v, 0.0)?;
        let pred = unnest_cmp_pred_inner(0, typ, SCMP_EQ, d)?;
        parts = node_append(parts, node_list1(node_list1(pred)?)?)?;
    }
    Ok(node_list_ref(parts))
}
pub fn unnest_path_quals_inner<'un>(
    p: &CAggPlan,
    rte: &mut CSiftAggElemRte,
    e: NodeOpt<'un>,
    parts: &mut NodeList<'un>,
) -> PlanResult<bool> {
    let mut c = PathCtx { p, rte, vars: None, strict: false, keyed: false, ok: true };
    let fid = call_func(e)?;
    let clauses = if array_test_call_inner(e)? {
        array_test_parts_inner(e)?
    } else if exists_call(fid) {
        string_parts(&c, exists_keys(e)?, fid == F_JSONB_EXISTS_ANY)?.node_opt()
    } else {
        let strings = pattern_scalars(e, JBV_STRING)?;
        if !strings.is_empty() {
            string_parts(&c, strings, false)?.node_opt()
        } else {
            let ints = pattern_scalars(e, JBV_NUMERIC)?;
            if !ints.is_empty() {
                int_parts(&c, ints)?.node_opt()
            } else if contains_call(fid) {
                contains_parts(&mut c, e)?.node_opt()
            } else {
                node_list1(path_clauses(&mut c, e)?.node_opt())?
            }
        }
    };
    if !c.ok || clauses.is_none() || list_member(clauses, None)? {
        return Ok(false);
    }
    let mut parts_node = (*parts).node_opt();
    for i_item in list_nodes(clauses) {
        parts_node = node_append(parts_node, part_quals(node_list_ref(i_item))?.node_opt())?;
    }
    *parts = node_list_ref(parts_node);
    Ok(true)
}
fn collect_path_bound<'un>(expr: NodeOpt<'un>, stream: c_int, bounds: &mut NodeOpt<'un>) -> PlanResult<()> {
    if expr.is_none() {
        return Ok(());
    }
    let en = node_inspect(expr)?;
    if en.tag == TAG_OPEXPR && list_len(en.child(0))? == 2 {
        let v = node_inspect(list_first(en.child(0))?)?;
        let c = node_inspect(list_nth(en.child(0), 1)?)?;
        if v.tag == TAG_VAR
            && v.u32s[0] == FLOAT8OID
            && v.i32s[1] >= SIFT_AGG_ELEM_VATT
            && c.tag == TAG_CONST
            && c.u32s[0] == FLOAT8OID
            && c.i32s[2] == 0
        {
            let b = mcxt_alloc(None, size_of::<CSiftAggPathBound>(), false)?.as_ptr().cast::<CSiftAggPathBound>();
            unsafe {
                *b = CSiftAggPathBound {
                    stream,
                    slot: v.i32s[1] - SIFT_AGG_ELEM_VATT,
                    value: f64::from_bits(c.u64s[0]),
                };
            }
            *bounds = unsafe { PgRef::from_raw(lappend(bounds.as_ptr(), b.cast())?) };
        }
    }
    for item in list_nodes(node_children(expr)?) {
        collect_path_bound(item, stream, bounds)?;
    }
    Ok(())
}
pub unsafe extern "C" fn sift_agg_unnest_path_bounds(x_ptr: *const CSiftAggExt) -> *mut PgList {
    pg_call_ret(ptr::null_mut(), || unsafe {
        let Some(x) = x_ptr.as_ref() else { return Ok(ptr::null_mut()) };
        let mut bounds = None;
        for (i, test) in list_ptrs(x.test_quals.cast()).enumerate() {
            let test_ref = PgRef::from_raw(test.cast());
            if list_nth(test_ref, 1)?.is_some() {
                collect_path_bound(list_first(test_ref)?, x.test[i].stream, &mut bounds)?;
            }
        }
        Ok(bounds.as_ptr().cast())
    })
}
