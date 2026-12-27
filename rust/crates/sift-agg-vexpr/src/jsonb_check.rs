//! Safe JSONB CHECK-constraint and SRF-stripping proof engine moved out of
//! `src/agg/jsonb_check.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

use crate::ast::EK_BOOL_NOT;
use crate::ast::EK_BOOL_OR;
use crate::ast::EK_FUNC;
use crate::ast::EK_NULLTEST;
use crate::ast::EK_OP;
use crate::ast::EK_VAR;
use crate::ast::F_JSONB_ARRAY_ELEMENTS;
use crate::ast::F_JSONB_ARRAY_ELEMENTS_TEXT;
use crate::ast::F_JSONB_EACH;
use crate::ast::F_JSONB_EACH_TEXT;
use crate::ast::F_JSONB_OBJECT_KEYS;
use crate::ast::F_JSONB_PATH_EXISTS;
use crate::ast::F_JSONB_PATH_EXISTS_OPR;
use crate::ast::F_JSONB_PATH_EXISTS_TZ;
use crate::ast::F_JSONB_TYPEOF;
use crate::ast::F_TEXTEQ;
use crate::ast::OID_FLOAT4;
use crate::ast::OID_FLOAT8;
use crate::ast::OID_JSONB;
use crate::ast::OID_NUMERIC;
use crate::ast::PgAstHost;
use crate::ast::PgPtr;
use crate::ast::RTEK_CTE;
use crate::ast::RTEK_FUNCTION;
use crate::ast::RTEK_RELATION;
use crate::ast::RTEK_SUBQUERY;

/// Returns `"array"`, `"object"`, or `None` for a JSONB element SRF OID (`sift_agg_jsonb_srf_want_type`).
#[inline]
pub fn jsonb_srf_want_type(funcid: u32) -> Option<&'static str> {
    match funcid {
        F_JSONB_ARRAY_ELEMENTS | F_JSONB_ARRAY_ELEMENTS_TEXT => Some("array"),
        F_JSONB_EACH | F_JSONB_EACH_TEXT | F_JSONB_OBJECT_KEYS => Some("object"),
        _ => None,
    }
}

#[inline]
pub fn is_numeric_cast_type(typid: u32) -> bool {
    matches!(typid, OID_FLOAT8 | OID_FLOAT4 | OID_NUMERIC)
}

/// Abstract host for JSONB CHECK-constraint inspection on top of `PgAstHost`.
pub trait JsonbCheckHost: PgAstHost {
    /// Checks whether a `jsonpath` constant on `conjunct` matches lax path `path`
    /// with filter rejecting non-numeric/non-null types (`path_check_matches` jsonpath walk).
    fn jsonpath_const_matches_numeric(
        &mut self,
        jp_const: PgPtr,
        path: PgPtr,
    ) -> Result<bool, Self::Err>;

    /// Opens `rte`'s table (if valid relation + all children checked), extracts all
    /// validated/enforced/inheritable CHECK conjuncts into a PG `List*`, and closes table.
    fn rte_check_conjuncts(&mut self, rte: PgPtr) -> Result<PgPtr, Self::Err>;

    /// Looks up `planner_rt_fetch(relid, root)`.
    fn planner_rt_fetch(&mut self, root: PgPtr, relid: u32) -> Result<PgPtr, Self::Err>;

