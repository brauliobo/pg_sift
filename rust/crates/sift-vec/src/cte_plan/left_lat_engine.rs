//! EC-safe quals and lateral-after-body walkers split from `left_engine`.

use sift_plan_ir::query::records::Handle;

use sift_plan_ir::query::reader::{ExprReader, NodeReader};

use crate::cte_plan::left_engine::LeftExt;
use crate::cte_plan::left_spine::{lat_inner_subquery_ok, lat_outer_query_ok};
use crate::cte_plan::pg::{
    PgAstExt, PgAstHost, RF_HAS_SEC, RF_LATERAL, RK_FUNCTION, RK_SUBQUERY, TAG_CONST, TAG_FROM, TAG_FUNC, TAG_JOIN,
    TAG_LIST, TAG_REF,
};
use crate::cte_plan::{JOIN_KIND_INNER, JOIN_KIND_LEFT, QF_FROM_ONE_REF1_FN};

#[derive(Clone, Copy, Debug)]
pub enum EcClause<N> {
    Constant { null: bool, truth: bool },
    NullTest { level_zero: bool, not_null: bool, is_null: bool, row: bool, arg: N },
    Operator { level_zero: bool, builtin: bool, hashable: bool, raises: bool, lhs: N, null_constant: bool },
    Unsupported,
}

pub fn run_quals_ec_safe<N: Copy, E>(
    clauses: impl IntoIterator<Item = Result<EcClause<N>, E>>,
    flags: u8,
    seen: &mut Vec<N>,
    variable: impl Fn(N) -> Result<Option<(i32, i32)>, E>,
    has_vars: impl Fn(N) -> Result<bool, E>,
    equal: impl Fn(N, N) -> Result<bool, E>,
) -> Result<bool, E> {
    use crate::cte_plan::left_spine::*;
    for clause in clauses {
        let (kind, mut f, lhs) = match clause? {
            EcClause::Constant { null, truth } => {
                let f = u32::from(null) * ECF_CONST_NULL | u32::from(truth) * ECF_CONST_TRUE;
                if !ec_conjunct_step(flags, EC_KIND_CONST, f, 0, 0, false).0 {
                    return Ok(false);
                }
                continue;
            }
            EcClause::NullTest { level_zero, not_null, is_null, row, arg } => {
                let f = u32::from(level_zero) * ECF_HAS_LEVEL0
                    | u32::from(not_null) * ECF_NT_IS_NOT_NULL
                    | u32::from(is_null) * ECF_NT_IS_NULL
                    | u32::from(row) * ECF_NT_ARGISROW;
                (EC_KIND_NULLTEST, f, arg)
            }
            EcClause::Operator { level_zero, builtin, hashable, raises, lhs, null_constant } => {
                let f = ECF_KIND_NARGS_2
                    | ECF_LHS_PRESENT
                    | u32::from(level_zero) * ECF_HAS_LEVEL0
                    | u32::from(builtin) * ECF_KIND_BUILTIN
                    | u32::from(hashable) * ECF_KIND_HASHJOINABLE
                    | u32::from(raises) * ECF_KIND_MAY_RAISE
                    | u32::from(null_constant) * ECF_CONST_ARG_NULL;
                (EC_KIND_OPEXPR, f, lhs)
            }
            EcClause::Unsupported => return Ok(false),
        };
        let (lvl, att) = if let Some(info) = variable(lhs)? {
            f |= ECF_LHS_IS_VAR;
            info
        } else {
            if kind == EC_KIND_OPEXPR && has_vars(lhs)? {
                f |= ECF_LHS_HAS_VAR;
            }
            (0, 0)
        };
        let mut duplicate = false;
        for &item in seen.iter() {
            if equal(lhs, item)? {
                duplicate = true;
                break;
            }
        }
        let (ok, append) = ec_conjunct_step(flags, kind, f, lvl, att, duplicate);
        if !ok {
            return Ok(false);
        }
        if append {
            seen.push(lhs);
        }
    }
    Ok(true)
}

