//! Safe exact/bounded JSONB proof engine and expression safety walkers moved out of
//! `src/agg/jsonb_exact.c` and `src/agg/jsonb_exact_safe.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

use crate::agg_root::agg_json_value_type_safe;
use crate::ast::EK_AGGREF;
use crate::ast::EK_COALESCE;
use crate::ast::EK_COERCE_IO;
use crate::ast::EK_CONST;
use crate::ast::EK_FIELDSELECT;
use crate::ast::EK_FUNC;
use crate::ast::EK_NULLIF;
use crate::ast::EK_OP;
use crate::ast::EK_RTE;
use crate::ast::EK_VAR;
use crate::ast::F_COUNT_ANY;
use crate::ast::F_COUNT_STAR;
use crate::ast::F_FLOAT4_INT2;
use crate::ast::F_FLOAT4_INT4;
use crate::ast::F_FLOAT4_INT8;
use crate::ast::F_FLOAT4DIV;
use crate::ast::F_FLOAT4MI;
use crate::ast::F_FLOAT4MUL;
use crate::ast::F_FLOAT4PL;
use crate::ast::F_FLOAT8_FLOAT4;
use crate::ast::F_FLOAT8_INT2;
use crate::ast::F_FLOAT8_INT4;
use crate::ast::F_FLOAT8_INT8;
use crate::ast::F_FLOAT8DIV;
use crate::ast::F_FLOAT8MI;
use crate::ast::F_FLOAT8MUL;
use crate::ast::F_FLOAT8PL;
use crate::ast::F_FLOAT48DIV;
use crate::ast::F_FLOAT48MI;
use crate::ast::F_FLOAT48MUL;
use crate::ast::F_FLOAT48PL;
use crate::ast::F_FLOAT84DIV;
use crate::ast::F_FLOAT84MI;
use crate::ast::F_FLOAT84MUL;
use crate::ast::F_FLOAT84PL;
use crate::ast::F_INT4_INT2;
use crate::ast::F_INT4_NUMERIC;
use crate::ast::F_INT8_INT2;
use crate::ast::F_INT8_INT4;
use crate::ast::F_INT8PL;
use crate::ast::F_JSON_BUILD_OBJECT_ANY;
use crate::ast::F_JSON_BUILD_OBJECT_EMPTY;
use crate::ast::F_JSONB_ARRAY_ELEMENTS;
use crate::ast::F_JSONB_ARRAY_ELEMENTS_TEXT;
use crate::ast::F_JSONB_BUILD_OBJECT_ANY;
use crate::ast::F_JSONB_BUILD_OBJECT_EMPTY;
use crate::ast::F_JSONB_EACH;
use crate::ast::F_JSONB_EACH_TEXT;
use crate::ast::F_JSONB_EXTRACT_PATH_TEXT;
use crate::ast::F_JSONB_OBJECT_FIELD_TEXT;
use crate::ast::F_JSONB_TO_RECORDSET;
use crate::ast::F_SUM_INT8;
use crate::ast::OID_BOOL;
use crate::ast::OID_FLOAT4;
use crate::ast::OID_FLOAT8;
use crate::ast::OID_INT2;
use crate::ast::OID_INT4;
use crate::ast::OID_INT8;
use crate::ast::OID_JSON;
use crate::ast::OID_JSONB;
use crate::ast::OID_NUMERIC;
use crate::ast::OID_TEXT;
use crate::ast::OID_TEXTARRAY;
use crate::ast::OID_UNKNOWN;
use crate::ast::OID_VARCHAR;
use crate::ast::PgAstHost;
use crate::ast::PgPtr;
use crate::ast::RTEK_CTE;
use crate::ast::RTEK_FUNCTION;
use crate::ast::RTEK_JOIN;
use crate::ast::RTEK_RELATION;
use crate::ast::RTEK_SUBQUERY;

#[inline]
pub fn is_exact_jsonb_srf(fid: u32) -> bool {
    matches!(
        fid,
        F_JSONB_TO_RECORDSET
            | F_JSONB_EACH
            | F_JSONB_EACH_TEXT
            | F_JSONB_ARRAY_ELEMENTS
            | F_JSONB_ARRAY_ELEMENTS_TEXT
    )
}

#[inline]
pub(crate) fn is_float_widen_cast(fid: u32) -> bool {
    matches!(
        fid,
        F_FLOAT8_INT2
            | F_FLOAT8_INT4
            | F_FLOAT8_INT8
            | F_FLOAT8_FLOAT4
            | F_FLOAT4_INT2
            | F_FLOAT4_INT4
            | F_FLOAT4_INT8
    )
}

#[inline]
pub(crate) fn is_int_widen_cast(fid: u32) -> bool {
    matches!(fid, F_INT8_INT4 | F_INT8_INT2 | F_INT4_INT2)
}

