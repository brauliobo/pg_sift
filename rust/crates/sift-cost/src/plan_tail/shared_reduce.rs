//! Safe-Rust fact-side shared reduction analyzer for `src/agg/plan/shared_reduce.c`.

use super::host::*;
use super::shared_reduce_build::apply_shared_reduce;

/// Extension ops in `shared_reduce.c` / `shared_reduce_build.c`.
pub const SR_EXT_REL_ATT_UNIQUE_NN: u32 = 1;
pub const SR_EXT_EXACT_FLOAT: u32 = 2;
pub const SR_EXT_APPLY_C: u32 = 3;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SharedAggKind {
    None = 0,
    Sum = 1,
    Count = 2,
    Avg = 3,
    MinMax = 4,
    DistKey = 5,
    DistUnique = 6,
}

#[derive(Clone, Debug)]
pub struct SharedArm {
    pub ref_rti: u32,
    pub orig: u64,
    pub fact_rti: u32,
    pub has_dim: bool,
    pub dim_key: u64,
    pub join_eqop: u64,
    pub dim_from: u64,
    pub dim_quals: u64,
    pub cols: Vec<u64>,
}

#[derive(Clone, Debug)]
pub struct SharedAggItem {
    pub orig: u64,
    pub kind: SharedAggKind,
    pub state_col: i32,
    pub state_col2: i32,
    pub dist_fact_att: i32,
}

#[derive(Clone, Debug)]
pub struct SharedReducePlan {
    pub q: u64,
    pub setop_rti: u32,
    pub setop: u64,
    pub fact_cte: u64,
    pub fact_cte_idx: i32,
    pub arms: Vec<SharedArm>,
    pub ncols: usize,
    pub is_fact_col: Vec<bool>,
    pub fact_att_of: Vec<i32>,
    pub key_attno: i32,
    pub dim_gcols: Vec<i32>,
    pub fact_gcols: Vec<i32>,
    pub aggs: Vec<SharedAggItem>,
    pub state_aggs: Vec<u64>,
    pub copies_col: i32,
}

fn plain_arm<H: PlanTailHost>(h: &H, a: u64) -> Result<bool, H::Error> {
    let qi = h.query_info(a)?;
    let forbid = PT_QF_HAS_SETOP
        | PT_QF_HAS_AGGS
        | PT_QF_HAS_GROUP
        | PT_QF_HAS_GSETS
        | PT_QF_HAS_HAVING
        | PT_QF_HAS_WINFUNCS
        | PT_QF_HAS_SRFS
        | PT_QF_HAS_DISTINCT
        | PT_QF_HAS_SORT
        | PT_QF_HAS_LIMIT
        | PT_QF_HAS_OFFSET
        | PT_QF_HAS_ROWMARKS
        | PT_QF_HAS_CTES;
    Ok((qi.flags & PT_QF_SELECT) != 0 && (qi.flags & forbid) == 0 && qi.jointree != 0)
}

fn collect_union_arms<H: PlanTailHost>(
    h: &H,
    setop_rtable: u64,
    n: u64,
    refs: &mut Vec<u32>,
) -> Result<bool, H::Error> {
    let mut pairs = Vec::new();
    let ok = collect_union_all_arms(h, setop_rtable, n, 0, false, &mut pairs, &mut |sub| {
        plain_arm(h, sub)
    })?;
    if ok {
        refs.extend(pairs.into_iter().map(|(rti, _)| rti));
    }
    Ok(ok)
}

/// Entrypoint for `sift_shared_flatten_join_vars`.
pub fn flatten_join_vars<H: PlanTailHost>(h: &H, n: u64, rtable: u64) -> Result<u64, H::Error> {
    if n == 0 {
        return Ok(0);
    }
    if h.tag(n)? == PT_TAG_VAR {
        let v = h.var_info(n)?;
        let rlen = h.list_len(rtable)? as u32;
        if v.varlevelsup == 0 && v.varno >= 1 && v.varno <= rlen {
            let rte = h.rt_fetch(v.varno, rtable)?;
            if h.rte_info(rte)?.kind() == PT_RK_JOIN {
                let rp2 = h.rte_part(rte, 2)?;
                if rp2[3] == PT_JOIN_INNER
                    && v.varattno >= 1
                    && (v.varattno as usize) <= h.list_len(rp2[0])?
                {
                    let alias = h.copy_obj(h.list_nth(rp2[0], (v.varattno - 1) as usize)?)?;
                    return flatten_join_vars(h, alias, rtable);
                }
            }
        }
        return Ok(n);
    }
    let kids = h.walk_children(n, 1, 0)?;
    let mut out = Vec::with_capacity(kids.len());
    for k in kids {
        out.push(flatten_join_vars(h, k, rtable)?);
    }
    h.mutate_children(n, &out)
}

