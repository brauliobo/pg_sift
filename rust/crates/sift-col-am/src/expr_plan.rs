//! Safe Rust AST analysis & planning helpers for PG expression evaluation
//! (`src/agg/expr/eval_pg.c`).

pub(crate) use crate::pg::{
    F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ, TAG_CASEEXPR, TAG_COALESCE, TAG_CONST, TAG_FUNCEXPR,
    TAG_OPEXPR, TAG_PARAM, TAG_SUBLINK, TAG_VAR,
};
pub use crate::pg::{INT2OID, INT4OID, INTERVALOID, TEXTOID, VARCHAROID};
use sift_host::SiftError;

pub const F_DATE_PLI: u32 = 1141;
pub(crate) const F_TIMESTAMPTZ_PL_INTERVAL: u32 = 1189;
pub(crate) const F_TIMESTAMP_PL_INTERVAL: u32 = 2032;
pub const F_DATE_PL_INTERVAL: u32 = 2071;

pub(crate) const TAG_AGGREG: u64 = 12;
pub(crate) const TAG_WINFUNC: u64 = 13;
pub(crate) const TAG_SUBPLAN: u64 = 21;
pub(crate) const TAG_ALT_SUBPLAN: u64 = 22;
pub(crate) const TAG_GROUPINGFUNC: u64 = 23;
pub(crate) const TAG_PHV: u64 = 24;
pub(crate) const TAG_CURRENTOF: u64 = 33;
pub(crate) const TAG_NEXTVALUE: u64 = 34;
pub(crate) const TAG_RELABEL: u64 = 42;

pub(crate) const PARAM_EXTERN: u32 = 0;
pub(crate) const PARAM_EXEC: u32 = 1;
pub(crate) const SIFT_AGG_MAX_COLS: usize = 256;
pub(crate) const SIFT_AGG_PGX_RELID: u32 = 1;
pub use sift_abi::agg::SAGG_C_TEXT;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CoalPlanArg {
    pub is_const: bool,
    pub const_isnull: bool,
    pub in_idx: i32,
    pub const_val: u64,
}

#[derive(Clone, Debug, Default)]
pub struct CoalPlanOut {
    pub active: bool,
    pub all_simple: bool,
    pub args: Vec<CoalPlanArg>,
}

/// Host abstraction over PG AST nodes for `eval_pg.c` planning checks.
pub trait ExprPlanHost {
    fn node_tag(&self, n: u64) -> Result<u64, SiftError>;
    fn peel(&self, n: u64) -> Result<u64, SiftError>;
    fn list_len(&self, l: u64) -> Result<usize, SiftError>;
    fn list_nth(&self, l: u64, idx: usize) -> Result<u64, SiftError>;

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
    fn expr_type(&self, n: u64) -> Result<u32, SiftError>;
    fn base_type(&self, t: u32) -> Result<u32, SiftError>;
    fn children(&self, n: u64) -> Result<sift_host::StackVec<u64, 16>, SiftError>;
    fn var_info(&self, v: u64) -> Result<(u32, i16, u32), SiftError>;
    fn const_info(&self, c: u64) -> Result<(u32, bool, i64), SiftError>;
    fn param_info(&self, p: u64) -> Result<(u32, i32), SiftError>;
    fn op_info(&self, o: u64) -> Result<(u32, u64), SiftError>;
    fn func_info(&self, f: u64) -> Result<(u32, u64), SiftError>;
    fn case_info(&self, ce: u64) -> Result<(u64, u64, u64), SiftError>;
    fn casewhen_info(&self, cw: u64) -> Result<(u64, u64), SiftError>;
    fn coalesce_info(&self, ce: u64) -> Result<(u64, u32), SiftError>;
    fn relabel_info(&self, rl: u64) -> Result<(u64, u32), SiftError>;
    fn is_zero_interval(&self, c: u64) -> Result<bool, SiftError>;
    fn volatile_or_srf(&self, n: u64) -> Result<bool, SiftError>;
    fn initplan_ok(&self, root: u64, p: u64) -> Result<bool, SiftError>;
    fn lut_subplan_ok(&self, root: u64, sp: u64) -> Result<bool, SiftError>;
    fn subplan_param_ids(&self, sp: u64) -> Result<Vec<i32>, SiftError>;
    fn subplan_cache_ok(&self, ps: u64, sp: u64) -> Result<bool, SiftError>;
    fn coal_const_val(&self, c: u64, detoast_text: bool) -> Result<u64, SiftError>;
    fn is_parallel_safe(&self, root: u64, n: u64) -> Result<bool, SiftError>;
}

