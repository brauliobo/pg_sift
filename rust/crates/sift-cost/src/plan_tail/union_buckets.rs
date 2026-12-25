//! Safe-Rust UNION ALL scalar-aggregate bucket collapse engine for
//! `src/agg/plan/union_buckets.c`.

use super::host::*;

/// Extension ops in `union_buckets.c`.
pub const UB_EXT_BUILD_KEY_FILTER: u32 = 1;
pub const UB_EXT_BUILD_VALUES_AND_JOIN: u32 = 2;

fn null_on_empty_agg<H: PlanTailHost>(h: &H, a: u64) -> Result<bool, H::Error> {
    let a1 = h.pg(PT_OP_NODE_GET, a, 0, 0, PT_NG_AGGREF)?;
    let a2 = h.pg(PT_OP_NODE_GET, a, 0, 0, PT_NG_AGGREF2)?;
    let fnoid = a1[0] & 0xFFFF_FFFF;
    let flags = a2[3];
    if (flags & 0xFFFF) != 0 || ((flags >> 16) & 0xFF) != 0 || ((flags >> 25) & 3) != 0 {
        return Ok(false);
    }
    let fnk = h.pg(PT_OP_EXPR, fnoid, 0, 0, PT_EX_FUNC_NAME_KIND)?;
    Ok(fnk[1] == PT_OID_PG_CATALOG
        && matches!(
            fnk[0],
            PT_FN_SUM
                | PT_FN_AVG
                | PT_FN_MIN
                | PT_FN_MAX
                | PT_FN_BOOL_AND
                | PT_FN_BOOL_OR
                | PT_FN_STRING_AGG
                | PT_FN_ARRAY_AGG
        ))
}

fn scalar_agg_arm_ok<H: PlanTailHost>(h: &H, a: u64) -> Result<bool, H::Error> {
    if h.pg(PT_OP_EXPR, a, 1, 0, PT_EX_IS_SIMPLE_ARM)?[0] == 0 {
        return Ok(false);
    }
    let qi = h.query_info(a)?;
    if h.list_len(qi.rtable)? != 1 || qi.jointree == 0 {
        return Ok(false);
    }
    let f = h.pg(PT_OP_NODE_GET, qi.jointree, 0, 0, PT_NG_FROM)?;
    if h.list_len(f[0])? != 1 {
        return Ok(false);
    }
    let r0 = h.list_nth(f[0], 0)?;
    if h.tag(r0)? != PT_TAG_RTREF || h.pg(PT_OP_NODE_GET, r0, 0, 0, PT_NG_RTREF)?[0] != 1 {
        return Ok(false);
    }
    Ok(h.pg(PT_OP_EXPR, a, 0, 0, PT_EX_HAS_OUTER_VARS)?[0] == 0
        && !h.is_volatile(a)?
        && !h.may_raise(qi.target_list)?
        && !h.may_raise(f[1])?)
}

fn collect_union_arms<H: PlanTailHost>(
    h: &H,
    rtable: u64,
    node: u64,
    max_arms: usize,
    arms: &mut Vec<u64>,
) -> Result<bool, H::Error> {
    let mut pairs = Vec::new();
    let ok = collect_union_all_arms(h, rtable, node, max_arms, true, &mut pairs, &mut |sub| {
        scalar_agg_arm_ok(h, sub)
    })?;
    if ok {
        arms.extend(pairs.into_iter().map(|(_, sub)| sub));
    }
    Ok(ok)
}