fn node_refs_rti<H: PlanTailHost>(h: &H, n: u64, rti: u32) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(false);
    }
    if h.tag(n)? == PT_TAG_VAR {
        let v = h.var_info(n)?;
        return Ok(v.varlevelsup == 0 && v.varno == rti);
    }
    for k in h.walk_children(n, 0, 0)? {
        if node_refs_rti(h, k, rti)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn extract_equijoin_key<H: PlanTailHost>(
    h: &H,
    mut quals: u64,
    fact_rti: u32,
) -> Result<Option<(i32, u64, u64)>, H::Error> {
    if quals == 0 {
        return Ok(None);
    }
    if h.tag(quals)? == PT_TAG_LIST {
        if h.list_len(quals)? != 1 {
            return Ok(None);
        }
        quals = h.list_nth(quals, 0)?;
    }
    if h.tag(quals)? != PT_TAG_OP {
        return Ok(None);
    }
    let op = h.op_info(quals)?;
    if h.list_len(op.args)? != 2 {
        return Ok(None);
    }
    let a0 = h.list_nth(op.args, 0)?;
    let a1 = h.list_nth(op.args, 1)?;
    if h.tag(a0)? != PT_TAG_VAR || h.tag(a1)? != PT_TAG_VAR {
        return Ok(None);
    }
    let fnoid = if op.opfuncid != PT_OID_INVALID {
        op.opfuncid
    } else {
        h.pg(PT_OP_EXPR, op.opno, 0, 0, PT_EX_OP_META)?[2]
    };
    if h.pg(PT_OP_EXPR, 0, 0, fnoid, PT_EX_OP_PROPS)?[3] == 0 {
        return Ok(None);
    }
    let lv = h.var_info(a0)?;
    let rv = h.var_info(a1)?;
    if lv.varlevelsup != 0 || rv.varlevelsup != 0 {
        return Ok(None);
    }
    if lv.varno == fact_rti && rv.varno != fact_rti {
        return Ok(Some((lv.varattno, h.copy_obj(a1)?, op.opno)));
    }
    if rv.varno == fact_rti && lv.varno != fact_rti {
        let comm = h.pg(PT_OP_EXPR, op.opno, 0, 0, PT_EX_OP_META)?[1];
        if comm == PT_OID_INVALID {
            return Ok(None);
        }
        return Ok(Some((rv.varattno, h.copy_obj(a0)?, comm)));
    }
    Ok(None)
}

fn detach_fact_from_jointree<H: PlanTailHost>(
    h: &H,
    node: u64,
    fact_rti: u32,
    key_attno: &mut i32,
    dim_key: &mut u64,
    eqop: &mut u64,
    detached: &mut bool,
) -> Result<Option<u64>, H::Error> {
    match h.tag(node)? {
        PT_TAG_RTREF => {
            if h.pg(PT_OP_NODE_GET, node, 0, 0, PT_NG_RTREF)?[0] as u32 == fact_rti {
                return Ok(None);
            }
            Ok(Some(h.copy_obj(node)?))
        }
        PT_TAG_JOIN => {
            let j = h.pg(PT_OP_NODE_GET, node, 0, 0, PT_NG_JOIN)?;
            let (jtype, larg, rarg, quals) = (j[0], j[1], j[2], j[3]);
            if jtype == PT_JOIN_INNER && !*detached {
                let mut other = 0u64;
                if h.tag(larg)? == PT_TAG_RTREF
                    && h.pg(PT_OP_NODE_GET, larg, 0, 0, PT_NG_RTREF)?[0] as u32 == fact_rti
                {
                    other = rarg;
                } else if h.tag(rarg)? == PT_TAG_RTREF
                    && h.pg(PT_OP_NODE_GET, rarg, 0, 0, PT_NG_RTREF)?[0] as u32 == fact_rti
                {
                    other = larg;
                }
                if other != 0 && !node_refs_rti(h, other, fact_rti)? {
                    let Some((ka, dk, eq)) = extract_equijoin_key(h, quals, fact_rti)? else {
                        return Ok(None);
                    };
                    *key_attno = ka;
                    *dim_key = dk;
                    *eqop = eq;
                    *detached = true;
                    return Ok(Some(h.copy_obj(other)?));
                }
            }
            if (jtype == PT_JOIN_LEFT || jtype == PT_JOIN_INNER)
                && !node_refs_rti(h, rarg, fact_rti)?
                && !node_refs_rti(h, quals, fact_rti)?
            {
                let Some(sub) = detach_fact_from_jointree(
                    h, larg, fact_rti, key_attno, dim_key, eqop, detached,
                )?
                else {
                    return Ok(None);
                };
                if !*detached {
                    return Ok(None);
                }
                let nj = h.copy_obj(node)?;
                let _ = h.pg(PT_OP_SET, nj, sub, rarg, PT_SET_JOIN_LARG)?;
                return Ok(Some(nj));
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn nonjunk_nth<H: PlanTailHost>(h: &H, tlist: u64, attno: i32) -> Result<u64, H::Error> {
    let mut n = 0i32;
    for te in h.list_collect(tlist)? {
        if h.tle_info(te)?.resjunk {
            continue;
        }
        n += 1;
        if n == attno {
            return Ok(te);
        }
    }
    Ok(0)
}

fn trace_unique_for_key<H: PlanTailHost>(
    h: &H,
    parents: &[u64],
    cur: u64,
    dist_att: i32,
    key_att: i32,
    depth: i32,
) -> Result<Option<u64>, H::Error> {
    if depth > 8 || cur == 0 {
        return Ok(None);
    }
    let qi = h.query_info(cur)?;
    let setop = h.query_part(cur, 1)?[3];
    if setop != 0 {
        let mut refs = Vec::new();
        if !collect_union_arms(h, qi.rtable, setop, &mut refs)? || refs.is_empty() {
            return Ok(None);
        }
        let mut next_p = parents.to_vec();
        next_p.push(cur);
        let mut common = PT_OID_INVALID;
        for rti in refs {
            let arte = h.rt_fetch(rti, qi.rtable)?;
            let sub = h.rte_part(arte, 1)?[0];
            let Some(r) = trace_unique_for_key(h, &next_p, sub, dist_att, key_att, depth + 1)?
            else {
                return Ok(None);
            };
            if common == PT_OID_INVALID {
                common = r;
            } else if common != r {
                return Ok(None);
            }
        }
        return Ok((common != PT_OID_INVALID).then_some(common));
    }
    let td = nonjunk_nth(h, qi.target_list, dist_att)?;
    let tk = nonjunk_nth(h, qi.target_list, key_att)?;
    if td == 0 || tk == 0 {
        return Ok(None);
    }
    let ed = flatten_join_vars(h, h.copy_obj(h.tle_info(td)?.expr)?, qi.rtable)?;
    let ek = flatten_join_vars(h, h.copy_obj(h.tle_info(tk)?.expr)?, qi.rtable)?;
    if h.tag(ed)? != PT_TAG_VAR || h.tag(ek)? != PT_TAG_VAR {
        return Ok(None);
    }
    let vd = h.var_info(ed)?;
    let vk = h.var_info(ek)?;
    let rlen = h.list_len(qi.rtable)? as u32;
    if vd.varlevelsup != 0
        || vk.varlevelsup != 0
        || vd.varno != vk.varno
        || vd.varno < 1
        || vd.varno > rlen
    {
        return Ok(None);
    }
    let rte = h.rt_fetch(vd.varno, qi.rtable)?;
    let ri = h.rte_info(rte)?;
    match ri.kind() {
        PT_RK_RELATION => {
            if h.ext(
                SR_EXT_REL_ATT_UNIQUE_NN,
                ri.relid,
                vd.varattno as i64 as u64,
                0,
                0,
                &[],
                &[],
            )?[0]
                != 0
            {
                Ok(Some(ri.relid))
            } else {
                Ok(None)
            }
        }
        PT_RK_SUBQUERY => {
            let mut next_p = parents.to_vec();
            next_p.push(cur);
            let sub = h.rte_part(rte, 1)?[0];
            trace_unique_for_key(h, &next_p, sub, vd.varattno, vk.varattno, depth + 1)
        }
        PT_RK_CTE if !ri.flag(PT_RF_SELF_REF) => {
            let level = parents.len() as i32 - ri.ctelevelsup as i32;
            if level >= 0 && (level as usize) <= parents.len() {
                let owner = if level as usize == parents.len() {
                    cur
                } else {
                    parents[level as usize]
                };
                let cname = h.rte_part(rte, 1)?[1];
                for cte in h.list_collect(h.query_part(owner, 3)?[0])? {
                    let ci = h.pg(PT_OP_NODE_GET, cte, 0, 0, PT_NG_CTE)?;
                    if h.pg(PT_OP_EXPR, ci[0], cname, 0, PT_EX_STR_EQ)?[0] != 0
                        && (ci[2] >> 8) == 0
                        && h.tag(ci[1])? == PT_TAG_QUERY
                    {
                        return trace_unique_for_key(
                            h,
                            &parents[..level as usize],
                            ci[1],
                            vd.varattno,
                            vk.varattno,
                            depth + 1,
                        );
                    }
                }
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn only_fact_cols<H: PlanTailHost>(h: &H, sr: &SharedReducePlan, n: u64) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(true);
    }
    match h.tag(n)? {
        PT_TAG_VAR => {
            let v = h.var_info(n)?;
            Ok(v.varlevelsup == 0
                && v.varno == sr.setop_rti
                && v.varattno >= 1
                && (v.varattno as usize) <= sr.ncols
                && sr.is_fact_col[(v.varattno - 1) as usize])
        }
        PT_TAG_SUBLINK => Ok(false),
        _ => {
            for k in h.walk_children(n, 0, 0)? {
                if !only_fact_cols(h, sr, k)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
    }
}

fn classify_agg<H: PlanTailHost>(
    h: &H,
    sr: &SharedReducePlan,
    a: u64,
    exact_float: bool,
) -> Result<(SharedAggKind, i32), H::Error> {
    let a1 = h.pg(PT_OP_NODE_GET, a, 0, 0, PT_NG_AGGREF)?;
    let a2 = h.pg(PT_OP_NODE_GET, a, 0, 0, PT_NG_AGGREF2)?;
    let fnoid = a1[0] & 0xFFFF_FFFF;
    let flags = a2[3];
    let fnk = h.pg(PT_OP_EXPR, fnoid, 0, 0, PT_EX_FUNC_NAME_KIND)?;
    if fnk[0] == PT_FN_OTHER
        || fnk[1] != PT_OID_PG_CATALOG
        || a2[2] != 0
        || ((flags >> 26) & 1) != 0
        || ((flags >> 16) & 0xFF) != 0
    {
        return Ok((SharedAggKind::None, 0));
    }
    if !only_fact_cols(h, sr, a1[2])? || !only_fact_cols(h, sr, a1[3])? {
        return Ok((SharedAggKind::None, 0));
    }
    if a2[1] != 0 {
        if fnk[0] != PT_FN_COUNT || h.list_len(a1[2])? != 1 || h.list_len(a2[1])? != 1 {
            return Ok((SharedAggKind::None, 0));
        }
        let arg = h.tle_info(h.list_nth(a1[2], 0)?)?.expr;
        if h.tag(arg)? != PT_TAG_VAR {
            return Ok((SharedAggKind::None, 0));
        }
        let datt = sr.fact_att_of[(h.var_info(arg)?.varattno - 1) as usize];
        if datt == sr.key_attno && a1[3] == 0 {
            return Ok((SharedAggKind::DistKey, datt));
        }
        let fq = h.pg(PT_OP_NODE_GET, sr.fact_cte, 0, 0, PT_NG_CTE)?[1];
        if trace_unique_for_key(h, &[sr.q], fq, datt, sr.key_attno, 0)?.is_some() {
            return Ok((SharedAggKind::DistUnique, datt));
        }
        return Ok((SharedAggKind::None, 0));
    }
    let argtype = if h.list_len(a2[0])? == 1 {
        h.list_nth_oid(a2[0], 0)?
    } else {
        PT_OID_INVALID
    };
    let kind = match fnk[0] {
        PT_FN_COUNT => SharedAggKind::Count,
        PT_FN_MIN | PT_FN_MAX => SharedAggKind::MinMax,
        PT_FN_SUM => match argtype {
            PT_OID_FLOAT4 | PT_OID_FLOAT8 if !exact_float => SharedAggKind::Sum,
            PT_OID_INT2 | PT_OID_INT4 | PT_OID_INT8 | PT_OID_NUMERIC => SharedAggKind::Sum,
            _ => SharedAggKind::None,
        },
        PT_FN_AVG => match argtype {
            PT_OID_FLOAT4 | PT_OID_FLOAT8 if !exact_float => SharedAggKind::Avg,
            PT_OID_INT2 | PT_OID_INT4 | PT_OID_INT8 | PT_OID_NUMERIC => SharedAggKind::Avg,
            _ => SharedAggKind::None,
        },
        _ => SharedAggKind::None,
    };
    Ok((kind, 0))
}

fn collect_aggs<H: PlanTailHost>(
    h: &H,
    sr: &mut SharedReducePlan,
    n: u64,
    exact_float: bool,
    ok: &mut bool,
) -> Result<(), H::Error> {
    if n == 0 || !*ok {
        return Ok(());
    }
    if h.tag(n)? == PT_TAG_AGGREF {
        for ex in &sr.aggs {
            if h.equal(ex.orig, n)? {
                return Ok(());
            }
        }
        let (kind, datt) = classify_agg(h, sr, n, exact_float)?;
        if kind == SharedAggKind::None {
            *ok = false;
            return Ok(());
        }
        sr.aggs.push(SharedAggItem {
            orig: n,
            kind,
            state_col: 0,
            state_col2: 0,
            dist_fact_att: datt,
        });
        return Ok(());
    }
    for k in h.walk_children(n, 0, 0)? {
        collect_aggs(h, sr, k, exact_float, ok)?;
        if !*ok {
            return Ok(());
        }
    }
    Ok(())
}

fn analyze_shared_reduce<H: PlanTailHost>(
    h: &H,
    q: u64,
) -> Result<Option<SharedReducePlan>, H::Error> {
    let qi = h.query_info(q)?;
    let need = PT_QF_SELECT | PT_QF_HAS_AGGS | PT_QF_HAS_GROUP;
    let forbid = PT_QF_HAS_GSETS
        | PT_QF_HAS_DISTINCT
        | PT_QF_HAS_WINFUNCS
        | PT_QF_HAS_SRFS
        | PT_QF_HAS_SETOP
        | PT_QF_HAS_ROWMARKS
        | PT_QF_HAS_SUBLINKS;
    if (qi.flags & need) != need || (qi.flags & forbid) != 0 || qi.jointree == 0 {
        return Ok(None);
    }
    let jf = h.pg(PT_OP_NODE_GET, qi.jointree, 0, 0, PT_NG_FROM)?;
    if jf[1] != 0 || h.list_len(jf[0])? != 1 {
        return Ok(None);
    }
    let r0 = h.list_nth(jf[0], 0)?;
    if h.tag(r0)? != PT_TAG_RTREF {
        return Ok(None);
    }
    let setop_rti = h.pg(PT_OP_NODE_GET, r0, 0, 0, PT_NG_RTREF)?[0] as u32;
    let srte = h.rt_fetch(setop_rti, qi.rtable)?;
    let sri = h.rte_info(srte)?;
    if sri.kind() != PT_RK_SUBQUERY || sri.flag(PT_RF_LATERAL | PT_RF_SEC_BARRIER) {
        return Ok(None);
    }
    let setop_q = h.rte_part(srte, 1)?[0];
    let sqi = h.query_info(setop_q)?;
    let sq_forbid =
        PT_QF_HAS_CTES | PT_QF_HAS_SORT | PT_QF_HAS_LIMIT | PT_QF_HAS_OFFSET | PT_QF_HAS_ROWMARKS;
    if (sqi.flags & PT_QF_HAS_SETOP) == 0 || (sqi.flags & sq_forbid) != 0 {
        return Ok(None);
    }
    let top_so = h.query_part(setop_q, 1)?[3];
    let mut ref_rtis = Vec::new();
    if !collect_union_arms(h, sqi.rtable, top_so, &mut ref_rtis)? || ref_rtis.len() < 2 {
        return Ok(None);
    }
    let ncols = h.list_len(h.pg(PT_OP_NODE_GET, top_so, 0, 0, PT_NG_SETOP)?[3])?;
    let mut fact_name = 0u64;
    let mut arms = Vec::with_capacity(ref_rtis.len());
    for &rti in &ref_rtis {
        let arm = h.rte_part(h.rt_fetch(rti, sqi.rtable)?, 1)?[0];
        let aqi = h.query_info(arm)?;
        if h.is_volatile(arm)? || aqi.jointree == 0 {
            return Ok(None);
        }
        let af = h.pg(PT_OP_NODE_GET, aqi.jointree, 0, 0, PT_NG_FROM)?;
        if h.list_len(af[0])? != 1 {
            return Ok(None);
        }
        let mut frti = 0u32;
        let arlen = h.list_len(aqi.rtable)? as u32;
        for r in 1..=arlen {
            let arte = h.rt_fetch(r, aqi.rtable)?;
            let ari = h.rte_info(arte)?;
            if ari.kind() == PT_RK_CTE && !ari.flag(PT_RF_SELF_REF) && ari.ctelevelsup == 2 {
                if frti != 0 {
                    return Ok(None);
                }
                frti = r;
                let cname = h.rte_part(arte, 1)?[1];
                if fact_name == 0 {
                    fact_name = cname;
                } else if h.pg(PT_OP_EXPR, fact_name, cname, 0, PT_EX_STR_EQ)?[0] == 0 {
                    return Ok(None);
                }
            }
        }
        if frti == 0 {
            return Ok(None);
        }
        arms.push(SharedArm {
            ref_rti: rti,
            orig: arm,
            fact_rti: frti,
            has_dim: false,
            dim_key: 0,
            join_eqop: 0,
            dim_from: 0,
            dim_quals: 0,
            cols: Vec::new(),
        });
    }
    if fact_name == 0 {
        return Ok(None);
    }
    let mut fact_cte = 0u64;
    let mut fact_cte_idx = -1i32;
    let ctes = h.list_collect(h.query_part(q, 3)?[0])?;
    for (idx, &cte) in ctes.iter().enumerate() {
        let ci = h.pg(PT_OP_NODE_GET, cte, 0, 0, PT_NG_CTE)?;
        if h.pg(PT_OP_EXPR, ci[0], fact_name, 0, PT_EX_STR_EQ)?[0] != 0 {
            if (ci[2] >> 8) != 0
                || (ci[2] & 0xFF) == PT_CTE_MAT_ALWAYS
                || (ci[3] as usize) != arms.len()
                || h.tag(ci[1])? != PT_TAG_QUERY
                || h.is_volatile(ci[1])?
            {
                return Ok(None);
            }
            fact_cte = cte;
            fact_cte_idx = idx as i32;
            break;
        }
    }
    if fact_cte == 0 {
        return Ok(None);
    }
    let mut any_dim = false;
    let mut key_attno = 0i32;
    for sa in &mut arms {
        let aqi = h.query_info(sa.orig)?;
        let af = h.pg(PT_OP_NODE_GET, aqi.jointree, 0, 0, PT_NG_FROM)?;
        let from = h.list_nth(af[0], 0)?;
        let quals = flatten_join_vars(h, h.copy_obj(af[1])?, aqi.rtable)?;
        if node_refs_rti(h, quals, sa.fact_rti)? {
            return Ok(None);
        }
        sa.dim_quals = quals;
        if h.tag(from)? == PT_TAG_RTREF
            && h.pg(PT_OP_NODE_GET, from, 0, 0, PT_NG_RTREF)?[0] as u32 == sa.fact_rti
        {
            sa.has_dim = false;
        } else {
            let mut katt = 0i32;
            let mut dk = 0u64;
            let mut eq = 0u64;
            let mut detached = false;
            let Some(df) = detach_fact_from_jointree(
                h,
                from,
                sa.fact_rti,
                &mut katt,
                &mut dk,
                &mut eq,
                &mut detached,
            )?
            else {
                return Ok(None);
            };
            if !detached {
                return Ok(None);
            }
            sa.dim_from = df;
            sa.dim_key = dk;
            sa.join_eqop = eq;
            sa.has_dim = true;
            any_dim = true;
            if key_attno == 0 {
                key_attno = katt;
            } else if key_attno != katt {
                return Ok(None);
            }
        }
        for te in h.list_collect(aqi.target_list)? {
            let ti = h.tle_info(te)?;
            if !ti.resjunk {
                sa.cols
                    .push(flatten_join_vars(h, h.copy_obj(ti.expr)?, aqi.rtable)?);
            }
        }
        if sa.cols.len() != ncols {
            return Ok(None);
        }
    }
    if !any_dim || key_attno <= 0 {
        return Ok(None);
    }
    let mut is_fact_col = vec![false; ncols];
    let mut fact_att_of = vec![0i32; ncols];
    for c in 0..ncols {
        let mut all_fact = true;
        let mut no_fact = true;
        let mut fatt = 0i32;
        for sa in &arms {
            let e = sa.cols[c];
            if node_refs_rti(h, e, sa.fact_rti)? {
                no_fact = false;
            }
            if h.tag(e)? == PT_TAG_VAR {
                let v = h.var_info(e)?;
                if v.varlevelsup == 0 && v.varno == sa.fact_rti && !v.has_nulling {
                    if fatt == 0 {
                        fatt = v.varattno;
                    } else if fatt != v.varattno {
                        all_fact = false;
                    }
                    continue;
                }
            }
            all_fact = false;
        }
        if all_fact && fatt > 0 {
            is_fact_col[c] = true;
            fact_att_of[c] = fatt;
        } else if !no_fact {
            return Ok(None);
        }
    }
    let mut fact_gcols = vec![key_attno];
    let mut dim_gcols = Vec::new();
    let gc = h.query_part(q, 1)?[0];
    for sgc in h.list_collect(gc)? {
        let raw = h.pg(PT_OP_EXPR, sgc, qi.target_list, 0, PT_EX_SGC_EXPR)?[0];
        let ge = h.pg(PT_OP_EXPR, q, raw, 0, PT_EX_UNGROUP)?[0];
        if h.tag(ge)? != PT_TAG_VAR {
            return Ok(None);
        }
        let v = h.var_info(ge)?;
        if v.varlevelsup != 0
            || v.varno != setop_rti
            || v.varattno < 1
            || (v.varattno as usize) > ncols
        {
            return Ok(None);
        }
        if is_fact_col[(v.varattno - 1) as usize] {
            let fa = fact_att_of[(v.varattno - 1) as usize];
            if !fact_gcols.contains(&fa) {
                fact_gcols.push(fa);
            }
        } else if !dim_gcols.contains(&v.varattno) {
            dim_gcols.push(v.varattno);
        }
    }
    let mut sr = SharedReducePlan {
        q,
        setop_rti,
        setop: setop_q,
        fact_cte,
        fact_cte_idx,
        arms,
        ncols,
        is_fact_col,
        fact_att_of,
        key_attno,
        dim_gcols,
        fact_gcols,
        aggs: Vec::new(),
        state_aggs: Vec::new(),
        copies_col: 0,
    };
    let exact_float = h.ext(SR_EXT_EXACT_FLOAT, 0, 0, 0, 0, &[], &[])?[0] != 0;
    let mut ok = true;
    collect_aggs(h, &mut sr, qi.target_list, exact_float, &mut ok)?;
    let hav = h.query_part(q, 1)?[2];
    collect_aggs(h, &mut sr, hav, exact_float, &mut ok)?;
    if !ok || sr.aggs.is_empty() {
        return Ok(None);
    }
    Ok(Some(sr))
}

fn shared_reduce_walk<H: PlanTailHost>(h: &H, n: u64, changed: &mut bool) -> Result<(), H::Error> {
    if n == 0 {
        return Ok(());
    }
    h.check_interrupts()?;
    match h.tag(n)? {
        PT_TAG_RTE => Ok(()),
        PT_TAG_QUERY => {
            if let Some(mut sr) = analyze_shared_reduce(h, n)?
                && apply_shared_reduce(h, &mut sr)?
            {
                *changed = true;
            }
            // QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES = 3
            for k in h.walk_children(n, 2, 3)? {
                shared_reduce_walk(h, k, changed)?;
            }
            Ok(())
        }
        _ => {
            for k in h.walk_children(n, 0, 0)? {
                shared_reduce_walk(h, k, changed)?;
            }
            Ok(())
        }
    }
}

/// Entrypoint for `sift_agg_shared_fact_reduce`.
pub fn run_shared_fact_reduce<H: PlanTailHost>(h: &H, q: u64) -> Result<bool, H::Error> {
    let mut changed = false;
    shared_reduce_walk(h, q, &mut changed)?;
    Ok(changed)
}