pub fn run_pgexpr_exec(host: &impl ExprPlanHost, n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let tag = host.node_tag(n)?;
    if tag == TAG_SUBPLAN || tag == TAG_ALT_SUBPLAN {
        return Ok(true);
    }
    if tag == TAG_PARAM && host.param_info(n)?.0 == PARAM_EXEC {
        return Ok(true);
    }
    for ch in host.children(n)? {
        if run_pgexpr_exec(host, ch)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn int_const_is(host: &impl ExprPlanHost, n: u64, v: i64) -> Result<bool, SiftError> {
    if n == 0 || host.node_tag(n)? != TAG_CONST {
        return Ok(false);
    }
    let (ty, isnull, val) = host.const_info(n)?;
    Ok(!isnull && (ty == INT4OID || ty == INT2OID) && val == v)
}

pub fn run_case_count_pred(
    host: &impl ExprPlanHost,
    raw: u64,
    sum: bool,
) -> Result<Option<(u64, u64)>, SiftError> {
    let e = host.peel(raw)?;
    if e == 0 || host.node_tag(e)? != TAG_CASEEXPR {
        return Ok(None);
    }
    let (arg, args, def) = host.case_info(e)?;
    if arg != 0 || host.list_len(args)? != 1 {
        return Ok(None);
    }
    let (cw_expr, cw_res) = host.casewhen_info(host.list_nth(args, 0)?)?;
    if sum {
        if !int_const_is(host, cw_res, 1)? || !int_const_is(host, def, 0)? {
            return Ok(None);
        }
    } else if def != 0 && (host.node_tag(def)? != TAG_CONST || !host.const_info(def)?.1) {
        return Ok(None);
    }
    Ok(Some((cw_expr, cw_res)))
}

pub fn run_strip_zero_interval(host: &impl ExprPlanHost, mut e: u64) -> Result<u64, SiftError> {
    loop {
        e = host.peel(e)?;
        if e == 0 {
            break;
        }
        let tag = host.node_tag(e)?;
        if tag == TAG_FUNCEXPR {
            let (fid, fargs) = host.func_info(e)?;
            if host.list_len(fargs)? == 1 && (fid == F_DATE_TIMESTAMP || fid == F_DATE_TIMESTAMPTZ)
            {
                let inner = host.list_nth(fargs, 0)?;
                if host.node_tag(inner)? == TAG_OPEXPR {
                    let (fn_oid, oargs) = host.op_info(inner)?;
                    if host.list_len(oargs)? == 2
                        && fn_oid == F_DATE_PL_INTERVAL
                        && host.is_zero_interval(host.list_nth(oargs, 1)?)?
                    {
                        e = host.list_nth(oargs, 0)?;
                        continue;
                    }
                }
            }
        }
        if tag == TAG_OPEXPR {
            let (fn_oid, oargs) = host.op_info(e)?;
            if host.list_len(oargs)? == 2 {
                let arg = host.list_nth(oargs, 0)?;
                let rhs = host.list_nth(oargs, 1)?;
                if ((fn_oid == F_TIMESTAMP_PL_INTERVAL || fn_oid == F_TIMESTAMPTZ_PL_INTERVAL)
                    && host.is_zero_interval(rhs)?)
                    || (fn_oid == F_DATE_PLI && int_const_is(host, rhs, 0)?)
                {
                    e = arg;
                    continue;
                }
            }
        }
        break;
    }
    Ok(e)
}

fn plan_ok_walk(
    host: &impl ExprPlanHost,
    n: u64,
    root: u64,
    bound: bool,
    subparams: &mut Vec<i32>,
) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(true);
    }
    match host.node_tag(n)? {
        TAG_PARAM => {
            let (kind, pid) = host.param_info(n)?;
            if kind == PARAM_EXTERN && (bound || root != 0) {
                return Ok(true);
            }
            if kind != PARAM_EXEC
                || (!subparams.contains(&pid) && (root == 0 || !host.initplan_ok(root, n)?))
            {
                return Ok(false);
            }
            Ok(true)
        }
        TAG_SUBPLAN => {
            if root == 0 || !host.lut_subplan_ok(root, n)? {
                return Ok(false);
            }
            subparams.extend(host.subplan_param_ids(n)?);
            for ch in host.children(n)? {
                if !plan_ok_walk(host, ch, root, bound, subparams)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        TAG_ALT_SUBPLAN | TAG_SUBLINK | TAG_AGGREG | TAG_GROUPINGFUNC | TAG_WINFUNC | TAG_PHV
        | TAG_CURRENTOF | TAG_NEXTVALUE => Ok(false),
        TAG_VAR => {
            let (_, attno, lup) = host.var_info(n)?;
            Ok(lup == 0 && attno > 0)
        }
        _ => {
            for ch in host.children(n)? {
                if !plan_ok_walk(host, ch, root, bound, subparams)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
    }
}

pub fn run_plan_ok(
    host: &impl ExprPlanHost,
    root: u64,
    e: u64,
    bound: bool,
) -> Result<bool, SiftError> {
    if host.volatile_or_srf(e)? {
        return Ok(false);
    }
    let mut subparams = Vec::new();
    plan_ok_walk(host, e, root, bound, &mut subparams)
}

fn vars_walk(
    host: &impl ExprPlanHost,
    n: u64,
    relid: u32,
    elem_relid: u32,
    seen: &mut Vec<(u32, i16, u64)>,
    overflow: &mut bool,
    foreign: &mut bool,
) -> Result<(), SiftError> {
    if n == 0 {
        return Ok(());
    }
    if host.node_tag(n)? == TAG_VAR {
        let (vno, attno, lup) = host.var_info(n)?;
        if vno != relid && (elem_relid == 0 || vno != elem_relid) {
            if lup == 0 {
                *foreign = true;
            }
            return Ok(());
        }
        if seen.iter().any(|&(r, a, _)| r == vno && a == attno) {
            return Ok(());
        }
        if seen.len() == SIFT_AGG_MAX_COLS {
            *overflow = true;
        } else {
            seen.push((vno, attno, n));
        }
        return Ok(());
    }
    for ch in host.children(n)? {
        vars_walk(host, ch, relid, elem_relid, seen, overflow, foreign)?;
    }
    Ok(())
}

pub fn run_collect_vars(
    host: &impl ExprPlanHost,
    e: u64,
    relid: u32,
    elem_relid: u32,
) -> Result<(Vec<u64>, bool), SiftError> {
    let mut seen = Vec::new();
    let mut overflow = false;
    let mut foreign = false;
    vars_walk(
        host,
        e,
        relid,
        elem_relid,
        &mut seen,
        &mut overflow,
        &mut foreign,
    )?;
    let vars = seen.into_iter().map(|(_, _, v)| v).collect();
    Ok((vars, !overflow && !foreign))
}

fn lp_walk(host: &impl ExprPlanHost, n: u64, own: &mut Vec<i32>) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let tag = host.node_tag(n)?;
    if tag == TAG_SUBPLAN {
        own.extend(host.subplan_param_ids(n)?);
    }
    if tag == TAG_PARAM {
        let (kind, pid) = host.param_info(n)?;
        return Ok(kind == PARAM_EXEC && !own.contains(&pid));
    }
    for ch in host.children(n)? {
        if lp_walk(host, ch, own)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn run_leader_only(host: &impl ExprPlanHost, root: u64, e: u64) -> Result<bool, SiftError> {
    if e == 0 {
        return Ok(false);
    }
    let mut own = Vec::new();
    if lp_walk(host, e, &mut own)? {
        return Ok(true);
    }
    Ok(!host.is_parallel_safe(root, e)?)
}

fn coal_tm(a: u32, b: u32) -> bool {
    a == b || ((a == TEXTOID || a == VARCHAROID) && (b == TEXTOID || b == VARCHAROID))
}

pub fn run_coal_plan_init(
    host: &impl ExprPlanHost,
    e: u64,
    in_types: &[(u32, i32)],
    eval_byval: bool,
) -> Result<CoalPlanOut, SiftError> {
    let mut out = CoalPlanOut::default();
    if e == 0 || host.node_tag(e)? != TAG_COALESCE {
        return Ok(out);
    }
    let (args, coal_type) = host.coalesce_info(e)?;
    let rtype = host.base_type(coal_type)?;
    if args == 0 || rtype != host.base_type(host.expr_type(e)?)? {
        return Ok(out);
    }
    let mut all_simple = true;
    for mut a in host.list_items(args)? {
        while a != 0 && host.node_tag(a)? == TAG_RELABEL {
            let (inner, res_ty) = host.relabel_info(a)?;
            let t1 = host.base_type(host.expr_type(inner)?)?;
            let t2 = host.base_type(res_ty)?;
            if !coal_tm(t1, t2) {
                a = 0;
                break;
            }
            a = inner;
        }
        if a == 0 || out.args.len() >= SIFT_AGG_MAX_COLS {
            all_simple = false;
            break;
        }
        let tag = host.node_tag(a)?;
        if tag == TAG_CONST {
            let (cty, isnull, _) = host.const_info(a)?;
            let bcty = host.base_type(cty)?;
            if !isnull && !coal_tm(bcty, rtype) {
                all_simple = false;
                break;
            }
            let detoast = !isnull && !eval_byval && (bcty == TEXTOID || bcty == VARCHAROID);
            let val = host.coal_const_val(a, detoast)?;
            out.args.push(CoalPlanArg {
                is_const: true,
                const_isnull: isnull,
                in_idx: 0,
                const_val: val,
            });
            if !isnull {
                break;
            }
        } else if tag == TAG_VAR {
            let (vno, attno, lup) = host.var_info(a)?;
            let idx = (attno as isize) - 1;
            if vno != SIFT_AGG_PGX_RELID
                || lup != 0
                || idx < 0
                || (idx as usize) >= in_types.len()
                || in_types[idx as usize].1 != 0
                || !coal_tm(in_types[idx as usize].0, rtype)
            {
                all_simple = false;
                break;
            }
            out.args.push(CoalPlanArg {
                is_const: false,
                const_isnull: false,
                in_idx: idx as i32,
                const_val: 0,
            });
        } else {
            all_simple = false;
            break;
        }
    }
    if !out.args.is_empty() {
        out.active = true;
        out.all_simple = all_simple;
    }
    Ok(out)
}

fn cache_ok_walk(
    host: &impl ExprPlanHost,
    n: u64,
    ps: u64,
    subparams: &mut Vec<i32>,
) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(true);
    }
    match host.node_tag(n)? {
        TAG_SUBPLAN => {
            if !host.subplan_cache_ok(ps, n)? {
                return Ok(false);
            }
            subparams.extend(host.subplan_param_ids(n)?);
            for ch in host.children(n)? {
                if !cache_ok_walk(host, ch, ps, subparams)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        TAG_PARAM => {
            let (kind, pid) = host.param_info(n)?;
            if kind == PARAM_EXTERN {
                return Ok(true);
            }
            Ok(kind == PARAM_EXEC && subparams.contains(&pid))
        }
        TAG_ALT_SUBPLAN | TAG_SUBLINK | TAG_NEXTVALUE => Ok(false),
        _ => {
            for ch in host.children(n)? {
                if !cache_ok_walk(host, ch, ps, subparams)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
    }
}

pub fn run_cache_ok(host: &impl ExprPlanHost, ps: u64, e: u64) -> Result<bool, SiftError> {
    let mut subparams = Vec::new();
    cache_ok_walk(host, e, ps, &mut subparams)
}
