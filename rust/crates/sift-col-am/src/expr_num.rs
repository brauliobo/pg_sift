//! Safe Rust numeric affine-product matching and `CASE`/`FILTER`/`COALESCE` aggregate
//! planner rewrites (`src/agg/expr/num_pg.c`).

use crate::pg::{
    F_INT4_INT2, INT2OID, INT4OID, INT8OID, NUMERICOID, TAG_BOOLEXPR, TAG_CASEEXPR, TAG_COALESCE,
    TAG_CONST, TAG_FUNCEXPR, TAG_NULLTEST, TAG_VAR,
};
use sift_host::SiftError;

const F_SUM_INT2: u32 = 2109;
const F_SUM_INT4: u32 = 2108;
const F_SUM_INT8: u32 = 2107;
const F_COUNT_STAR: u32 = 2803;

const AGGKIND_NORMAL: u8 = b'n';
const AND_EXPR: u64 = 0;
const IS_NULL: u8 = 0;
const IS_NOT_NULL: u8 = 1;

const FN_SUM: u64 = 1;
const FN_COUNT: u64 = 2;
const FN_MIN: u64 = 3;
const FN_MAX: u64 = 4;
const FN_AVG: u64 = 5;

#[derive(Copy, Clone, Debug, Default)]
pub struct NumFactor {
    pub col_idx: usize,
    pub col_scale: i32,
    pub k: i64,
    pub neg: bool,
    pub p: i32,
    pub s: i32,
}

#[derive(Copy, Clone, Debug)]
pub(crate) struct CaseAggMatch {
    pub cond: u64,
    pub val: u64,
    pub else_zero: bool,
    pub typid: u32,
}

pub(crate) type AggrefInfo = (u32, u32, u64, u64, u8, bool, bool, bool, bool);

/// Abstract host over PG expression / Aggref handles for `num_pg.c`.
pub trait ExprNumHost {
    fn node_tag(&self, n: u64) -> Result<u64, SiftError>;
    fn list_len(&self, l: u64) -> Result<usize, SiftError>;
    fn list_nth(&self, l: u64, i: usize) -> Result<u64, SiftError>;

    #[inline]
    fn list_items(&self, l: u64) -> Result<sift_host::StackVec<u64, 16>, SiftError> {
        let n = self.list_len(l)?;
        let mut out = sift_host::StackVec::with_capacity(n);
        for item in self.list_items(l)? {
            out.push(item);
        }
        Ok(out)
    }

    #[inline]
    fn list_pair(&self, l: u64) -> Result<Option<(u64, u64)>, SiftError> {
        if self.list_len(l)? != 2 {
            return Ok(None);
        }
        Ok(Some((self.list_nth(l, 0)?, self.list_nth(l, 1)?)))
    }
    fn equal(&self, a: u64, b: u64) -> Result<bool, SiftError>;
    fn expr_type(&self, e: u64) -> Result<u32, SiftError>;
    fn expr_coll(&self, e: u64) -> Result<u32, SiftError>;
    fn expr_safe(&self, e: u64) -> Result<bool, SiftError>;
    fn contain_volatile(&self, e: u64) -> Result<bool, SiftError>;
    fn type_is_rowtype(&self, t: u32) -> Result<bool, SiftError>;
    fn agg_class(&self, t: u32) -> Result<i32, SiftError>;
    fn op_info(&self, op: u64) -> Result<(u32, u64), SiftError>;
    /// `1='+', 2='-', 3='*', 0=other` for catalog numeric binary op.
    fn numeric_op_code(&self, e: u64) -> Result<u8, SiftError>;
    fn func_code(&self, fid: u32) -> Result<u64, SiftError>;
    fn func_info(&self, f: u64) -> Result<(u32, u64), SiftError>;
    fn bool_info(&self, b: u64) -> Result<(u64, u64), SiftError>;
    fn nulltest_info(&self, nt: u64) -> Result<(u8, bool, u64), SiftError>;
    fn aggref_info(&self, a: u64) -> Result<AggrefInfo, SiftError>;
    fn te_expr(&self, te: u64) -> Result<u64, SiftError>;
    fn case_info(&self, ce: u64) -> Result<(u64, u64, u64, u32, u32), SiftError>;
    fn casewhen_info(&self, cw: u64) -> Result<(u64, u64), SiftError>;
    fn coalesce_info(&self, c: u64) -> Result<(u64, u32), SiftError>;
    fn const_info(&self, k: u64) -> Result<(u32, bool, i64), SiftError>;
    fn const_scaled_numeric(&self, k: u64) -> Result<Option<(i64, i32)>, SiftError>;
    fn resolve_num_col(&self, var_node: u64) -> Result<Option<(usize, i32)>, SiftError>;
    fn make_and2(&self, a: u64, b: u64) -> Result<u64, SiftError>;
    fn make_and_list(&self, nodes: &[u64]) -> Result<u64, SiftError>;
    fn build_filtered_agg(
        &self,
        a: u64,
        cond: u64,
        val: u64,
        count_star: bool,
    ) -> Result<u64, SiftError>;
    fn build_count_star(&self, a: u64) -> Result<u64, SiftError>;
    fn build_count_arg(&self, a: u64, arg: u64, filter: u64) -> Result<u64, SiftError>;
    fn build_copy_with_filter(&self, a: u64, filter: u64) -> Result<u64, SiftError>;
    fn build_case_sum1_else0(&self, a: u64, cond: u64) -> Result<u64, SiftError>;
    fn build_case_sum_else0(&self, a: u64, cond: u64, val: u64) -> Result<u64, SiftError>;
    fn build_count_null_diff(&self, a: u64, v: u64, rest: u64) -> Result<u64, SiftError>;
    fn build_sum_coalesce0(&self, a: u64, sum_fn: u32, cv: u64) -> Result<u64, SiftError>;
    fn build_sum1_unless_none(&self, a: u64) -> Result<u64, SiftError>;
    fn build_filter_to_case(&self, a: u64) -> Result<u64, SiftError>;
}