fn matching_base_rel<H: PlanTailHost>(h: &H, arms: &[u64]) -> Result<bool, H::Error> {
    let q0 = arms[0];
    let qi0 = h.query_info(q0)?;
    let rte0 = h.rt_fetch(1, qi0.rtable)?;
    let ri0 = h.rte_info(rte0)?;
    if ri0.kind() != PT_RK_RELATION
        || ri0.flag(PT_RF_TABLESAMPLE | PT_RF_SEC_QUALS | PT_RF_SEC_BARRIER)
        || ri0.relkind() == PT_RELKIND_FOREIGN
        || h.pg(PT_OP_EXPR, ri0.relid, 0, 0, PT_EX_REL_PROPS)?[0] == 0
    {
        return Ok(false);
    }
    let perm0 = h.query_part(q0, 3)?[2];
    for &aq in &arms[1..] {
        let aqi = h.query_info(aq)?;
        let rte = h.rt_fetch(1, aqi.rtable)?;
        let ri = h.rte_info(rte)?;
        let perm = h.query_part(aq, 3)?[2];
        if ri.kind() != PT_RK_RELATION
            || ri.relid != ri0.relid
            || ri.flag(PT_RF_INH) != ri0.flag(PT_RF_INH)
            || ri.relkind() != ri0.relkind()
            || ri.flag(PT_RF_TABLESAMPLE | PT_RF_SEC_QUALS | PT_RF_SEC_BARRIER)
            || !h.equal(perm, perm0)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn collect_supported_aggs<H: PlanTailHost>(
    h: &H,
    n: u64,
    inner_aggs: &mut Vec<u64>,
    found_agg: &mut bool,
    ok: &mut bool,
) -> Result<(), H::Error> {
    if n == 0 || !*ok {
        return Ok(());
    }
    h.check_interrupts()?;
    match h.tag(n)? {
        PT_TAG_AGGREF => {
            if !null_on_empty_agg(h, n)? && h.pg(PT_OP_EXPR, n, 0, 0, PT_EX_IS_PG_COUNT)?[0] == 0 {
                *ok = false;
                return Ok(());
            }
            *found_agg = true;
            let mut present = false;
            for &ex in inner_aggs.iter() {
                if h.equal(ex, n)? {
                    present = true;
                    break;
                }
            }
            if !present {
                inner_aggs.push(n);
            }
            Ok(())
        }
        PT_TAG_VAR => {
            *ok = false;
            Ok(())
        }
        _ => {
            for k in h.walk_children(n, 0, 1)? {
                collect_supported_aggs(h, k, inner_aggs, found_agg, ok)?;
                if !*ok {
                    return Ok(());
                }
            }
            Ok(())
        }
    }
}

fn expr_matches_col<H: PlanTailHost>(
    h: &H,
    e: u64,
    want_type: u64,
    want_typmod: i32,
    want_coll: u64,
) -> Result<bool, H::Error> {
    let (et, em, ec) = h.expr_type_info(e)?;
    Ok(et == want_type
        && em == want_typmod
        && (ec == want_coll || ec == PT_OID_INVALID || want_coll == PT_OID_INVALID))
}

fn rewrite_outer_agg_expr<H: PlanTailHost>(
    h: &H,
    n: u64,
    inner_aggs: &[u64],
    nulled_bms: u64,
) -> Result<u64, H::Error> {
    if n == 0 {
        return Ok(0);
    }
    if h.tag(n)? == PT_TAG_AGGREF {
        let mut idx = 0usize;
        for (i, &cand) in inner_aggs.iter().enumerate() {
            if h.equal(cand, n)? {
                idx = i;
                break;
            }
        }
        let a1 = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_AGGREF)?;
        let aggtype = a1[0] >> 32;
        let aggcoll = a1[1] & 0xFFFF_FFFF;
        let v = h.pg(
            PT_OP_BUILD,
            (2u64) | (((2 + idx) as u64) << 32),
            aggtype | (u64::from((-1i32) as u32) << 32),
            aggcoll,
            PT_BLD_VAR,
        )?[0];
        let nb = h.pg(PT_OP_EXPR, nulled_bms, 0, 8, PT_EX_BMS)?[0];
        let _ = h.pg(PT_OP_SET, v, nb, 0, PT_SET_VAR_NULLING)?;
        if h.pg(PT_OP_EXPR, n, 0, 0, PT_EX_IS_PG_COUNT)?[0] != 0 {
            return Ok(h.pg(PT_OP_BUILD, v, 0, 0, PT_BLD_COALESCE_ZERO)?[0]);
        }
        return Ok(v);
    }
    let kids = h.walk_children(n, 1, 0)?;
    let mut out = Vec::with_capacity(kids.len());
    for k in kids {
        out.push(rewrite_outer_agg_expr(h, k, inner_aggs, nulled_bms)?);
    }
    h.mutate_children(n, &out)
}

fn rewrite_union_buckets<H: PlanTailHost>(h: &H, q: u64) -> Result<usize, H::Error> {
    let qi = h.query_info(q)?;
    let forbid = PT_QF_HAS_AGGS
        | PT_QF_HAS_GROUP
        | PT_QF_HAS_GSETS
        | PT_QF_HAS_HAVING
        | PT_QF_HAS_WINFUNCS
        | PT_QF_HAS_SRFS
        | PT_QF_HAS_DISTINCT
        | PT_QF_HAS_ROWMARKS
        | PT_QF_HAS_MOD_CTE
        | PT_QF_HAS_RLS
        | PT_QF_HAS_PERMINFOS;
    let nrtes = h.list_len(qi.rtable)?;
    if (qi.flags & (PT_QF_SELECT | PT_QF_HAS_SETOP)) != (PT_QF_SELECT | PT_QF_HAS_SETOP)
        || (qi.flags & forbid) != 0
        || qi.jointree == 0
        || nrtes < 2
    {
        return Ok(0);
    }
    let f = h.pg(PT_OP_NODE_GET, qi.jointree, 0, 0, PT_NG_FROM)?;
    if f[0] != 0 || f[1] != 0 {
        return Ok(0);
    }
    let setop = h.query_part(q, 1)?[3];
    let mut arms = Vec::new();
    if !collect_union_arms(h, qi.rtable, setop, nrtes, &mut arms)?
        || arms.len() != nrtes
        || arms.len() < 2
    {
        return Ok(0);
    }
    if !matching_base_rel(h, &arms)? {
        return Ok(0);
    }
    let mut arm_quals: Vec<Vec<u64>> = Vec::with_capacity(arms.len());
    for &aq in &arms {
        let jt = h.query_info(aq)?.jointree;
        let qn = h.pg(PT_OP_NODE_GET, jt, 0, 0, PT_NG_FROM)?[1];
        let cl = h.pg(PT_OP_EXPR, qn, 0, 0, PT_EX_CONJUNCTS)?[0];
        arm_quals.push(h.list_collect(cl)?);
    }
    let mut common_quals = 0u64;
    let q0_copy = arm_quals[0].clone();
    for &qual in &q0_copy {
        let mut shared = true;
        for aq in &arm_quals[1..] {
            let mut has = false;
            for &x in aq {
                if h.equal(x, qual)? {
                    has = true;
                    break;
                }
            }
            if !has {
                shared = false;
                break;
            }
        }
        if !shared {
            continue;
        }
        common_quals = h.lappend(common_quals, qual)?;
        for aq in &mut arm_quals {
            if let Some(pos) = {
                let mut found = None;
                for (idx, &x) in aq.iter().enumerate() {
                    if h.equal(x, qual)? {
                        found = Some(idx);
                        break;
                    }
                }
                found
            } {
                aq.remove(pos);
            }
        }
    }
    let mut key_var = 0u64;
    let mut key_type = 0u64;
    let mut key_typmod = -1i32;
    let mut key_coll = 0u64;
    let mut eq_op = 0u64;
    let mut array_type = 0u64;
    let mut key_consts = Vec::with_capacity(arms.len());
    for aq in &arm_quals {
        if aq.len() != 1 || h.tag(aq[0])? != PT_TAG_OP {
            return Ok(0);
        }
        let op = h.op_info(aq[0])?;
        if h.list_len(op.args)? != 2
            || h.pg(PT_OP_EXPR, op.inputcollid, 0, 0, PT_EX_COLL_DET)?[0] == 0
            || h.pg(PT_OP_EXPR, op.opno, 0, 0, PT_EX_OP_PROPS)?[0] == 0
        {
            return Ok(0);
        }
        let mut lhs = h.list_nth(op.args, 0)?;
        let mut rhs = h.list_nth(op.args, 1)?;
        let mut opno = op.opno;
        if h.tag(lhs)? == PT_TAG_CONST && h.tag(rhs)? == PT_TAG_VAR {
            core::mem::swap(&mut lhs, &mut rhs);
            opno = h.pg(PT_OP_EXPR, opno, 0, 0, PT_EX_OP_META)?[1];
            if opno == PT_OID_INVALID {
                return Ok(0);
            }
        }
        if h.tag(lhs)? != PT_TAG_VAR || h.tag(rhs)? != PT_TAG_CONST {
            return Ok(0);
        }
        let vi = h.var_info(lhs)?;
        let ci = h.const_info(rhs)?;
        if vi.varlevelsup != 0
            || vi.varno != 1
            || vi.varattno <= 0
            || h.pg(PT_OP_EXPR, vi.varcollid, 0, 0, PT_EX_COLL_DET)?[0] == 0
            || ci.consttype != vi.vartype
            || op.inputcollid != vi.varcollid
        {
            return Ok(0);
        }
        if key_var == 0 {
            let tc = h.pg(PT_OP_EXPR, vi.vartype, 0, 0, PT_EX_TYPECACHE)?;
            let arr = h.pg(PT_OP_EXPR, vi.vartype, 0, 0, PT_EX_FUNC_PROPS)?[3];
            if tc[0] == PT_OID_INVALID
                || tc[1] == PT_OID_INVALID
                || arr == PT_OID_INVALID
                || opno != tc[0]
            {
                return Ok(0);
            }
            key_var = lhs;
            key_type = vi.vartype;
            key_typmod = h.pg(PT_OP_NODE_GET, lhs, 0, 0, PT_NG_VAR2)?[0] as i64 as i32;
            key_coll = vi.varcollid;
            eq_op = tc[0];
            array_type = arr;
        } else if !h.equal(lhs, key_var)? || opno != eq_op {
            return Ok(0);
        }
        key_consts.push(rhs);
    }
    if key_var == 0 {
        return Ok(0);
    }
    let so1 = h.pg(PT_OP_NODE_GET, setop, 0, 0, PT_NG_SETOP)?;
    let so2 = h.pg(PT_OP_NODE_GET, setop, 0, 0, PT_NG_SETOP2)?;
    let ncols = h.list_len(so1[3])?;
    if ncols == 0 {
        return Ok(0);
    }
    let mut arm_tles: Vec<Vec<u64>> = Vec::with_capacity(arms.len());
    for &aq in &arms {
        let tles = h.list_collect(h.query_info(aq)?.target_list)?;
        if tles.len() != ncols {
            return Ok(0);
        }
        for &te in &tles {
            if h.tle_info(te)?.resjunk {
                return Ok(0);
            }
        }
        arm_tles.push(tles);
    }
    let mut col_is_const = vec![false; ncols];
    let mut inner_aggs = Vec::new();
    let mut has_agg = false;
    for c in 0..ncols {
        let wt = h.list_nth_oid(so1[3], c)?;
        let wm = h.list_nth_int(so2[0], c)?;
        let wc = h.list_nth_oid(so2[1], c)?;
        let e0 = h.tle_info(arm_tles[0][c])?.expr;
        if !expr_matches_col(h, e0, wt, wm, wc)? {
            return Ok(0);
        }
        let mut all_const = true;
        let mut all_equal = true;
        for (i, tles) in arm_tles.iter().enumerate() {
            let ei = h.tle_info(tles[c])?.expr;
            if !expr_matches_col(h, ei, wt, wm, wc)? {
                return Ok(0);
            }
            all_const &= h.tag(ei)? == PT_TAG_CONST;
            if i > 0 {
                all_equal &= h.equal(ei, e0)?;
            }
        }
        if all_const {
            col_is_const[c] = true;
            continue;
        }
        if all_equal {
            let mut ok = true;
            let mut found = false;
            collect_supported_aggs(h, e0, &mut inner_aggs, &mut found, &mut ok)?;
            if ok && found {
                has_agg = true;
                continue;
            }
        }
        return Ok(0);
    }
    if !has_agg {
        return Ok(0);
    }
    let key_filter = h.ext(
        UB_EXT_BUILD_KEY_FILTER,
        key_var,
        (key_type & 0xFFFF_FFFF) | ((eq_op & 0xFFFF_FFFF) << 32),
        (key_coll & 0xFFFF_FFFF) | ((array_type & 0xFFFF_FFFF) << 32),
        0,
        &key_consts,
        &[],
    )?[0];
    let mut inner_aggs_l = 0u64;
    for &a in &inner_aggs {
        inner_aggs_l = h.lappend(inner_aggs_l, a)?;
    }
    let col_flags: Vec<i32> = col_is_const.iter().map(|&b| i32::from(b)).collect();
    let mut meta = Vec::with_capacity(arms.len() + 7);
    meta.push(arms[0]);
    meta.push(key_var);
    meta.push(key_filter);
    meta.push(common_quals);
    meta.push(inner_aggs_l);
    meta.push((key_type & 0xFFFF_FFFF) | ((eq_op & 0xFFFF_FFFF) << 32));
    meta.push((key_coll & 0xFFFF_FFFF) | ((u64::from(key_typmod as u32)) << 32));
    meta.extend_from_slice(&key_consts);
    let built = h.ext(
        UB_EXT_BUILD_VALUES_AND_JOIN,
        q,
        setop,
        arms.len() as u64,
        ncols as i32,
        &meta,
        &col_flags,
    )?;
    if built[0] == 0 {
        return Ok(0);
    }
    let (rte_val, rte_sub, rte_join, join_expr) = (built[0], built[1], built[2], built[3]);
    let mut val_att = vec![0i32; ncols];
    let mut vc = 1i32;
    for c in 0..ncols {
        if col_is_const[c] {
            vc += 1;
            val_att[c] = vc;
        }
    }
    let nulled_bms = h.pg(PT_OP_EXPR, 3, 0, 7, PT_EX_BMS)?[0];
    let mut outputs = 0u64;
    for orig_tle in h.list_collect(qi.target_list)? {
        let te = h.copy_obj(orig_tle)?;
        let ti = h.tle_info(te)?;
        let col = ti.resno - 1;
        if ti.resjunk || col < 0 || (col as usize) >= ncols {
            return Ok(0);
        }
        let c = col as usize;
        let new_expr = if col_is_const[c] {
            let wt = h.list_nth_oid(so1[3], c)?;
            let wm = h.list_nth_int(so2[0], c)?;
            let wc = h.list_nth_oid(so2[1], c)?;
            h.pg(
                PT_OP_BUILD,
                1u64 | ((val_att[c] as u64) << 32),
                wt | (u64::from(wm as u32) << 32),
                wc,
                PT_BLD_VAR,
            )?[0]
        } else {
            let src = h.copy_obj(h.tle_info(arm_tles[0][c])?.expr)?;
            rewrite_outer_agg_expr(h, src, &inner_aggs, nulled_bms)?
        };
        let _ = h.pg(PT_OP_SET, te, new_expr, 0, PT_SET_TLE_EXPR)?;
        outputs = h.lappend(outputs, te)?;
    }
    let _ = h.pg(PT_OP_SET, q, 0, 0, PT_SET_Q_SETOP)?;
    let new_rt = h.list_make3(rte_val, rte_sub, rte_join)?;
    let _ = h.pg(PT_OP_SET, q, new_rt, 0, PT_SET_Q_RTABLE)?;
    let fl1 = h.list_make1(join_expr)?;
    let _ = h.pg(PT_OP_SET, q, fl1, 0, PT_SET_Q_FROMLIST)?;
    let _ = h.pg(PT_OP_SET, q, 0, 0, PT_SET_Q_QUALS)?;
    let _ = h.pg(PT_OP_SET, q, outputs, 0, PT_SET_Q_TLIST)?;
    Ok(arms.len())
}

fn walk_union_buckets<H: PlanTailHost>(
    h: &H,
    n: u64,
    changed: &mut bool,
    max_arms: &mut usize,
) -> Result<(), H::Error> {
    if n == 0 {
        return Ok(());
    }
    h.check_interrupts()?;
    if h.tag(n)? == PT_TAG_QUERY {
        let qi = h.query_info(n)?;
        if (qi.flags & PT_QF_SELECT) != 0 && (qi.flags & (PT_QF_HAS_ROWMARKS | PT_QF_HAS_RLS)) == 0
        {
            let na = rewrite_union_buckets(h, n)?;
            if na > 0 {
                *changed = true;
                *max_arms = (*max_arms).max(na);
                return Ok(());
            }
        }
        for cte in h.list_collect(h.query_part(n, 3)?[0])? {
            let cq = h.pg(PT_OP_NODE_GET, cte, 0, 0, PT_NG_CTE)?[1];
            walk_union_buckets(h, cq, changed, max_arms)?;
        }
        for rte in h.list_collect(qi.rtable)? {
            let ri = h.rte_info(rte)?;
            if ri.kind() == PT_RK_SUBQUERY && !ri.flag(PT_RF_SEC_BARRIER) {
                let sq = h.rte_part(rte, 1)?[0];
                walk_union_buckets(h, sq, changed, max_arms)?;
            }
        }
        return Ok(());
    }
    for k in h.walk_children(n, 0, 1)? {
        walk_union_buckets(h, k, changed, max_arms)?;
    }
    Ok(())
}

/// Entrypoint for `sift_agg_union_buckets_rewrite`.
pub fn run_union_buckets_rewrite<H: PlanTailHost>(
    h: &H,
    q: u64,
) -> Result<(bool, usize), H::Error> {
    if q == 0 {
        return Ok((false, 0));
    }
    let qi = h.query_info(q)?;
    if (qi.flags & PT_QF_SELECT) == 0 || (qi.flags & (PT_QF_HAS_ROWMARKS | PT_QF_HAS_RLS)) != 0 {
        return Ok((false, 0));
    }
    let mut changed = false;
    let mut max_arms = 0usize;
    walk_union_buckets(h, q, &mut changed, &mut max_arms)?;
    Ok((changed, max_arms))
}