#[inline]
pub fn is_bounded_float_arith_oid(fid: u32) -> bool {
    matches!(
        fid,
        F_FLOAT4PL
            | F_FLOAT4MI
            | F_FLOAT4MUL
            | F_FLOAT8PL
            | F_FLOAT8MI
            | F_FLOAT8MUL
            | F_FLOAT48PL
            | F_FLOAT48MI
            | F_FLOAT48MUL
            | F_FLOAT84PL
            | F_FLOAT84MI
            | F_FLOAT84MUL
            | F_FLOAT4_INT2
            | F_FLOAT4_INT4
            | F_FLOAT4_INT8
            | F_FLOAT8_INT2
            | F_FLOAT8_INT4
            | F_FLOAT8_INT8
            | F_FLOAT8_FLOAT4
    )
}

#[inline]
pub(crate) fn is_float_div_oid(fid: u32) -> bool {
    matches!(fid, F_FLOAT4DIV | F_FLOAT8DIV | F_FLOAT48DIV | F_FLOAT84DIV)
}

#[inline]
pub(crate) fn is_jsonb_build_key_type(oid: u32) -> bool {
    matches!(
        oid,
        OID_TEXT | OID_VARCHAR | OID_UNKNOWN | OID_INT2 | OID_INT4 | OID_INT8 | OID_BOOL
    )
}

#[inline]
pub(crate) fn is_json_build_key_type(oid: u32) -> bool {
    is_jsonb_build_key_type(oid) || matches!(oid, OID_FLOAT4 | OID_FLOAT8)
}

#[inline]
pub(crate) fn is_json_build_scalar_val_type(oid: u32) -> bool {
    matches!(
        oid,
        OID_INT2 | OID_INT4 | OID_INT8 | OID_FLOAT4 | OID_FLOAT8 | OID_NUMERIC | OID_BOOL
    )
}

/// Checks whether a schema group column path covers an SRF target path (`sift_exact_schema_covers_path`).
#[inline]
pub fn srf_group_path_matches(col_path: &str, single_key: Option<&str>) -> bool {
    match single_key {
        None => col_path.ends_with(".*"),
        Some(want) => {
            let Some((_, after_dot)) = col_path.split_once('.') else {
                return false;
            };
            after_dot
                .strip_prefix(want)
                .is_some_and(|rest| rest == "[]")
        }
    }
}

/// Decoded `Const` info for exact safety checks.
#[derive(Copy, Clone, Debug, Default)]
pub struct ConstSnap {
    pub is_null: bool,
    pub typid: u32,
    pub int_val: i64,
    pub f64_val: f64,
    pub is_empty_text_array: bool,
}

#[inline]
pub fn const_is_zero(c: &ConstSnap) -> bool {
    if c.is_null {
        return false;
    }
    match c.typid {
        OID_INT2 | OID_INT4 | OID_INT8 => c.int_val == 0,
        OID_FLOAT4 | OID_FLOAT8 => c.f64_val == 0.0,
        _ => false,
    }
}

#[inline]
pub fn const_is_small_nonneg_int(c: &ConstSnap) -> bool {
    if c.is_null {
        return true;
    }
    matches!(c.typid, OID_INT2 | OID_INT4 | OID_INT8) && (0..=1_000_000).contains(&c.int_val)
}

#[inline]
pub fn const_is_nonzero_float_or_null(c: &ConstSnap) -> bool {
    if c.is_null {
        return true;
    }
    if c.typid == OID_FLOAT8 || c.typid == OID_FLOAT4 {
        return c.f64_val != 0.0;
    }
    true
}