#[inline]
pub(crate) fn pow10_i64(p: i32) -> i64 {
    let mut r = 1i64;
    for _ in 0..p.max(0) {
        r = r.wrapping_mul(10);
    }
    r
}

fn const_is(host: &impl ExprNumHost, e: u64, n: i64) -> Result<bool, SiftError> {
    if host.node_tag(e)? != TAG_CONST {
        return Ok(false);
    }
    let (ty, isnull, iv) = host.const_info(e)?;
    if isnull {
        return Ok(false);
    }
    match ty {
        INT2OID | INT4OID | INT8OID => Ok(iv == n),
        NUMERICOID => Ok(host
            .const_scaled_numeric(e)?
            .is_some_and(|(v, sc)| v == n.wrapping_mul(pow10_i64(sc)))),
        _ => Ok(false),
    }
}

fn has_dec(host: &impl ExprNumHost, e: u64) -> Result<bool, SiftError> {
    if host.node_tag(e)? != TAG_CONST {
        return Ok(false);
    }
    let (ty, isnull, _) = host.const_info(e)?;
    if isnull || ty != NUMERICOID {
        return Ok(false);
    }
    Ok(host.const_scaled_numeric(e)?.is_some_and(|(_, sc)| sc > 0))
}

fn match_factor(host: &impl ExprNumHost, e: u64) -> Result<Option<NumFactor>, SiftError> {
    if host.node_tag(e)? == TAG_VAR {
        let Some((idx, sc)) = host.resolve_num_col(e)? else {
            return Ok(None);
        };
        return Ok(Some(NumFactor {
            col_idx: idx,
            col_scale: sc,
            k: 0,
            neg: false,
            p: 0,
            s: sc,
        }));
    }
    let code = host.numeric_op_code(e)?;
    if code == 0 || code == 3 {
        return Ok(None);
    }
    let (_, args) = host.op_info(e)?;
    let l = host.list_nth(args, 0)?;
    let r = host.list_nth(args, 1)?;
    let col_first = host.node_tag(l)? == TAG_VAR;
    let col_node = if col_first { l } else { r };
    let cst_node = if col_first { r } else { l };
    let Some((idx, col_sc)) = host.resolve_num_col(col_node)? else {
        return Ok(None);
    };
    if host.node_tag(cst_node)? != TAG_CONST {
        return Ok(None);
    }
    let (cty, cnull, _) = host.const_info(cst_node)?;
    if cnull || cty != NUMERICOID {
        return Ok(None);
    }
    let Some((c, sc)) = host.const_scaled_numeric(cst_node)? else {
        return Ok(None);
    };
    let s = col_sc.max(sc);
    let p = s - col_sc;
    let diff = s - sc;
    if diff > 18 {
        return Ok(None);
    }
    let p10 = pow10_i64(diff);
    if c != 0 && p10 > i64::MAX / c.unsigned_abs().min(i64::MAX as u64) as i64 {
        return Ok(None);
    }
    let mut k = c.wrapping_mul(p10);
    let is_sub = code == 2;
    let neg = is_sub && !col_first;
    if is_sub && col_first {
        k = -k;
    }
    Ok(Some(NumFactor {
        col_idx: idx,
        col_scale: col_sc,
        k,
        neg,
        p,
        s,
    }))
}

