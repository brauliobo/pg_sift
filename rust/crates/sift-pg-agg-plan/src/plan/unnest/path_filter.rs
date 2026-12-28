use crate::hooks::{
    SiftRsUnPathCompileCnfArgs, sift_rs_un_path_commute_op, sift_rs_un_path_compile_cnf,
    sift_rs_un_path_expand_atom, sift_rs_un_path_recheck_rows, sift_rs_un_path_validate_ints,
};
use crate::plan::abi::join::CSiftAggElemRte;
use crate::plan::abi::unnest::{
    BOOL_BTREE_FAM_OID, CLit, CSiftAggPathBound, INDEX_VAR, JBV_BINARY, JBV_NUMERIC, JBV_STRING,
    JSONPATH_LAX, OR_EXPR, SIFT_AGG_ELEM_VATT, SIFT_AGG_XPARTS, TEXT_BTREE_FAM_OID, UN_JPI_AND,
    UN_JPI_FILTER, UN_JPI_NOT, UN_JPI_OR, WJB_BEGIN_OBJECT, WJB_ELEM, WJB_KEY, WJB_VALUE,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::{
    DEFAULT_COLLATION_OID, F_JSONB_EXISTS, F_JSONB_EXISTS_ANY, F_JSONB_PATH_EXISTS,
    INTEGER_BTREE_FAM_OID,
};
use crate::plan::unnest::elements::{array_test_call_inner, array_test_parts_inner};
use crate::plan::unnest::host::UNNEST_TAG_CONST as TAG_CONST;
use crate::plan::unnest::host::UNNEST_TAG_OPEXPR as TAG_OPEXPR;
use crate::plan::unnest::host::UNNEST_TAG_VAR as TAG_VAR;
use crate::plan::unnest::host::{
    MakeOpclauseArgs, check_stack_and_interrupts, deconstruct_array_datum, func_args, get_negator,
    get_typlenbyvalalign, jb_iter_init, jb_iter_next, jb_lit, lappend, list_len, list_make1,
    list_member, list_nth, make_bool_expr, make_const, make_opclause, make_var, mcxt_alloc,
    node_children, node_inspect, requests, strip_relabel,
};
use crate::plan::unnest::jsonb::unnest_rte_col_inner;
use crate::plan::unnest::jsonb_seed::unnest_member_type_inner;
use crate::plan::unnest::path::{
    PATH_AST_MAX_ATOMS, PATH_AST_MAX_NODES, PATH_CNF_CLAUSES, PATH_CNF_TERMS, call_func, call_path,
    contains_call, exists_call, jpi_size, numeric_int, path_head, pattern_array, pattern_scalars,
};
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::agg::{SCMP_EQ, SCMP_NE};
use sift_abi::pg::{
    BOOLOID, BTEQUAL_STRATEGY_NUMBER, BTGREATER_STRATEGY_NUMBER, BTGREATEREQUAL_STRATEGY_NUMBER,
    BTLESS_STRATEGY_NUMBER, BTLESSEQUAL_STRATEGY_NUMBER, FLOAT8OID, INT2OID, INT4OID, INT8OID,
    TEXTOID,
};
use sift_agg_exec::unnest::path::{PathAtomSpec, PathExprNode, PathPredTerm};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggExt;
use sift_pg_base::guard::opt_slice;
fn lit_datum(typid: u32, lit: Option<&CLit>, iv: i64, fv: f64) -> Result<u64, SiftError> {
    match typid {
        TEXTOID => {
            let l = lit.ok_or_else(|| SiftError::invariant("missing text literal"))?;
            let mut tr = requests::Datum::default();
            tr.i32s[0] = 3;
            tr.i32s[1] = l.len;
            tr.arg0 = l.s.cast_mut().cast();
            Ok((tr.execute()?.arg0) as usize as u64)
        }
        BOOLOID => Ok(u64::from(lit.is_some_and(|l| l.b))),
        INT2OID => Ok((iv as i16) as u16 as u64),
        INT4OID => Ok((iv as i32) as u32 as u64),
        FLOAT8OID => Ok(fv.to_bits()),
        _ => Ok(iv as u64),
    }
}
pub fn unnest_cmp_pred_inner(
    col: c_int,
    typid: u32,
    op: i32,
    value: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    const STRAT: [i32; 6] = [
        BTEQUAL_STRATEGY_NUMBER,
        0,
        BTLESS_STRATEGY_NUMBER,
        BTLESSEQUAL_STRATEGY_NUMBER,
        BTGREATER_STRATEGY_NUMBER,
        BTGREATEREQUAL_STRATEGY_NUMBER,
    ];
    let family = if typid == FLOAT8OID {
        let mut fr = requests::TypeCache::default();
        fr.u32s[0] = typid;
        fr.execute(16)?.u64s[0] as u32
    } else if typid == TEXTOID {
        TEXT_BTREE_FAM_OID
    } else if typid == BOOLOID {
        BOOL_BTREE_FAM_OID
    } else {
        INTEGER_BTREE_FAM_OID
    };
    let coll = if typid == TEXTOID {
        DEFAULT_COLLATION_OID
    } else {
        0
    };
    let mut eqr = requests::FamilyMember::default();
    eqr.u32s[0] = family;
    eqr.u32s[1] = typid;
    eqr.u32s[2] = typid;
    eqr.i32s[0] = BTEQUAL_STRATEGY_NUMBER;
    let eq = eqr.execute()?.u64s[0] as u32;
    let opno = if op == SCMP_NE {
        get_negator(eq)?
    } else {
        let mut or = requests::FamilyMember::default();
        or.u32s[0] = family;
        or.u32s[1] = typid;
        or.u32s[2] = typid;
        or.i32s[0] = STRAT[op as usize];
        or.execute()?.u64s[0] as u32
    };
    let (len, byval, _) = get_typlenbyvalalign(typid)?;
    let lhs = make_var(
        INDEX_VAR as u32,
        SIFT_AGG_ELEM_VATT + col,
        typid,
        -1,
        coll,
        0,
    )?;
    let rhs = make_const(typid, -1, coll, i32::from(len), value, false, byval)?;
    make_opclause(MakeOpclauseArgs {
        opno,
        resulttype: BOOLOID,
        retset: false,
        left: lhs,
        right: rhs,
        opcollid: 0,
        inputcollid: coll,
        set_funcid: true,
    })
}
struct PathCtx<'a> {
    p: *mut sift_abi::PgNode,
    rte: &'a mut CSiftAggElemRte,
    vars: *const sift_abi::PgNode,
    strict: bool,
    keyed: bool,
    ok: bool,
}
unsafe fn fill_atom_spec(
    c: &mut PathCtx<'_>,
    key: *const c_char,
    op: i32,
    lit: &CLit,
    out: &mut PathAtomSpec,
) -> Result<bool, SiftError> {
    let mut astext = false;
    let typ = unsafe { unnest_member_type_inner(c.p, c.rte, key, &mut astext)? };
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
        let mut dr = requests::Datum::default();
        dr.i32s[0] = 4;
        dr.i32s[1] = lit.len;
        dr.arg0 = lit.s.cast_mut().cast();
        let dup = dr.execute()?.arg0;
        let mut ur = requests::PlanAction::default();
        ur.arg0 = dup;
        out.text_unambiguous = ur.execute(48)?.u64s[0] != 0;
    } else if lit.kind as u8 == b'n' {
        if typ == FLOAT8OID {
            let mut fr = requests::Array::default();
            fr.i32s[0] = 3;
            fr.arg0 = lit.num.cast();
            let fo = fr.execute()?;
            out.num_f8_val = fo.f64s[0];
            out.num_f8_ok = fo.u64s[0] != 0;
        } else if matches!(typ, INT2OID | INT4OID | INT8OID)
            && let Some(iv) = numeric_int(lit.num.cast())?
        {
            out.num_int_val = iv;
            out.num_int_ok = true;
        }
    }
    out.vcol = unnest_rte_col_inner(c.rte, key, typ, false)?;
    out.kcol = unnest_rte_col_inner(c.rte, key, INT8OID, true)?;
    Ok(out.vcol >= 0 && out.kcol >= 0)
}
fn term_to_expr(
    t: &PathPredTerm,
    atoms: &[PathAtomSpec],
    lits: &[CLit],
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if t.is_kind {
        unnest_cmp_pred_inner(t.col, INT8OID, SCMP_EQ, t.arg as u64)
    } else {
        let idx = t.arg as usize;
        let d = lit_datum(
            t.typid,
            Some(&lits[idx]),
            atoms[idx].num_int_val,
            atoms[idx].num_f8_val,
        )?;
        unnest_cmp_pred_inner(t.col, t.typid, t.op, d)
    }
}
fn path_atom_spec_zero() -> PathAtomSpec {
    let mut spec: PathAtomSpec = PathAtomSpec::default();
    spec.vcol = -1;
    spec.kcol = -1;
    spec
}
unsafe fn atom_clause(
    c: &mut PathCtx<'_>,
    key: *const c_char,
    op: i32,
    lit: &CLit,
    neg: bool,
) -> Result<*mut sift_abi::PgList, SiftError> {
    unsafe {
        let mut spec = path_atom_spec_zero();
        let mut terms = [PathPredTerm {
            col: 0,
            typid: 0,
            op: 0,
            arg: 0,
            is_kind: false,
            _pad: [0; 3],
        }; 4];
        if !(fill_atom_spec(c, key, op, lit, &mut spec)?) {
            c.ok = false;
            return Ok(ptr::null_mut());
        }
        let nt = sift_rs_un_path_expand_atom(&spec, 0, neg, terms.as_mut_ptr(), 4);
        if nt < 0 {
            c.ok = false;
            return Ok(ptr::null_mut());
        }
        let mut out = ptr::null_mut();
        for t in &terms[..nt as usize] {
            out = lappend(
                out,
                term_to_expr(t, slice::from_ref(&spec), slice::from_ref(lit))?,
            )?;
        }
        Ok(out.cast())
    }
}
fn parse_filter_ast(
    c: &mut PathCtx<'_>,
    nodes: &mut Vec<PathExprNode>,
    atoms: &mut Vec<PathAtomSpec>,
    lits: &mut Vec<CLit>,
    v_buf: &mut [u8],
    v_type: i32,
) -> Result<i32, SiftError> {
    unsafe {
        check_stack_and_interrupts()?;
        let mut hr = requests::JsonPath::default();
        hr.i32s[0] = 3;
        hr.arg0 = v_buf.as_mut_ptr().cast();
        if hr.execute()?.u64s[0] != 0 || nodes.len() >= PATH_AST_MAX_NODES {
            c.ok = false;
            return Ok(-1);
        }
        let sz = v_buf.len();
        if v_type == UN_JPI_NOT {
            let mut l_buf = vec![0u8; sz];
            let mut ar = requests::JsonPath::default();
            ar.i32s[0] = 4;
            ar.arg0 = v_buf.as_mut_ptr().cast();
            ar.arg1 = l_buf.as_mut_ptr().cast();
            let lt = ar.execute()?.i32s[0];
            let li = parse_filter_ast(c, nodes, atoms, lits, &mut l_buf, lt)?;
            if !c.ok || nodes.len() >= PATH_AST_MAX_NODES {
                c.ok = false;
                return Ok(-1);
            }
            let idx = nodes.len() as i32;
            nodes.push(PathExprNode {
                lhs: li as u16,
                rhs: 0,
                kind: 1,
                _pad: 0,
            });
            return Ok(idx);
        }
        let mut cr = requests::JsonPath::default();
        cr.i32s[0] = 7;
        cr.arg0 = v_buf.as_mut_ptr().cast();
        let mut op = cr.execute()?.u64s[0] as i32;
        if op < 0 && v_type != UN_JPI_AND && v_type != UN_JPI_OR {
            c.ok = false;
            return Ok(-1);
        }
        let mut l_buf = vec![0u8; sz];
        let mut r_buf = vec![0u8; sz];
        let mut lr = requests::JsonPath::default();
        lr.i32s[0] = 5;
        lr.arg0 = v_buf.as_mut_ptr().cast();
        lr.arg1 = l_buf.as_mut_ptr().cast();
        lr.arg2 = r_buf.as_mut_ptr().cast();
        let lo = lr.execute()?;
        if op < 0 {
            let li = parse_filter_ast(c, nodes, atoms, lits, &mut l_buf, lo.i32s[0])?;
            let ri = if c.ok {
                parse_filter_ast(c, nodes, atoms, lits, &mut r_buf, lo.i32s[1])?
            } else {
                -1
            };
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
        let mut lit = CLit {
            kind: 0,
            s: ptr::null(),
            len: 0,
            num: ptr::null_mut(),
            b: false,
        };
        let get_key = |buf: &mut [u8]| -> Result<*mut c_char, SiftError> {
            let mut kr = requests::JsonPath::default();
            kr.i32s[0] = 8;
            kr.arg0 = buf.as_mut_ptr().cast();
            Ok(kr.execute()?.arg0.cast())
        };
        let get_lit = |buf: &mut [u8],
                       vars: *const sift_abi::PgNode,
                       out: &mut CLit|
         -> Result<bool, SiftError> {
            let mut lreq = requests::JsonPath::default();
            lreq.i32s[0] = 9;
            lreq.arg0 = buf.as_mut_ptr().cast();
            lreq.arg1 = vars.cast_mut();
            lreq.arg2 = ptr::from_mut(out).cast();
            Ok(lreq.execute()?.u64s[0] != 0)
        };
        let lk = get_key(&mut l_buf)?;
        let key = if !lk.is_null() && get_lit(&mut r_buf, c.vars, &mut lit)? {
            lk
        } else {
            let rk = get_key(&mut r_buf)?;
            if !rk.is_null() && get_lit(&mut l_buf, c.vars, &mut lit)? {
                op = sift_rs_un_path_commute_op(op);
                rk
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
        nodes.push(PathExprNode {
            lhs: atom_idx,
            rhs: 0,
            kind: 4,
            _pad: 0,
        });
        Ok(idx)
    }
}
unsafe fn path_clauses(
    c: &mut PathCtx<'_>,
    e: *const sift_abi::PgNode,
) -> Result<*mut sift_abi::PgList, SiftError> {
    unsafe {
        let args = func_args(e.cast())?;
        let mut silent = true;
        if call_func(e.cast())? == F_JSONB_PATH_EXISTS {
            if list_len(args.cast())? != 4 {
                return Ok(ptr::null_mut());
            }
            let arg = node_inspect(strip_relabel(list_nth(args.cast(), 3)?.cast())?.cast())?;
            if arg.tag != TAG_CONST || arg.i32s[2] != 0 {
                return Ok(ptr::null_mut());
            }
            silent = arg.u64s[0] != 0;
            let mut vr = requests::JsonPath::default();
            vr.i32s[0] = 10;
            vr.arg0 = list_nth(args.cast(), 2)?;
            let vo = vr.execute()?;
            c.vars = vo.arg0;
            c.ok = vo.u64s[0] != 0;
        }
        let Some((jp, hdr)) = call_path(e)? else {
            return Ok(ptr::null_mut());
        };
        if !c.ok {
            return Ok(ptr::null_mut());
        }
        c.strict = (hdr & JSONPATH_LAX) == 0;
        let sz = jpi_size()?;
        let mut any_buf = vec![0u8; sz];
        let mut filt_buf = vec![0u8; sz];
        let mut expr_buf = vec![0u8; sz];
        let mut key = ptr::null_mut();
        if !path_head(jp, &mut any_buf, &mut key)? || (c.strict && !key.is_null() && !silent) {
            return Ok(ptr::null_mut());
        }
        let mut nr = requests::JsonPath::default();
        nr.i32s[0] = 2;
        nr.arg0 = any_buf.as_mut_ptr().cast();
        nr.arg1 = filt_buf.as_mut_ptr().cast();
        let no = nr.execute()?;
        if no.u64s[0] == 0 || no.i32s[0] != UN_JPI_FILTER {
            return Ok(ptr::null_mut());
        }
        let mut hr = requests::JsonPath::default();
        hr.i32s[0] = 3;
        hr.arg0 = filt_buf.as_mut_ptr().cast();
        if hr.execute()?.u64s[0] != 0 {
            return Ok(ptr::null_mut());
        }
        c.keyed = !key.is_null();
        let mut ar = requests::JsonPath::default();
        ar.i32s[0] = 4;
        ar.arg0 = filt_buf.as_mut_ptr().cast();
        ar.arg1 = expr_buf.as_mut_ptr().cast();
        let et = ar.execute()?.i32s[0];
        let mut nodes = Vec::new();
        let mut atoms = Vec::new();
        let mut lits = Vec::new();
        let root = parse_filter_ast(c, &mut nodes, &mut atoms, &mut lits, &mut expr_buf, et)?;
        drop((any_buf, filt_buf, expr_buf));
        let mut offs = [0i32; PATH_CNF_CLAUSES + 1];
        let mut terms = vec![
            PathPredTerm {
                col: 0,
                typid: 0,
                op: 0,
                arg: 0,
                is_kind: false,
                _pad: [0; 3],
            };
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
                clause_offs_out: offs.as_mut_ptr(),
                max_clauses: PATH_CNF_CLAUSES as i32,
                terms_out: terms.as_mut_ptr(),
                max_terms: terms.len() as i32,
                nclauses_out: &mut nclauses,
            })
        {
            c.ok = false;
            return Ok(ptr::null_mut());
        }
        let mut out = ptr::null_mut();
        for ci in 0..nclauses as usize {
            let mut cl = ptr::null_mut();
            for ti in offs[ci] as usize..offs[ci + 1] as usize {
                cl = lappend(cl, term_to_expr(&terms[ti], &atoms, &lits)?)?;
            }
            out = lappend(out, cl)?;
        }
        Ok(out.cast())
    }
}
unsafe fn object_clauses(
    c: &mut PathCtx<'_>,
    obj: *mut sift_abi::PgNode,
    jbv_sz: usize,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut it = jb_iter_init(obj)?;
    let mut k_buf = vec![0u8; jbv_sz];
    let mut v_buf = vec![0u8; jbv_sz];
    let o0 = jb_iter_next(it, v_buf.as_mut_ptr().cast(), true)?;
    it = o0.arg0;
    if o0.i32s[0] != WJB_BEGIN_OBJECT {
        return Ok(ptr::null_mut());
    }
    let mut out = ptr::null_mut();
    loop {
        let ok = jb_iter_next(it, k_buf.as_mut_ptr().cast(), true)?;
        it = ok.arg0;
        if ok.i32s[0] != WJB_KEY {
            break;
        }
        let ov = jb_iter_next(it, v_buf.as_mut_ptr().cast(), true)?;
        it = ov.arg0;
        let mut lit = CLit {
            kind: 0,
            s: ptr::null(),
            len: 0,
            num: ptr::null_mut(),
            b: false,
        };
        if ov.i32s[0] != WJB_VALUE || !jb_lit(v_buf.as_ptr().cast(), &mut lit)? {
            return Ok(ptr::null_mut());
        }
        let mut dr = requests::Datum::default();
        dr.i32s[0] = 4;
        dr.i32s[1] = ok.i32s[2];
        dr.arg0 = ok.arg1;
        let key_cstr = dr.execute()?.arg0.cast();
        let clause = unsafe { atom_clause(c, key_cstr, SCMP_EQ, &lit, false)? };
        if !c.ok {
            return Ok(ptr::null_mut());
        }
        out = lappend(out, clause.cast())?;
    }
    Ok(out)
}
unsafe fn contains_parts(
    c: &mut PathCtx<'_>,
    e: *const sift_abi::PgNode,
) -> Result<*mut sift_abi::PgList, SiftError> {
    let Some((arr, sz)) = pattern_array(e)? else {
        return Ok(ptr::null_mut());
    };
    if sz as usize > SIFT_AGG_XPARTS {
        return Ok(ptr::null_mut());
    }
    let jbv_sz = {
        let mut r = requests::JsonValue::default();
        r.i32s[0] = 7;
        r.execute()?.u64s[0] as usize
    };
    let mut it = jb_iter_init(arr)?;
    it = jb_iter_next(it, ptr::null_mut(), true)?.arg0;
    let mut parts = ptr::null_mut();
    loop {
        let o = jb_iter_next(it, ptr::null_mut(), true)?;
        it = o.arg0;
        if o.i32s[0] != WJB_ELEM {
            break;
        }
        let part = if o.i32s[1] == JBV_BINARY {
            unsafe { object_clauses(c, o.arg1, jbv_sz)? }
        } else {
            ptr::null_mut()
        };
        if part.is_null() {
            return Ok(ptr::null_mut());
        }
        parts = lappend(parts, part)?;
    }
    Ok(parts.cast())
}
fn part_quals(clauses: *const sift_abi::PgList) -> Result<*mut sift_abi::PgList, SiftError> {
    let mut quals = ptr::null_mut();
    for i in 0..list_len(clauses.cast())? {
        let clause = list_nth(clauses.cast(), i)?;
        let q = if list_len(clause.cast())? == 1 {
            list_nth(clause.cast(), 0)?
        } else {
            make_bool_expr(OR_EXPR, clause, -1)?
        };
        quals = lappend(quals, q)?;
    }
    Ok(quals.cast())
}
fn exists_keys(e: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgList, SiftError> {
    let args = func_args(e.cast())?;
    let k = node_inspect(strip_relabel(list_nth(args.cast(), 1)?.cast())?.cast())?;
    if k.tag != TAG_CONST || k.i32s[2] != 0 {
        return Ok(ptr::null_mut());
    }
    if call_func(e.cast())? == F_JSONB_EXISTS {
        return list_make1(core::ptr::with_exposed_provenance_mut(k.u64s[0] as usize))
            .map(|p| p.cast());
    }
    let mut ar = requests::Array::default();
    ar.i32s[0] = 0;
    ar.u64s[0] = k.u64s[0];
    let ainfo = ar.execute()?;
    let (dec, _, _) = deconstruct_array_datum(ainfo.arg0, TEXTOID)?;
    let n = dec.i32s[0];
    let el = dec.arg0.cast::<u64>();
    let nl = dec.arg1.cast::<bool>();
    let mut keys = ptr::null_mut();
    for i in 0..n as usize {
        let (is_null, val) = unsafe { (*nl.add(i), *el.add(i)) };
        if is_null {
            return Ok(ptr::null_mut());
        }
        keys = lappend(keys, core::ptr::with_exposed_provenance_mut(val as usize))?;
    }
    Ok(keys.cast())
}
unsafe fn string_parts(
    c: &PathCtx<'_>,
    strings: *const sift_abi::PgList,
    any: bool,
) -> Result<*mut sift_abi::PgList, SiftError> {
    let mut astext = false;
    let mt = unsafe { unnest_member_type_inner(c.p, c.rte, ptr::null(), &mut astext)? };
    let n = list_len(strings.cast())?;
    if strings.is_null() || n as usize > SIFT_AGG_XPARTS || mt != TEXTOID || astext {
        return Ok(ptr::null_mut());
    }
    let mut preds = ptr::null_mut();
    for i in 0..n {
        let s = list_nth(strings.cast(), i)?;
        preds = lappend(
            preds,
            unnest_cmp_pred_inner(0, TEXTOID, SCMP_EQ, (s) as usize as u64)?,
        )?;
    }
    if any {
        return list_make1(list_make1(preds)?).map(|p| p.cast());
    }
    let mut parts = ptr::null_mut();
    for i in 0..list_len(preds.cast())? {
        parts = lappend(parts, list_make1(list_make1(list_nth(preds.cast(), i)?)?)?)?;
    }
    Ok(parts.cast())
}
unsafe fn int_parts(
    c: &PathCtx<'_>,
    ints: *const sift_abi::PgList,
) -> Result<*mut sift_abi::PgList, SiftError> {
    unsafe {
        let mut astext = false;
        let typ = unnest_member_type_inner(c.p, c.rte, ptr::null(), &mut astext)?;
        let n = list_len(ints.cast())?;
        if n as usize > SIFT_AGG_XPARTS {
            return Ok(ptr::null_mut());
        }
        let mut raw = [0i64; SIFT_AGG_XPARTS];
        let mut valid = [0i64; SIFT_AGG_XPARTS];
        for i in 0..n as usize {
            raw[i] = node_inspect(list_nth(ints.cast(), i as i32)?)?.u64s[0] as i64;
        }
        let nv = sift_rs_un_path_validate_ints(
            raw.as_ptr(),
            n,
            typ,
            SIFT_AGG_XPARTS as i32,
            valid.as_mut_ptr(),
        );
        if nv <= 0 {
            return Ok(ptr::null_mut());
        }
        let mut parts = ptr::null_mut();
        for &v in &valid[..nv as usize] {
            let d = lit_datum(typ, None, v, 0.0)?;
            let pred = unnest_cmp_pred_inner(0, typ, SCMP_EQ, d)?;
            parts = lappend(parts, list_make1(list_make1(pred)?)?)?;
        }
        Ok(parts.cast())
    }
}
pub unsafe fn unnest_path_quals_inner(
    p: *mut sift_abi::PgNode,
    rte: &mut CSiftAggElemRte,
    e: *const sift_abi::PgNode,
    parts: &mut *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    let mut c = PathCtx {
        p,
        rte,
        vars: ptr::null(),
        strict: false,
        keyed: false,
        ok: true,
    };
    let fid = call_func(e.cast())?;
    let clauses = unsafe {
        if array_test_call_inner(e)? {
            array_test_parts_inner(e.cast())?.cast::<sift_abi::PgList>()
        } else if exists_call(fid) {
            string_parts(&c, exists_keys(e.cast())?.cast(), fid == F_JSONB_EXISTS_ANY)?
        } else {
            let strings = pattern_scalars(e.cast(), JBV_STRING)?;
            if !strings.is_null() {
                string_parts(&c, strings.cast(), false)?
            } else {
                let ints = pattern_scalars(e.cast(), JBV_NUMERIC)?;
                if !ints.is_null() {
                    int_parts(&c, ints.cast())?
                } else if contains_call(fid) {
                    contains_parts(&mut c, e.cast())?
                } else {
                    list_make1(path_clauses(&mut c, e.cast())?.cast())?.cast()
                }
            }
        }
    };
    if !c.ok || clauses.is_null() || list_member(clauses.cast_const().cast(), ptr::null())? {
        return Ok(false);
    }
    for i in 0..list_len(clauses.cast_const().cast())? {
        *parts = lappend(
            (*parts).cast(),
            part_quals(list_nth(clauses.cast_const().cast(), i)?.cast())?.cast(),
        )?
        .cast();
    }
    Ok(true)
}
fn collect_path_bound(
    expr: *const sift_abi::PgNode,
    stream: c_int,
    bounds: &mut *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    if expr.is_null() {
        return Ok(());
    }
    let en = node_inspect(expr.cast())?;
    if en.tag == TAG_OPEXPR && list_len(en.ptrs[0].cast())? == 2 {
        let v = node_inspect(list_nth(en.ptrs[0].cast(), 0)?)?;
        let c = node_inspect(list_nth(en.ptrs[0].cast(), 1)?)?;
        if v.tag == TAG_VAR
            && v.u32s[0] == FLOAT8OID
            && v.i32s[1] >= SIFT_AGG_ELEM_VATT
            && c.tag == TAG_CONST
            && c.u32s[0] == FLOAT8OID
            && c.i32s[2] == 0
        {
            let b = mcxt_alloc(ptr::null_mut(), size_of::<CSiftAggPathBound>(), false)?
                .cast::<CSiftAggPathBound>();
            unsafe {
                *b = CSiftAggPathBound {
                    stream,
                    slot: v.i32s[1] - SIFT_AGG_ELEM_VATT,
                    value: f64::from_bits(c.u64s[0]),
                };
            }
            *bounds = lappend(*bounds, b.cast())?;
        }
    }
    let kids = node_children(expr.cast())?;
    for i in 0..list_len(kids.cast())? {
        collect_path_bound(list_nth(kids.cast(), i)?.cast(), stream, bounds)?;
    }
    Ok(())
}
pub unsafe extern "C" fn sift_agg_unnest_path_bounds(
    x_ptr: *const CSiftAggExt,
) -> *mut sift_abi::PgList {
    pg_call_ret(ptr::null_mut(), || unsafe {
        let x = &*x_ptr;
        let mut bounds = ptr::null_mut();
        for i in 0..list_len(x.test_quals.cast())? {
            let test = list_nth(x.test_quals.cast(), i)?;
            if !list_nth(test.cast(), 1)?.is_null() {
                collect_path_bound(
                    list_nth(test.cast(), 0)?.cast(),
                    x.test[i as usize].stream,
                    &mut bounds,
                )?;
            }
        }
        Ok(bounds.cast())
    })
}
pub unsafe fn sift_agg_unnest_path_recheck_rows(
    held: *mut u64,
    nrows: u32,
    values: *const f64,
    valid: *const u64,
    offsets: *const u32,
    bound: f64,
) {
    unsafe {
        sift_rs_un_path_recheck_rows(
            held,
            nrows,
            values,
            valid,
            opt_slice(offsets, (nrows as usize) + 1),
            bound,
        )
    };
}