/// Host callbacks specific to `jsonb_exact` / `jsonb_exact_safe` on top of `PgAstHost`.
pub trait JsonbExactHost: PgAstHost {
    fn const_snap(&mut self, n: PgPtr) -> Result<ConstSnap, Self::Err>;
    fn first_union_arm(&mut self, sub: PgPtr) -> Result<PgPtr, Self::Err>;
    fn coerce_io_info(&mut self, n: PgPtr) -> Result<(PgPtr, u32), Self::Err>;
    fn fieldselect_info(&mut self, n: PgPtr) -> Result<(PgPtr, i16), Self::Err>;
    fn aggref_fnoid(&mut self, n: PgPtr) -> Result<u32, Self::Err>;
    fn aggref_raises(&mut self, a: PgPtr, q: PgPtr) -> Result<bool, Self::Err>;
    fn coalesce_args(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err>;
    fn nullif_args(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err>;
    fn make_text_const_path(&mut self, const_node: PgPtr) -> Result<PgPtr, Self::Err>;
    fn json_build_object_catalog_oid(&mut self) -> Result<u32, Self::Err>;

    fn node_may_raise(&mut self, n: PgPtr) -> Result<bool, Self::Err>;
    fn node_raises_itself(&mut self, n: PgPtr) -> Result<bool, Self::Err>;
    fn shallow_call_raises(&mut self, n: PgPtr) -> Result<bool, Self::Err>;
    fn query_expr_may_raise(&mut self, q: PgPtr, n: PgPtr) -> Result<bool, Self::Err>;
    fn query_qual_may_raise(&mut self, q: PgPtr, quals: PgPtr) -> Result<bool, Self::Err>;
    fn query_jointree_quals(&mut self, q: PgPtr) -> Result<PgPtr, Self::Err>;

    fn schema_covers_path(
        &mut self,
        cx: PgPtr,
        att: i16,
        path: PgPtr,
        is_srf: bool,
    ) -> Result<bool, Self::Err>;
    fn rel_exact_bounded(
        &mut self,
        relid: u32,
        varno: u32,
        arm_q: PgPtr,
        arm_quals: PgPtr,
        top: PgPtr,
    ) -> Result<bool, Self::Err>;
}

/// Result of tracing a JSONB expression back to a base relation (`trace_expr_to_rel`).
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct TraceRelResult {
    pub found: bool,
    pub relid: u32,
    pub varno: u32,
    pub rel_q: PgPtr,
    pub heap_att: i16,
}

/// Traces a JSONB expression through up to 16 hops of subqueries, non-recursive CTEs,
/// and UNION ALL arms back to a base `RTE_RELATION`.
pub(crate) fn trace_expr_to_rel<H: JsonbExactHost>(
    h: &mut H,
    expr: PgPtr,
    stack: PgPtr,
    target_relid: u32,
    path_io: Option<&mut PgPtr>,
) -> Result<TraceRelResult, H::Err> {
    let mut stk = h.list_copy(stack)?;
    let e = h.strip_relabel(expr)?;
    let (mut v, head) = if e != 0 && h.expr_type(e)? == OID_JSONB {
        h.doc_chain(e)?
    } else {
        (0, 0)
    };
    let mut cur_path = match &path_io {
        Some(p) => h.list_concat(head, **p)?,
        None => {
            h.list_free(head)?;
            0
        }
    };
    let mut res = TraceRelResult::default();
    for _hop in 0..16 {
        let Some((_, rinfo, vi)) = crate::ast::resolve_var_rte_info(h, v, &mut stk)? else {
            break;
        };
        if rinfo.kind == RTEK_RELATION {
            if (target_relid == 0 || rinfo.relid == target_relid) && vi.varattno > 0 {
                res.found = true;
                res.relid = rinfo.relid;
                res.varno = vi.varno;
                res.rel_q = h.list_nth(stk, 0)?;
                res.heap_att = vi.varattno;
            }
            break;
        }
        let mut sub = 0u64;
        if rinfo.kind == RTEK_SUBQUERY {
            sub = rinfo.subquery;
        } else if rinfo.kind == RTEK_CTE
            && !rinfo.self_reference
            && (rinfo.ctelevelsup as usize) < h.list_len(stk)?
        {
            let owner = h.list_nth(stk, rinfo.ctelevelsup as usize)?;
            sub = crate::ast::find_nonrec_cte_query(h, owner, rinfo.ctename)?;
            if sub != 0 && rinfo.ctelevelsup > 0 {
                let next_stk = h.list_copy_tail(stk, rinfo.ctelevelsup as usize)?;
                h.list_free(stk)?;
                stk = next_stk;
            }
        }
        if sub != 0 && h.query_has_setops(sub)? {
            sub = h.first_union_arm(sub)?;
        }
        if sub == 0 || vi.varattno <= 0 {
            break;
        }
        let tlist = h.query_tlist(sub)?;
        let (resjunk, te_expr) = h.tle_by_resno(tlist, vi.varattno)?;
        if te_expr == 0 || resjunk || h.expr_type(te_expr)? != OID_JSONB {
            break;
        }
        let (next_v, subpath) = h.doc_chain(te_expr)?;
        v = next_v;
        if path_io.is_some() {
            cur_path = h.list_concat(subpath, cur_path)?;
        } else {
            h.list_free(subpath)?;
        }
        stk = h.list_cons(sub, stk)?;
    }
    if let Some(p) = path_io {
        *p = cur_path;
    }
    h.list_free(stk)?;
    Ok(res)
}

fn var_rte<H: PgAstHost>(h: &mut H, v: PgPtr, stack: PgPtr) -> Result<PgPtr, H::Err> {
    let vi = h.var_info(v)?;
    if (vi.varlevelsup as usize) >= h.list_len(stack)? {
        return Ok(0);
    }
    let q = h.list_nth(stack, vi.varlevelsup as usize)?;
    let rt = h.query_rtable(q)?;
    if vi.varno < 1 || (vi.varno as usize) > h.list_len(rt)? {
        return Ok(0);
    }
    h.list_nth(rt, (vi.varno - 1) as usize)
}

fn rte_source_tle<H: PgAstHost>(
    h: &mut H,
    rte: PgPtr,
    varlevelsup: u32,
    stack: PgPtr,
    attno: i16,
) -> Result<(PgPtr, PgPtr), H::Err> {
    let rinfo = h.rte_info(0, rte)?;
    let mut sub = 0u64;
    let mut pop = varlevelsup as usize;
    if rinfo.kind == RTEK_SUBQUERY {
        sub = rinfo.subquery;
    } else if rinfo.kind == RTEK_CTE && !rinfo.self_reference {
        let up = (varlevelsup + rinfo.ctelevelsup) as usize;
        if up < h.list_len(stack)? {
            let owner = h.list_nth(stack, up)?;
            pop = up;
            sub = crate::ast::find_nonrec_cte_query(h, owner, rinfo.ctename)?;
        }
    }
    if sub == 0 || h.query_has_setops(sub)? {
        return Ok((0, 0));
    }
    let tlist = h.query_tlist(sub)?;
    let (resjunk, te_expr) = h.tle_by_resno(tlist, attno)?;
    if te_expr == 0 || resjunk {
        return Ok((0, 0));
    }
    let tail = h.list_copy_tail(stack, pop)?;
    let next_stack = h.list_cons(sub, tail)?;
    Ok((te_expr, next_stack))
}

fn unwrap_nullif_denom<H: JsonbExactHost>(h: &mut H, mut n: PgPtr) -> Result<PgPtr, H::Err> {
    loop {
        n = h.strip_relabel(n)?;
        if n == 0 || h.expr_kind(n)? != EK_FUNC {
            break;
        }
        let fi = h.op_or_func_info(n)?;
        if fi.nargs == 1 && is_float_widen_cast(fi.funcid) {
            n = h.list_nth(fi.args, 0)?;
        } else {
            break;
        }
    }
    Ok(n)
}

fn is_zero_const<H: JsonbExactHost>(h: &mut H, n: PgPtr) -> Result<bool, H::Err> {
    let d = unwrap_nullif_denom(h, n)?;
    if d == 0 || h.expr_kind(d)? != EK_CONST {
        return Ok(false);
    }
    Ok(const_is_zero(&h.const_snap(d)?))
}

fn trace_var_and_check<H: JsonbExactHost>(
    h: &mut H,
    v: PgPtr,
    stack: PgPtr,
    allow_join: bool,
    f: impl FnOnce(&mut H, PgPtr, PgPtr) -> Result<bool, H::Err>,
) -> Result<bool, H::Err> {
    let vi = h.var_info(v)?;
    if vi.varattno <= 0 {
        return Ok(false);
    }
    let rte = var_rte(h, v, stack)?;
    if rte == 0 {
        return Ok(false);
    }
    if allow_join {
        let rinfo = h.rte_info(0, rte)?;
        if rinfo.kind == RTEK_JOIN && (vi.varattno as usize) <= h.list_len(rinfo.joinaliasvars)? {
            let join_stack = h.list_copy_tail(stack, vi.varlevelsup as usize)?;
            let alias = h.list_nth(rinfo.joinaliasvars, (vi.varattno - 1) as usize)?;
            let ok = f(h, alias, join_stack)?;
            h.list_free(join_stack)?;
            return Ok(ok);
        }
    }
    let (te_expr, next_stack) = rte_source_tle(h, rte, vi.varlevelsup, stack, vi.varattno)?;
    if te_expr == 0 {
        return Ok(false);
    }
    let ok = f(h, te_expr, next_stack)?;
    h.list_free(next_stack)?;
    Ok(ok)
}

fn check_coalesce_all<H: JsonbExactHost>(
    h: &mut H,
    e: PgPtr,
    mut f: impl FnMut(&mut H, PgPtr) -> Result<bool, H::Err>,
) -> Result<bool, H::Err> {
    let args = h.coalesce_args(e)?;
    for i in 0..h.list_len(args)? {
        let a = h.list_nth(args, i)?;
        if !f(h, a)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn is_count_derived_expr<H: JsonbExactHost>(
    h: &mut H,
    mut e: PgPtr,
    stack: PgPtr,
    depth: u32,
) -> Result<bool, H::Err> {
    loop {
        e = h.strip_relabel(e)?;
        if e == 0 || h.expr_kind(e)? != EK_FUNC {
            break;
        }
        let fi = h.op_or_func_info(e)?;
        if fi.nargs == 1 && is_int_widen_cast(fi.funcid) {
            e = h.list_nth(fi.args, 0)?;
        } else {
            break;
        }
    }
    if e == 0 || depth > 16 {
        return Ok(false);
    }
    match h.expr_kind(e)? {
        EK_CONST => Ok(const_is_small_nonneg_int(&h.const_snap(e)?)),
        EK_COALESCE => {
            check_coalesce_all(h, e, |h, a| is_count_derived_expr(h, a, stack, depth + 1))
        }
        EK_AGGREF => {
            let fid = h.aggref_fnoid(e)?;
            Ok(fid == F_COUNT_STAR || fid == F_COUNT_ANY)
        }
        EK_VAR => trace_var_and_check(h, e, stack, true, |h, expr, stk| {
            is_count_derived_expr(h, expr, stk, depth + 1)
        }),
        _ => Ok(false),
    }
}

fn resolve_json_source_subquery<H: JsonbExactHost>(
    h: &mut H,
    expr: PgPtr,
    stack: PgPtr,
    depth: u32,
    fieldnum: i16,
) -> Result<Option<bool>, H::Err> {
    let e = h.strip_relabel(expr)?;
    if e == 0 || depth > 16 || h.expr_kind(e)? != EK_VAR {
        return Ok(None);
    }
    let vi = h.var_info(e)?;
    let rte = var_rte(h, e, stack)?;
    if rte == 0 {
        return Ok(None);
    }
    if vi.varattno > 0 {
        let (te_expr, next_stack) = rte_source_tle(h, rte, vi.varlevelsup, stack, vi.varattno)?;
        if te_expr == 0 {
            return Ok(None);
        }
        let res = resolve_json_source_subquery(h, te_expr, next_stack, depth + 1, fieldnum)?;
        h.list_free(next_stack)?;
        return Ok(res);
    }
    if vi.varattno != 0 || fieldnum <= 0 {
        return Ok(None);
    }
    let (te_expr, next_stack) = rte_source_tle(h, rte, vi.varlevelsup, stack, fieldnum)?;
    if te_expr == 0 {
        return Ok(None);
    }
    let ok = json_expr_safe_for_jsonb(h, te_expr, next_stack, depth + 1)?;
    h.list_free(next_stack)?;
    Ok(Some(ok))
}

fn check_build_object_args<H: JsonbExactHost>(
    h: &mut H,
    args: PgPtr,
    nargs: usize,
    stack: PgPtr,
    depth: u32,
    for_jsonb: bool,
) -> Result<bool, H::Err> {
    if !nargs.is_multiple_of(2) {
        return Ok(false);
    }
    for idx in 0..nargs {
        let a = h.list_nth(args, idx)?;
        let et = h.expr_type(a)?;
        let t = h.base_type(et)?;
        if idx.is_multiple_of(2) {
            let key_ok = if for_jsonb {
                is_jsonb_build_key_type(t)
            } else {
                is_json_build_key_type(t)
            };
            if h.expr_kind(a)? != EK_CONST || h.const_snap(a)?.is_null || !key_ok {
                return Ok(false);
            }
        } else {
            let val_ok = if for_jsonb {
                agg_json_value_type_safe(t, true)
                    || (t == OID_JSON && json_expr_safe_for_jsonb(h, a, stack, depth)?)
            } else {
                is_json_build_scalar_val_type(t)
                    || (t == OID_JSON && json_expr_safe_for_jsonb(h, a, stack, depth)?)
            };
            if !val_ok {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn json_expr_safe_for_jsonb<H: JsonbExactHost>(
    h: &mut H,
    expr: PgPtr,
    stack: PgPtr,
    depth: u32,
) -> Result<bool, H::Err> {
    let e = h.strip_relabel(expr)?;
    if e == 0 || depth > 16 {
        return Ok(false);
    }
    match h.expr_kind(e)? {
        EK_CONST => Ok(true),
        EK_COALESCE => check_coalesce_all(h, e, |h, a| {
            json_expr_safe_for_jsonb(h, a, stack, depth + 1)
        }),
        EK_FIELDSELECT => {
            let (arg, fieldnum) = h.fieldselect_info(e)?;
            Ok(resolve_json_source_subquery(h, arg, stack, depth + 1, fieldnum)? == Some(true))
        }
        EK_VAR => trace_var_and_check(h, e, stack, false, |h, expr, stk| {
            json_expr_safe_for_jsonb(h, expr, stk, depth + 1)
        }),
        EK_FUNC => {
            let fi = h.op_or_func_info(e)?;
            let cat_oid = h.json_build_object_catalog_oid()?;
            if fi.funcid != F_JSON_BUILD_OBJECT_ANY
                && fi.funcid != F_JSON_BUILD_OBJECT_EMPTY
                && (cat_oid == 0 || fi.funcid != cat_oid)
            {
                return Ok(false);
            }
            check_build_object_args(h, fi.args, fi.nargs, stack, depth + 1, false)
        }
        _ => Ok(false),
    }
}

fn bounded_float_op_oid<H: JsonbExactHost>(
    h: &mut H,
    fid: u32,
    args: PgPtr,
    nargs: usize,
    stack: PgPtr,
) -> Result<bool, H::Err> {
    if is_bounded_float_arith_oid(fid) {
        return Ok(true);
    }
    if fid == F_JSONB_BUILD_OBJECT_ANY || fid == F_JSONB_BUILD_OBJECT_EMPTY {
        return check_build_object_args(h, args, nargs, stack, 0, true);
    }
    if fid == F_INT8PL {
        if nargs != 2 {
            return Ok(false);
        }
        let a0 = h.list_nth(args, 0)?;
        let a1 = h.list_nth(args, 1)?;
        return Ok(
            is_count_derived_expr(h, a0, stack, 0)? && is_count_derived_expr(h, a1, stack, 0)?
        );
    }
    if fid == F_INT4_NUMERIC {
        if nargs == 1 {
            let a0 = h.list_nth(args, 0)?;
            if h.expr_kind(a0)? == EK_AGGREF {
                let fnoid = h.aggref_fnoid(a0)?;
                return Ok(fnoid == F_SUM_INT8 || fnoid == F_COUNT_STAR || fnoid == F_COUNT_ANY);
            }
        }
        return Ok(false);
    }
    if is_float_div_oid(fid) && nargs == 2 {
        let raw_den = h.list_nth(args, 1)?;
        let den = unwrap_nullif_denom(h, raw_den)?;
        if den != 0 && h.expr_kind(den)? == EK_CONST {
            return Ok(const_is_nonzero_float_or_null(&h.const_snap(den)?));
        }
        if den != 0 && h.expr_kind(den)? == EK_NULLIF {
            let nargs_ni = h.nullif_args(den)?;
            if h.list_len(nargs_ni)? == 2 {
                let rhs = h.list_nth(nargs_ni, 1)?;
                return is_zero_const(h, rhs);
            }
        }
    }
    Ok(false)
}

fn numeric_cast_arg_covered<H: JsonbExactHost>(
    h: &mut H,
    n: PgPtr,
    cx: PgPtr,
    stack: PgPtr,
    target_relid: u32,
) -> Result<bool, H::Err> {
    let kind = h.expr_kind(n)?;
    let raw_arg = if kind == EK_COERCE_IO {
        h.coerce_io_info(n)?.0
    } else if kind == EK_FUNC {
        let fi = h.op_or_func_info(n)?;
        if fi.nargs == 1 {
            h.list_nth(fi.args, 0)?
        } else {
            0
        }
    } else {
        0
    };
    let arg = h.strip_relabel(raw_arg)?;
    if arg == 0 || h.expr_kind(arg)? != EK_OP {
        return Ok(false);
    }
    let oi = h.op_or_func_info(arg)?;
    if (oi.funcid != F_JSONB_OBJECT_FIELD_TEXT && oi.funcid != F_JSONB_EXTRACT_PATH_TEXT)
        || oi.nargs != 2
    {
        return Ok(false);
    }
    let doc = h.list_nth(oi.args, 0)?;
    let k = h.list_nth(oi.args, 1)?;
    let mut path = h.make_text_const_path(k)?;
    if path == 0 {
        return Ok(false);
    }
    let tr = trace_expr_to_rel(h, doc, stack, target_relid, Some(&mut path))?;
    if !tr.found {
        return Ok(false);
    }
    h.schema_covers_path(cx, tr.heap_att, path, false)
}

/// Decision returned by `check_exact_expr_node` to the thin C `expression_tree_walker` driver.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ExactWalkAction {
    /// Node is safe and its children do NOT need further walking.
    SafeSkipChildren,
    /// Node is safe; continue walking its children.
    SafeRecurse,
    /// Node is unsafe; abort walk (`cx->bad = true`).
    Bad,
}

fn check_exact_srf_args<H: JsonbExactHost>(
    h: &mut H,
    nargs: usize,
    args: PgPtr,
    cx: PgPtr,
    stack: PgPtr,
    target_relid: u32,
) -> Result<ExactWalkAction, H::Err> {
    if nargs != 1 {
        return Ok(ExactWalkAction::Bad);
    }
    let a0 = h.list_nth(args, 0)?;
    let mut path = 0u64;
    let tr = trace_expr_to_rel(h, a0, stack, target_relid, Some(&mut path))?;
    if !tr.found || !h.schema_covers_path(cx, tr.heap_att, path, true)? {
        return Ok(ExactWalkAction::Bad);
    }
    Ok(ExactWalkAction::SafeSkipChildren)
}

/// Evaluates one non-Query node in `sift_exact_expr_walker` (`src/agg/jsonb_exact_safe.c`).
pub fn check_exact_expr_node<H: JsonbExactHost>(
    h: &mut H,
    n: PgPtr,
    cx: PgPtr,
    stack: PgPtr,
    target_relid: u32,
    allow_float_arith: bool,
) -> Result<ExactWalkAction, H::Err> {
    let kind = h.expr_kind(n)?;
    if kind == EK_AGGREF {
        let q = h.list_nth(stack, 0)?;
        if h.aggref_raises(n, q)? {
            return Ok(ExactWalkAction::Bad);
        }
        return Ok(ExactWalkAction::SafeRecurse);
    }
    if (kind == EK_COERCE_IO || kind == EK_FUNC)
        && matches!(h.expr_type(n)?, OID_FLOAT8 | OID_FLOAT4 | OID_NUMERIC)
        && h.node_may_raise(n)?
    {
        let arg = if kind == EK_COERCE_IO {
            h.coerce_io_info(n)?.0
        } else {
            let fi = h.op_or_func_info(n)?;
            if fi.nargs == 1 {
                h.list_nth(fi.args, 0)?
            } else {
                0
            }
        };
        let atyp = if arg != 0 { h.expr_type(arg)? } else { 0 };
        if kind == EK_FUNC && !matches!(atyp, OID_TEXT | OID_JSONB | OID_VARCHAR) {
            return Ok(ExactWalkAction::SafeRecurse);
        }
        if numeric_cast_arg_covered(h, n, cx, stack, target_relid)? {
            return Ok(ExactWalkAction::SafeSkipChildren);
        }
        if arg != 0 && h.expr_kind(arg)? == EK_OP {
            let oi = h.op_or_func_info(arg)?;
            if oi.funcid == F_JSONB_EXTRACT_PATH_TEXT && oi.nargs == 2 {
                let a0 = h.list_nth(oi.args, 0)?;
                let a1 = h.list_nth(oi.args, 1)?;
                if h.expr_kind(a0)? == EK_VAR && h.expr_kind(a1)? == EK_CONST {
                    let cs = h.const_snap(a1)?;
                    if !cs.is_null && cs.typid == OID_TEXTARRAY && cs.is_empty_text_array {
                        let vi = h.var_info(a0)?;
                        let rte = var_rte(h, a0, stack)?;
                        if rte != 0 {
                            let rinfo = h.rte_info(0, rte)?;
                            if rinfo.kind == RTEK_FUNCTION {
                                let fe = h.rtf_single_funcexpr(rinfo.functions)?;
                                if fe != 0 {
                                    let fi = h.op_or_func_info(fe)?;
                                    if (fi.funcid == F_JSONB_EACH || fi.funcid == F_JSONB_EACH_TEXT)
                                        && fi.nargs == 1
                                    {
                                        let srf_stk = if vi.varlevelsup > 0 {
                                            h.list_copy_tail(stack, vi.varlevelsup as usize)?
                                        } else {
                                            stack
                                        };
                                        let mut path = 0u64;
                                        let farg = h.list_nth(fi.args, 0)?;
                                        let tr = trace_expr_to_rel(
                                            h,
                                            farg,
                                            srf_stk,
                                            target_relid,
                                            Some(&mut path),
                                        )?;
                                        let cov = tr.found
                                            && h.schema_covers_path(cx, tr.heap_att, path, true)?;
                                        if srf_stk != stack {
                                            h.list_free(srf_stk)?;
                                        }
                                        h.list_free(path)?;
                                        if cov {
                                            return Ok(ExactWalkAction::SafeSkipChildren);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        return Ok(ExactWalkAction::Bad);
    }
    if kind == EK_FUNC || kind == EK_OP {
        let info = h.op_or_func_info(n)?;
        if kind == EK_FUNC && is_exact_jsonb_srf(info.funcid) {
            return check_exact_srf_args(h, info.nargs, info.args, cx, stack, target_relid);
        }
        let bounded = allow_float_arith
            && bounded_float_op_oid(h, info.funcid, info.args, info.nargs, stack)?;
        if !bounded && h.shallow_call_raises(n)? {
            if stack != 0 {
                let q0 = h.list_nth(stack, 0)?;
                if !h.query_expr_may_raise(q0, n)? {
                    return Ok(ExactWalkAction::SafeSkipChildren);
                }
            }
            return Ok(ExactWalkAction::Bad);
        }
        return Ok(ExactWalkAction::SafeRecurse);
    }
    if kind == EK_COERCE_IO {
        let (arg, restype) = h.coerce_io_info(n)?;
        let atyp = h.expr_type(arg)?;
        if (restype == OID_JSON && atyp == OID_JSONB)
            || (restype == OID_JSONB
                && atyp == OID_JSON
                && json_expr_safe_for_jsonb(h, arg, stack, 0)?)
        {
            return Ok(ExactWalkAction::SafeRecurse);
        }
    }
    if h.node_raises_itself(n)? {
        return Ok(ExactWalkAction::Bad);
    }
    if kind == EK_RTE {
        let rinfo = h.rte_info(0, n)?;
        if rinfo.kind == RTEK_FUNCTION {
            let fe = h.rtf_single_funcexpr(rinfo.functions)?;
            if fe != 0 {
                let fi = h.op_or_func_info(fe)?;
                if is_exact_jsonb_srf(fi.funcid) {
                    return check_exact_srf_args(h, fi.nargs, fi.args, cx, stack, target_relid);
                }
            }
        }
        return Ok(ExactWalkAction::SafeSkipChildren);
    }
    Ok(ExactWalkAction::SafeRecurse)
}

/// Result of checking one CTE body query (`check_cte_body_query`).
#[derive(Clone, Debug, Default)]
pub struct CteBodyCheckResult {
    pub ok: bool,
    pub saw_raising: bool,
    pub children: Vec<(PgPtr, PgPtr)>,
}

/// Checks one `Query` node inside `body_raising_walk` (`sift_agg_cte_body_exact_bounded`).
pub fn check_cte_body_query<H: JsonbExactHost>(
    h: &mut H,
    q: PgPtr,
    top: PgPtr,
    cur_stack: PgPtr,
) -> Result<CteBodyCheckResult, H::Err> {
    let mut saw_raising = false;
    let has_setops = h.query_has_setops(q)?;
    let rt = h.query_rtable(q)?;
    let nrt = h.list_len(rt)?;

    if !has_setops {
        let quals = h.query_jointree_quals(q)?;
        if quals != 0 && h.query_qual_may_raise(q, quals)? {
            saw_raising = true;
            let mut found_rel = false;
            for i in 0..nrt {
                let rte = h.list_nth(rt, i)?;
                let rinfo = h.rte_info(0, rte)?;
                if rinfo.kind == RTEK_RELATION
                    && h.rel_exact_bounded(rinfo.relid, (i + 1) as u32, q, quals, top)?
                {
                    found_rel = true;
                    break;
                }
            }
            if !found_rel {
                return Ok(CteBodyCheckResult {
                    ok: false,
                    saw_raising: true,
                    children: Vec::new(),
                });
            }
        }
        for i in 0..nrt {
            let rte = h.list_nth(rt, i)?;
            let rinfo = h.rte_info(0, rte)?;
            if rinfo.kind != RTEK_FUNCTION {
                continue;
            }
            let fe = h.rtf_single_funcexpr(rinfo.functions)?;
            if fe == 0 {
                continue;
            }
            let fi = h.op_or_func_info(fe)?;
            if !is_exact_jsonb_srf(fi.funcid) || fi.nargs != 1 {
                continue;
            }
            saw_raising = true;
            let a0 = h.list_nth(fi.args, 0)?;
            let tr = trace_expr_to_rel(h, a0, cur_stack, 0, None)?;
            if !tr.found {
                return Ok(CteBodyCheckResult {
                    ok: false,
                    saw_raising: true,
                    children: Vec::new(),
                });
            }
            let rel_quals = h.query_jointree_quals(tr.rel_q)?;
            if !h.rel_exact_bounded(tr.relid, tr.varno, tr.rel_q, rel_quals, top)? {
                return Ok(CteBodyCheckResult {
                    ok: false,
                    saw_raising: true,
                    children: Vec::new(),
                });
            }
        }
    }

    let mut children = Vec::new();
    for i in 0..nrt {
        let rte = h.list_nth(rt, i)?;
        let rinfo = h.rte_info(0, rte)?;
        if rinfo.kind == RTEK_CTE
            && !rinfo.self_reference
            && (rinfo.ctelevelsup as usize) < h.list_len(cur_stack)?
        {
            let owner = h.list_nth(cur_stack, rinfo.ctelevelsup as usize)?;
            let ctes = h.query_ctelist(owner)?;
            for j in 0..h.list_len(ctes)? {
                let cte = h.list_nth(ctes, j)?;
                let (cname, rec, cq) = h.cte_info(cte)?;
                if !rec && cq != 0 && h.cstr_eq(cname, rinfo.ctename)? {
                    let sub_stk = h.list_copy_tail(cur_stack, rinfo.ctelevelsup as usize)?;
                    children.push((cq, sub_stk));
                    break;
                }
            }
        } else if rinfo.kind == RTEK_SUBQUERY && rinfo.subquery != 0 {
            children.push((rinfo.subquery, 0));
        }
    }
    Ok(CteBodyCheckResult {
        ok: true,
        saw_raising,
        children,
    })
}