fn collect_factors(
    host: &impl ExprNumHost,
    e: u64,
    max_factors: usize,
    out: &mut Vec<NumFactor>,
) -> Result<bool, SiftError> {
    if host.numeric_op_code(e)? == 3 {
        let (_, args) = host.op_info(e)?;
        let l = host.list_nth(args, 0)?;
        let r = host.list_nth(args, 1)?;
        return Ok(collect_factors(host, l, max_factors, out)?
            && collect_factors(host, r, max_factors, out)?);
    }
    if out.len() >= max_factors {
        return Ok(false);
    }
    let Some(f) = match_factor(host, e)? else {
        return Ok(false);
    };
    out.push(f);
    Ok(true)
}

/// Safe Rust matcher for `sift_vn_derive_of`. Returns `(factors, total_scale)`.
pub fn match_vn_derive(
    host: &impl ExprNumHost,
    e: u64,
    max_factors: usize,
) -> Result<Option<(Vec<NumFactor>, i32)>, SiftError> {
    if host.numeric_op_code(e)? == 0 {
        return Ok(None);
    }
    let mut facs = Vec::with_capacity(max_factors);
    if !collect_factors(host, e, max_factors, &mut facs)? {
        return Ok(None);
    }
    if facs.len() == 1 && facs[0].k == 0 && !facs[0].neg && facs[0].p == 0 {
        return Ok(None);
    }
    let scale: i32 = facs.iter().map(|f| f.s).sum();
    if scale > 30 {
        return Ok(None);
    }
    Ok(Some((facs, scale)))
}

fn case_agg_of(
    host: &impl ExprNumHost,
    a: u64,
    allow_zero: bool,
    allow_dist: bool,
) -> Result<Option<CaseAggMatch>, SiftError> {
    let (fnoid, _, args, filter, kind, star, variadic, has_ord, has_dist) = host.aggref_info(a)?;
    let fcode = host.func_code(fnoid)?;
    let sc = fcode == FN_SUM || fcode == FN_COUNT;
    let other_ok = !allow_zero && matches!(fcode, FN_MIN | FN_MAX | FN_AVG);
    if (!allow_dist && has_dist)
        || has_ord
        || kind != AGGKIND_NORMAL
        || variadic
        || star
        || host.list_len(args)? != 1
        || !(sc || other_ok)
    {
        return Ok(None);
    }
    let ce = host.te_expr(host.list_nth(args, 0)?)?;
    if host.node_tag(ce)? != TAG_CASEEXPR {
        return Ok(None);
    }
    let (carg, cargs, defres, ctype, ccoll) = host.case_info(ce)?;
    if carg != 0 || host.list_len(cargs)? != 1 {
        return Ok(None);
    }
    let cw = host.list_nth(cargs, 0)?;
    let (wexpr, wres) = host.casewhen_info(cw)?;
    if host.expr_type(wres)? != ctype || host.expr_coll(wres)? != ccoll {
        return Ok(None);
    }
    let cond = if filter != 0 {
        host.make_and2(filter, wexpr)?
    } else {
        wexpr
    };
    let def_is_null =
        defres == 0 || (host.node_tag(defres)? == TAG_CONST && host.const_info(defres)?.1);
    if def_is_null {
        return Ok(Some(CaseAggMatch {
            cond,
            val: wres,
            else_zero: false,
            typid: ctype,
        }));
    }
    let ez =
        allow_zero && sc && filter == 0 && const_is(host, defres, 0)? && !has_dec(host, defres)?;
    if !ez {
        return Ok(None);
    }
    Ok(Some(CaseAggMatch {
        cond,
        val: wres,
        else_zero: true,
        typid: ctype,
    }))
}

fn is_plain_cs(host: &impl ExprNumHost, a: u64) -> Result<bool, SiftError> {
    let (fnoid, _, _, filter, kind, star, variadic, has_ord, has_dist) = host.aggref_info(a)?;
    Ok(fnoid == F_COUNT_STAR
        && star
        && filter != 0
        && !has_dist
        && !has_ord
        && kind == AGGKIND_NORMAL
        && !variadic)
}

fn is_int_sum1(host: &impl ExprNumHost, a: u64) -> Result<bool, SiftError> {
    let (fnoid, aggtype, args, _, kind, star, variadic, has_ord, has_dist) = host.aggref_info(a)?;
    if host.func_code(fnoid)? != FN_SUM
        || aggtype != INT8OID
        || has_dist
        || has_ord
        || kind != AGGKIND_NORMAL
        || variadic
        || star
        || host.list_len(args)? != 1
    {
        return Ok(false);
    }
    let ex = host.te_expr(host.list_nth(args, 0)?)?;
    const_is(host, ex, 1)
}