    /// Walks subqueries inside `q` (excluding RTEs and CTEs) via `query_tree_walker`
    /// returning nested `Query*` pointers found in SubLinks/expressions.
    fn query_sublink_queries(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, Self::Err>;
}

/// Resolves `v` to its `RangeTblEntry` against `stack` (top-first list of `Query*`),
/// updating `stack` to the Var's level (`sift_agg_var_level_rte`).
pub fn resolve_var_level_rte<H: PgAstHost>(
    h: &mut H,
    v: PgPtr,
    stack: &mut PgPtr,
) -> Result<PgPtr, H::Err> {
    let vi = h.var_info(v)?;
    let slen = h.list_len(*stack)?;
    let up = vi.varlevelsup as usize;
    if up >= slen {
        return Ok(0);
    }
    let q = h.list_nth(*stack, up)?;
    if up > 0 {
        let next = h.list_copy_tail(*stack, up)?;
        h.list_free(*stack)?;
        *stack = next;
    }
    let rt = h.query_rtable(q)?;
    let rlen = h.list_len(rt)?;
    if vi.varno < 1 || (vi.varno as usize) > rlen {
        return Ok(0);
    }
    h.list_nth(rt, (vi.varno - 1) as usize)
}

fn is_var_att<H: PgAstHost>(h: &mut H, n: PgPtr, attno: i16) -> Result<bool, H::Err> {
    let s = h.strip_relabel(n)?;
    if s == 0 || h.expr_kind(s)? != EK_VAR {
        return Ok(false);
    }
    let vi = h.var_info(s)?;
    Ok(vi.varno == 1 && vi.varlevelsup == 0 && vi.varattno == attno)
}

/// Checks `NOT (col @? '$.a.b ? (@.type() != "number" && @.type() != "null")')`.
pub(crate) fn path_check_matches<H: JsonbCheckHost>(
    h: &mut H,
    conjunct: PgPtr,
    attno: i16,
    path: PgPtr,
) -> Result<bool, H::Err> {
    if h.expr_kind(conjunct)? != EK_BOOL_NOT {
        return Ok(false);
    }
    let inner = h.not_arg(conjunct)?;
    let ik = h.expr_kind(inner)?;
    if ik != EK_OP && ik != EK_FUNC {
        return Ok(false);
    }
    let info = h.op_or_func_info(inner)?;
    let arity_ok = if info.funcid == F_JSONB_PATH_EXISTS_OPR {
        info.nargs == 2
    } else if info.funcid == F_JSONB_PATH_EXISTS || info.funcid == F_JSONB_PATH_EXISTS_TZ {
        if info.nargs == 2 {
            true
        } else if info.nargs == 4 {
            let a2 = h.list_nth(info.args, 2)?;
            h.const_is_empty_jsonb(a2)?
        } else {
            false
        }
    } else {
        false
    };
    if !arity_ok {
        return Ok(false);
    }
    let arg0 = h.list_nth(info.args, 0)?;
    if !is_var_att(h, arg0, attno)? {
        return Ok(false);
    }
    let raw_arg1 = h.list_nth(info.args, 1)?;
    let arg1 = h.strip_relabel(raw_arg1)?;
    h.jsonpath_const_matches_numeric(arg1, path)
}

/// Checks `jsonb_typeof(doc -> ... ) = want_type` (`is_typeof_match`).
pub(crate) fn is_typeof_match<H: PgAstHost>(
    h: &mut H,
    n: PgPtr,
    attno: i16,
    path: PgPtr,
    want_type: &str,
) -> Result<bool, H::Err> {
    let s = h.strip_relabel(n)?;
    if s == 0 || h.expr_kind(s)? != EK_OP {
        return Ok(false);
    }
    let oi = h.op_or_func_info(s)?;
    if oi.funcid != F_TEXTEQ || !h.coll_det(oi.inputcollid)? || oi.nargs != 2 {
        return Ok(false);
    }
    let a0 = h.list_nth(oi.args, 0)?;
    let a1 = h.list_nth(oi.args, 1)?;
    let lhs = if h.const_text_eq(a1, want_type)? {
        a0
    } else if h.const_text_eq(a0, want_type)? {
        a1
    } else {
        return Ok(false);
    };
    let ls = h.strip_relabel(lhs)?;
    if ls == 0 || h.expr_kind(ls)? != EK_FUNC {
        return Ok(false);
    }
    let fi = h.op_or_func_info(ls)?;
    if fi.funcid != F_JSONB_TYPEOF || fi.nargs != 1 {
        return Ok(false);
    }
    let raw_doc = h.list_nth(fi.args, 0)?;
    let doc = h.strip_relabel(raw_doc)?;
    if doc == 0 || h.expr_type(doc)? != OID_JSONB {
        return Ok(false);
    }
    let (v, cpath) = h.doc_chain(doc)?;
    if v == 0 {
        return Ok(false);
    }
    let vi = h.var_info(v)?;
    Ok(vi.varno == 1
        && vi.varlevelsup == 0
        && vi.varattno == attno
        && h.equal_nodes(cpath, path)?)
}

/// Checks `doc [-> prefix] IS NULL` (`is_null_prefix`).
pub(crate) fn is_null_prefix<H: PgAstHost>(
    h: &mut H,
    n: PgPtr,
    attno: i16,
    path: PgPtr,
) -> Result<bool, H::Err> {
    let s = h.strip_relabel(n)?;
    if s == 0 || h.expr_kind(s)? != EK_NULLTEST {
        return Ok(false);
    }
    let (is_null, argisrow, raw_arg) = h.nulltest_info(s)?;
    if !is_null || argisrow {
        return Ok(false);
    }
    let arg = h.strip_relabel(raw_arg)?;
    if arg == 0 || h.expr_type(arg)? != OID_JSONB {
        return Ok(false);
    }
    let (v, cpath) = h.doc_chain(arg)?;
    if v == 0 {
        return Ok(false);
    }
    let vi = h.var_info(v)?;
    let clen = h.list_len(cpath)?;
    let plen = h.list_len(path)?;
    if vi.varno != 1 || vi.varlevelsup != 0 || vi.varattno != attno || clen > plen {
        return Ok(false);
    }
    for i in 0..clen {
        let ca = h.list_nth(cpath, i)?;
        let pa = h.list_nth(path, i)?;
        if !h.equal_nodes(ca, pa)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Checks `jsonb_typeof(...) = want_type` or `(prefix IS NULL OR jsonb_typeof(...) = want_type)`.
pub(crate) fn typeof_expr_conj_matches<H: PgAstHost>(
    h: &mut H,
    conjunct: PgPtr,
    attno: i16,
    path: PgPtr,
    want_type: &str,
) -> Result<bool, H::Err> {
    if is_typeof_match(h, conjunct, attno, path, want_type)? {
        return Ok(true);
    }
    let s = h.strip_relabel(conjunct)?;
    if s != 0 && h.expr_kind(s)? == EK_BOOL_OR {
        let args = h.bool_args(s)?;
        if h.list_len(args)? == 2 {
            let a0 = h.list_nth(args, 0)?;
            let a1 = h.list_nth(args, 1)?;
            if (is_null_prefix(h, a0, attno, path)?
                && is_typeof_match(h, a1, attno, path, want_type)?)
                || (is_null_prefix(h, a1, attno, path)?
                    && is_typeof_match(h, a0, attno, path, want_type)?)
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Checks whether a validated/enforced CHECK constraint on `rte` guarantees `attno[.path]`
/// is numeric (for `sift_agg_json_check_safe`).
pub fn rte_numeric_path_checked<H: JsonbCheckHost>(
    h: &mut H,
    rte: PgPtr,
    attno: i16,
    path: PgPtr,
) -> Result<bool, H::Err> {
    let conjs = h.rte_check_conjuncts(rte)?;
    let n = h.list_len(conjs)?;
    for i in 0..n {
        let conj = h.list_nth(conjs, i)?;
        if path_check_matches(h, conj, attno, path)?
            || (h.list_len(path)? > 0 && is_typeof_match(h, conj, attno, path, "number")?)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Checks whether a validated/enforced CHECK constraint on `rte` guarantees `attno[.path]`
/// is NULL or `jsonb_typeof() = want_type` (`sift_agg_jsonb_rte_path_checked`).
pub fn rte_typeof_path_checked<H: JsonbCheckHost>(
    h: &mut H,
    rte: PgPtr,
    attno: i16,
    path: PgPtr,
    want_type: &str,
) -> Result<bool, H::Err> {
    if rte == 0 || attno <= 0 {
        return Ok(false);
    }
    let info = h.rte_info(0, rte)?;
    if info.kind != RTEK_RELATION {
        return Ok(false);
    }
    let conjs = h.rte_check_conjuncts(rte)?;
    let n = h.list_len(conjs)?;
    for i in 0..n {
        let conj = h.list_nth(conjs, i)?;
        if typeof_expr_conj_matches(h, conj, attno, path, want_type)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Implements `sift_agg_jsonb_expr_typeof_checked`.
pub fn expr_typeof_checked<H: JsonbCheckHost>(
    h: &mut H,
    root: PgPtr,
    fact_relid: u32,
    fact_varno: u32,
    expr: PgPtr,
    want_type: &str,
) -> Result<bool, H::Err> {
    let stripped = h.strip_relabel(expr)?;
    if stripped == 0 || h.expr_type(stripped)? != OID_JSONB {
        return Ok(false);
    }
    let (doc, path) = h.doc_chain(stripped)?;
    if doc == 0 {
        return Ok(false);
    }
    let vi = h.var_info(doc)?;
    if vi.varno != fact_varno || vi.varlevelsup != 0 || vi.varattno <= 0 {
        return Ok(false);
    }
    let rte = h.planner_rt_fetch(root, fact_relid)?;
    rte_typeof_path_checked(h, rte, vi.varattno, path, want_type)
}

/// Context for `sift_agg_strip_checked_jsonb_srfs`.
#[derive(Copy, Clone, Debug)]
pub struct StripCheckedCtx {
    pub owner: PgPtr,
    pub body: PgPtr,
    pub cte_name: PgPtr,
}

fn cte_body_for<H: PgAstHost>(
    h: &mut H,
    rte_self_ref: bool,
    ctelevelsup: u32,
    rte_ctename: PgPtr,
    stk: PgPtr,
    cx: &StripCheckedCtx,
) -> Result<PgPtr, H::Err> {
    let slen = h.list_len(stk)?;
    if rte_self_ref || (ctelevelsup as usize) >= slen {
        return Ok(0);
    }
    let qowner = h.list_nth(stk, ctelevelsup as usize)?;
    if cx.body != 0
        && cx.owner != 0
        && cx.cte_name != 0
        && qowner == cx.owner
        && h.cstr_eq(rte_ctename, cx.cte_name)?
    {
        return Ok(cx.body);
    }
    crate::ast::find_nonrec_cte_query(h, qowner, rte_ctename)
}

fn srf_arg_checked_for<H: JsonbCheckHost>(
    h: &mut H,
    arg: PgPtr,
    want_type: &str,
    stack: PgPtr,
    cx: &StripCheckedCtx,
) -> Result<bool, H::Err> {
    if arg == 0 || h.expr_type(arg)? != OID_JSONB {
        return Ok(false);
    }
    let mut stk = h.list_copy(stack)?;
    let (mut v, mut path) = h.doc_chain(arg)?;
    let mut checked = false;
    for _hop in 0..16 {
        let Some((rte, rinfo, vi)) = crate::ast::resolve_var_rte_info(h, v, &mut stk)? else {
            break;
        };
        if rinfo.kind == RTEK_RELATION {
            checked =
                vi.varattno > 0 && rte_typeof_path_checked(h, rte, vi.varattno, path, want_type)?;
            break;
        }
        let sub = if rinfo.kind == RTEK_SUBQUERY {
            rinfo.subquery
        } else if rinfo.kind == RTEK_CTE {
            cte_body_for(
                h,
                rinfo.self_reference,
                rinfo.ctelevelsup,
                rinfo.ctename,
                stk,
                cx,
            )?
        } else {
            0
        };
        if sub == 0 || vi.varattno <= 0 || h.query_has_setops(sub)? {
            break;
        }
        let tlist = h.query_tlist(sub)?;
        let (resjunk, expr) = h.tle_by_resno(tlist, vi.varattno)?;
        if expr == 0 || resjunk || h.expr_type(expr)? != OID_JSONB {
            break;
        }
        let (next_v, subpath) = h.doc_chain(expr)?;
        v = next_v;
        path = h.list_concat(subpath, path)?;
        if rinfo.kind == RTEK_CTE && rinfo.ctelevelsup > 0 {
            let next_stk = h.list_copy_tail(stk, rinfo.ctelevelsup as usize)?;
            h.list_free(stk)?;
            stk = next_stk;
        }
        stk = h.list_cons(sub, stk)?;
    }
    h.list_free(stk)?;
    Ok(checked)
}

/// Implements `sift_agg_has_jsonb_srf`.
pub fn query_has_jsonb_srf<H: JsonbCheckHost>(h: &mut H, q: PgPtr) -> Result<bool, H::Err> {
    if q == 0 {
        return Ok(false);
    }
    let rt = h.query_rtable(q)?;
    let n = h.list_len(rt)?;
    for i in 0..n {
        let rte = h.list_nth(rt, i)?;
        let info = h.rte_info(0, rte)?;
        if info.kind == RTEK_SUBQUERY
            && info.subquery != 0
            && query_has_jsonb_srf(h, info.subquery)?
        {
            return Ok(true);
        }
        if info.kind == RTEK_FUNCTION {
            let fe = h.rtf_single_funcexpr(info.functions)?;
            if fe != 0 {
                let fi = h.op_or_func_info(fe)?;
                if jsonb_srf_want_type(fi.funcid).is_some() {
                    return Ok(true);
                }
            }
        }
    }
    if h.query_has_sublinks(q)? {
        for subq in h.query_sublink_queries(q)? {
            if query_has_jsonb_srf(h, subq)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Implements `sift_agg_strip_checked_jsonb_srfs`.
pub fn strip_checked_srfs_query<H: JsonbCheckHost>(
    h: &mut H,
    q: PgPtr,
    stack: PgPtr,
    cx: &StripCheckedCtx,
) -> Result<(), H::Err> {
    if q == 0 {
        return Ok(());
    }
    let copied = h.list_copy(stack)?;
    let cur_stack = h.list_cons(q, copied)?;
    let rt = h.query_rtable(q)?;
    let n = h.list_len(rt)?;
    for i in 0..n {
        let rte = h.list_nth(rt, i)?;
        let info = h.rte_info(0, rte)?;
        if info.kind == RTEK_SUBQUERY && info.subquery != 0 {
            strip_checked_srfs_query(h, info.subquery, cur_stack, cx)?;
        } else if info.kind == RTEK_FUNCTION {
            let fe = h.rtf_single_funcexpr(info.functions)?;
            if fe != 0 {
                let fi = h.op_or_func_info(fe)?;
                if let Some(want) = jsonb_srf_want_type(fi.funcid)
                    && fi.nargs == 1
                {
                    let arg0 = h.list_nth(fi.args, 0)?;
                    if srf_arg_checked_for(h, arg0, want, cur_stack, cx)? {
                        h.rte_clear_functions(rte)?;
                    }
                }
            }
        }
    }
    for subq in h.query_sublink_queries(q)? {
        strip_checked_srfs_query(h, subq, cur_stack, cx)?;
    }
    h.list_free(cur_stack)?;
    Ok(())
}