/// Safe-Rust implementation of `lat_from_contains_rti`.
pub fn run_from_contains_rti<H: PgAstHost>(h: &mut H, n: H::Node, rti: u32) -> Result<bool, H::Error> {
    let t = h.tag(n)?;
    if t == TAG_REF {
        return Ok(h.ast().range_ref(n)? as u32 == rti);
    }
    if t == TAG_FROM {
        let fl = h.ast().from_fields(n)?.list;
        for item in h.list_items(fl)? {
            if run_from_contains_rti(h, item, rti)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if t == TAG_JOIN {
        let jf = h.ast().join_fields(n)?;
        return Ok(run_from_contains_rti(h, jf.larg, rti)? || run_from_contains_rti(h, jf.rarg, rti)?);
    }
    Ok(false)
}

/// Safe-Rust implementation of `lat_join_after_uncond_ok`.
pub fn run_lat_join_after_uncond<H: PgAstHost>(
    h: &mut H,
    n: H::Node,
    rti: u32,
    allow_where: bool,
) -> Result<bool, H::Error> {
    let t = h.tag(n)?;
    if t == TAG_REF {
        return Ok(h.ast().range_ref(n)? as u32 == rti);
    }
    if t == TAG_FROM {
        let ff = h.ast().from_fields(n)?;
        if !allow_where && !ff.quals.is_null() {
            return Ok(false);
        }
        for item in h.list_items(ff.list)? {
            if run_from_contains_rti(h, item, rti)? {
                return run_lat_join_after_uncond(h, item, rti, allow_where);
            }
        }
        return Ok(false);
    }
    if t == TAG_JOIN {
        let jf = h.ast().join_fields(n)?;
        let jk = u32::from(jf.kind);
        let tq = jf.quals.is_null() || (h.tag(jf.quals)? == TAG_CONST && h.ast().const_fields(jf.quals)?.is_true);
        if run_from_contains_rti(h, jf.larg, rti)? {
            return Ok((jk == JOIN_KIND_LEFT || (jk == JOIN_KIND_INNER && tq))
                && run_lat_join_after_uncond(h, jf.larg, rti, allow_where)?);
        }
        if run_from_contains_rti(h, jf.rarg, rti)? {
            return Ok((jk == JOIN_KIND_INNER || jk == JOIN_KIND_LEFT)
                && tq
                && run_lat_join_after_uncond(h, jf.rarg, rti, allow_where)?);
        }
    }
    Ok(false)
}

/// Safe-Rust implementation of `lat_sub_left_spine_ok`.
pub(crate) fn run_lat_sub_left_spine<H: PgAstHost>(
    h: &mut H,
    mut n: H::Node,
    sub: H::Node,
) -> Result<Option<i32>, H::Error> {
    while h.tag(n)? == TAG_JOIN {
        let jf = h.ast().join_fields(n)?;
        if u32::from(jf.kind) != JOIN_KIND_LEFT || h.tag(jf.rarg)? != TAG_REF {
            return Ok(None);
        }
        if !jf.quals.is_null() && h.ast().qual_raise(jf.quals, sub)? {
            return Ok(None);
        }
        let rti = h.ast().range_ref(jf.rarg)?;
        let Some(ri) = h.rt_fetch(sub, rti)? else {
            return Ok(None);
        };
        let subquery = (ri.flags & 0xF) == RK_SUBQUERY && !ri.payload.is_null() && (ri.flags & RF_HAS_SEC) == 0;
        if !subquery || h.ast().cte_raise(ri.payload)? {
            return Ok(None);
        }
        n = jf.larg;
    }
    if h.tag(n)? != TAG_REF {
        return Ok(None);
    }
    let rti = h.ast().range_ref(n)?;
    let nr = h.list_len(h.qinfo(sub)?.rtable)?;
    Ok((rti >= 1 && rti <= nr).then_some(rti))
}

fn run_lat_fn_rte_ok<H: LeftExt>(
    h: &mut H,
    fn_rte: H::Node,
    expr_q: H::Node,
    var_depth: i32,
) -> Result<bool, H::Error> {
    let ri = h.ast().rte_fields(fn_rte)?;
    if (ri.flags & 0xF) != RK_FUNCTION || (ri.flags & RF_HAS_SEC) != 0 || h.list_len(ri.payload)? != 1 {
        return Ok(false);
    }
    let Some(folded) = h.ast().fold_constants(ri.payload, var_depth)? else {
        return Ok(false);
    };
    if h.tag(folded)? != TAG_LIST {
        return Ok(false);
    }
    let Some(rtf) = h.list_single(folded)? else {
        return Ok(false);
    };
    let fe = h.ast().range_function(rtf)?;
    if h.tag(fe)? != TAG_FUNC {
        return Ok(false);
    }
    let ff = h.ast().function_fields(fe)?;
    if !ff.retset || h.ast().expr_raise(ff.args, expr_q)? {
        return Ok(false);
    }
    h.lateral_function_ok(fe, fn_rte, var_depth)
}

/// Safe-Rust implementation of `sift_cte_lateral_subq_after_body_ok`.
pub fn run_lat_subq_after_body<H: LeftExt>(
    h: &mut H,
    q: H::Node,
    lat_rti: i32,
    uncond_nonempty: bool,
) -> Result<bool, H::Error> {
    let qi = h.qinfo(q)?;
    let nr = h.list_len(qi.rtable)?;
    if !lat_outer_query_ok(qi.flags, uncond_nonempty, lat_rti, nr) {
        return Ok(false);
    }
    let jt_quals = h.ast().from_fields(qi.jointree)?.quals;
    if !jt_quals.is_null() && h.ast().qual_raise(jt_quals, q)? {
        return Ok(false);
    }
    if !run_lat_join_after_uncond(h, qi.jointree, lat_rti as u32, true)? {
        return Ok(false);
    }
    let mut cur_q = q;
    let mut cur_rti = lat_rti;
    for var_depth in 1i32..=128 {
        let Some(ri) = h.rt_fetch(cur_q, cur_rti)? else {
            return Ok(false);
        };
        let rf = ri.flags;
        if (rf & 0xF) != RK_SUBQUERY || (rf & RF_LATERAL) == 0 || (rf & RF_HAS_SEC) != 0 || ri.payload.is_null() {
            return Ok(false);
        }
        let sub = h.folded_query(ri.payload)?;
        if sub.is_null() {
            return Ok(false);
        }
        let sqi = h.qinfo(sub)?;
        if !lat_inner_subquery_ok(sqi.flags)
            || h.ast().volatile(sub)?
            || h.ast().replaces(sub)?
            || h.ast().sorts_raise(sub)?
            || h.ast().expr_raise(sqi.tlist, sub)?
        {
            return Ok(false);
        }
        let sjt = h.ast().from_fields(sqi.jointree)?;
        if h.ast().qual_raise(sjt.quals, sub)? {
            return Ok(false);
        }
        if (sqi.flags & QF_FROM_ONE_REF1_FN) != 0 {
            let fn_rte = h.list_nth(sqi.rtable, 0)?;
            return run_lat_fn_rte_ok(h, fn_rte, sub, var_depth);
        }
        let Some(larg_rti) = run_lat_sub_left_spine(h, h.list_nth(sjt.list, 0)?, sub)? else {
            return Ok(false);
        };
        cur_q = sub;
        cur_rti = larg_rti;
    }
    Ok(false)
}

/// Safe-Rust implementation of `sift_cte_lateral_fn_after_body_ok`.
pub fn run_lat_fn_after_body<H: LeftExt>(
    h: &mut H,
    q: H::Node,
    rte: H::Node,
    uncond_nonempty: bool,
) -> Result<bool, H::Error> {
    if q.is_null() || rte.is_null() || (h.ast().rte_fields(rte)?.flags & RF_LATERAL) == 0 {
        return Ok(false);
    }
    let qi = h.qinfo(q)?;
    let rts = h.list_items(qi.rtable)?;
    let nr = rts.len() as i32;
    let lat_rti = rts.iter().position(|&r| r == rte).map_or(0, |i| (i + 1) as i32);
    if !lat_outer_query_ok(qi.flags, uncond_nonempty, lat_rti, nr)
        || !run_lat_join_after_uncond(h, qi.jointree, lat_rti as u32, true)?
    {
        return Ok(false);
    }
    run_lat_fn_rte_ok(h, rte, q, 0)
}