fn collect_and(host: &impl ExprNumHost, e: u64, out: &mut Vec<u64>) -> Result<(), SiftError> {
    if e == 0 {
        return Ok(());
    }
    if host.node_tag(e)? == TAG_BOOLEXPR {
        let (bop, args) = host.bool_info(e)?;
        if bop == AND_EXPR {
            for item in host.list_items(args)? {
                collect_and(host, item, out)?;
            }
            return Ok(());
        }
    }
    out.push(e);
    Ok(())
}

fn nt_arg(host: &impl ExprNumHost, e: u64, want_kind: u8) -> Result<u64, SiftError> {
    if host.node_tag(e)? != TAG_NULLTEST {
        return Ok(0);
    }
    let (ntt, isrow, arg) = host.nulltest_info(e)?;
    if ntt != want_kind || isrow || host.type_is_rowtype(host.expr_type(arg)?)? {
        return Ok(0);
    }
    Ok(arg)
}

fn split_null_filter(
    host: &impl ExprNumHost,
    filter: u64,
    kind: u8,
    match_arg: u64,
    var_only: bool,
) -> Result<Option<(u64, Vec<u64>)>, SiftError> {
    let mut conj = Vec::new();
    collect_and(host, filter, &mut conj)?;
    let mut chosen = 0u64;
    let mut chosen_arg = 0u64;
    let mut rest = Vec::new();
    for &c in &conj {
        let v = nt_arg(host, c, kind)?;
        if match_arg != 0 {
            if v != 0 && host.equal(v, match_arg)? {
                chosen_arg = match_arg;
            } else {
                rest.push(c);
            }
        } else if v != 0
            && (!var_only || host.node_tag(v)? == TAG_VAR)
            && host.agg_class(host.expr_type(v)?)? != 0
            && (chosen == 0
                || (host.node_tag(chosen_arg)? != TAG_VAR && host.node_tag(v)? == TAG_VAR))
        {
            chosen = c;
            chosen_arg = v;
            if var_only {
                break;
            }
        }
    }
    if chosen_arg == 0 {
        return Ok(None);
    }
    if match_arg == 0 {
        for &c in &conj {
            if c != chosen {
                rest.push(c);
            }
        }
    }
    if !rest.is_empty() {
        let rest_list = host.make_and_list(&rest)?;
        if !host.expr_safe(chosen_arg)? || !host.expr_safe(rest_list)? {
            return Ok(None);
        }
    }
    Ok(Some((chosen_arg, rest)))
}

/// Safe Rust implementation of `sift_vn_filter_to_case`.
pub fn run_filter_to_case(host: &impl ExprNumHost, a: u64) -> Result<u64, SiftError> {
    let (fnoid, _, args, filter, kind, star, variadic, has_ord, has_dist) = host.aggref_info(a)?;
    let fc = host.func_code(fnoid)?;
    if filter == 0
        || has_dist
        || has_ord
        || kind != AGGKIND_NORMAL
        || variadic
        || star
        || host.list_len(args)? != 1
        || (fc != FN_SUM && fc != FN_COUNT)
    {
        return Ok(0);
    }
    host.build_filter_to_case(a)
}

/// Safe Rust implementation of `sift_vn_bind_agg`.
pub fn run_bind_agg(
    host: &impl ExprNumHost,
    a: u64,
    nonempty_groups: bool,
) -> Result<u64, SiftError> {
    let mut cur = 0u64;
    if let Some(ca) = case_agg_of(host, a, false, true)? {
        let kc = host.node_tag(ca.val)? == TAG_CONST;
        let kc_null = kc && host.const_info(ca.val)?.1;
        if !kc_null {
            let (fnoid, _, _, _, _, _, _, _, has_dist) = host.aggref_info(a)?;
            let cs = host.func_code(fnoid)? == FN_COUNT && !has_dist && kc;
            if !kc || cs {
                cur = host.build_filtered_agg(a, ca.cond, ca.val, cs)?;
            }
        }
    }
    let mut base = if cur != 0 { cur } else { a };
    if is_plain_cs(host, base)? {
        let filter = host.aggref_info(base)?.3;
        if let Some((v, rest)) = split_null_filter(host, filter, IS_NOT_NULL, 0, false)? {
            let rf = host.make_and_list(&rest)?;
            cur = host.build_count_arg(base, v, rf)?;
        }
    }
    base = if cur != 0 { cur } else { a };
    let (fnoid, _, args, filter, kind, star, variadic, has_ord, _) = host.aggref_info(base)?;
    if filter != 0
        && !star
        && !has_ord
        && kind == AGGKIND_NORMAL
        && !variadic
        && host.list_len(args)? == 1
        && matches!(
            host.func_code(fnoid)?,
            FN_SUM | FN_AVG | FN_MIN | FN_MAX | FN_COUNT
        )
    {
        let arg = host.te_expr(host.list_nth(args, 0)?)?;
        if host.expr_safe(arg)?
            && let Some((_, rest)) = split_null_filter(host, filter, IS_NOT_NULL, arg, false)?
        {
            let rf = host.make_and_list(&rest)?;
            cur = host.build_copy_with_filter(base, rf)?;
        }
    }
    base = if cur != 0 { cur } else { a };
    if nonempty_groups && host.aggref_info(base)?.3 == 0 && is_int_sum1(host, base)? {
        cur = host.build_count_star(base)?;
    }
    Ok(cur)
}

/// Safe Rust implementation of one `Aggref` visit inside `case_mutator`.
pub fn run_case_mut_aggref(host: &impl ExprNumHost, a: u64) -> Result<u64, SiftError> {
    let Some(ca) = case_agg_of(host, a, true, false)? else {
        return Ok(0);
    };
    let kc = host.node_tag(ca.val)? == TAG_CONST;
    if host.expr_type(ca.val)? != ca.typid || (kc && host.const_info(ca.val)?.1) {
        return Ok(0);
    }
    let (fnoid, aggtype, _, _, _, _, _, _, _) = host.aggref_info(a)?;
    if host.func_code(fnoid)? == FN_COUNT {
        if !ca.else_zero {
            return host.build_filtered_agg(a, ca.cond, ca.val, kc);
        }
    } else if !ca.else_zero {
        if !kc {
            return host.build_filtered_agg(a, ca.cond, ca.val, false);
        }
    } else if kc {
        if aggtype == INT8OID && const_is(host, ca.val, 1)? {
            return host.build_case_sum1_else0(a, ca.cond);
        }
    } else if aggtype == INT8OID || aggtype == NUMERICOID {
        return host.build_case_sum_else0(a, ca.cond, ca.val);
    }
    Ok(0)
}

/// Safe Rust implementation of one `Aggref` visit inside `null_agg_mutator`.
pub fn run_null_mut_aggref(host: &impl ExprNumHost, a: u64) -> Result<u64, SiftError> {
    if is_plain_cs(host, a)? {
        let filter = host.aggref_info(a)?.3;
        if let Some((v, rest)) = split_null_filter(host, filter, IS_NULL, 0, true)? {
            let rf = host.make_and_list(&rest)?;
            return host.build_count_null_diff(a, v, rf);
        }
    }
    let (fnoid, _, args, filter, kind, star, variadic, has_ord, has_dist) = host.aggref_info(a)?;
    if matches!(fnoid, F_SUM_INT2 | F_SUM_INT4 | F_SUM_INT8)
        && !has_dist
        && !has_ord
        && kind == AGGKIND_NORMAL
        && !variadic
        && !star
        && host.list_len(args)? == 1
    {
        let ce = host.te_expr(host.list_nth(args, 0)?)?;
        if host.node_tag(ce)? == TAG_COALESCE {
            let (cargs, ctype) = host.coalesce_info(ce)?;
            if host.list_len(cargs)? == 2 {
                let c1 = host.list_nth(cargs, 1)?;
                if const_is(host, c1, 0)? && !has_dec(host, c1)? {
                    let mut sum_fn = fnoid;
                    let mut cv = host.list_nth(cargs, 0)?;
                    if host.expr_type(cv)? == ctype {
                        if sum_fn == F_SUM_INT4 && host.node_tag(cv)? == TAG_FUNCEXPR {
                            let (fid, fargs) = host.func_info(cv)?;
                            if fid == F_INT4_INT2 && host.list_len(fargs)? == 1 {
                                cv = host.list_nth(fargs, 0)?;
                                sum_fn = F_SUM_INT2;
                            }
                        }
                        if host.node_tag(cv)? == TAG_VAR
                            && (filter == 0 || !host.contain_volatile(filter)?)
                        {
                            return host.build_sum_coalesce0(a, sum_fn, cv);
                        }
                    }
                }
            }
        }
    }
    if is_int_sum1(host, a)? && (filter == 0 || !host.contain_volatile(filter)?) {
        return host.build_sum1_unless_none(a);
    }
    Ok(0)
}
