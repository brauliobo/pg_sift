//! Safe-Rust adaptive key-cardinality routing engine for `src/agg/plan/adaptive_keys.c`.

use super::host::*;

/// Extension ops in `adaptive_keys.c`.
pub const AK_EXT_PLAN_NODE_INFO: u32 = 1;
pub const AK_EXT_STMT_INFO: u32 = 2;
pub const AK_EXT_CTE_SP_MATCH: u32 = 3;
pub const AK_EXT_RUNS_AGG: u32 = 4;
pub const AK_EXT_PLAN_FORCED_AGG: u32 = 5;
pub const AK_EXT_BUILD_ADAPTIVE: u32 = 6;
pub const AK_EXT_PLAN_ROUTED: u32 = 7;

const ADAPTIVE_MAX_THRESHOLD: f64 = 4096.0;

/// Pure-Rust adaptive threshold calculation.
/// Returns `Some(threshold)` when adaptive routing is worthwhile, else `None`.
#[inline]
pub fn compute_adaptive_threshold(
    plain_total_cost: f64,
    cte_cost: f64,
    est_keys: f64,
    per_key_cost: f64,
    scan_work: f64,
) -> Option<i64> {
    if per_key_cost <= 0.0 {
        return None;
    }
    let fixed_plain = (plain_total_cost - cte_cost - est_keys * per_key_cost).max(0.0);
    if scan_work <= fixed_plain {
        return None;
    }
    let raw_k = (scan_work - fixed_plain) / per_key_cost;
    if raw_k > ADAPTIVE_MAX_THRESHOLD {
        return None;
    }
    Some(if raw_k < 1.0 { 1 } else { raw_k.ceil() as i64 })
}

/// Pure-Rust forced-agg `scan_work` rescaling calculation.
#[inline]
pub fn compute_forced_scan_work(
    forced_root_cost: f64,
    agg_node_cost: f64,
    rew_cte_cost: f64,
    cte_inside_agg: bool,
) -> f64 {
    if cte_inside_agg {
        (agg_node_cost - rew_cte_cost).max(0.0) * 1e6 + (forced_root_cost - agg_node_cost).max(0.0)
    } else {
        agg_node_cost * 1e6 + (forced_root_cost - agg_node_cost - rew_cte_cost).max(0.0)
    }
}

fn plan_children<H: PlanTailHost>(h: &H, p: u64) -> Result<(u64, Vec<u64>), H::Error> {
    let info = h.ext(AK_EXT_PLAN_NODE_INFO, p, 0, 0, 0, &[], &[])?;
    let mut kids = Vec::new();
    if info[1] != 0 {
        kids.push(info[1]);
    }
    if info[2] != 0 {
        kids.push(info[2]);
    }
    let extra = info[3];
    if extra != 0 {
        let tag = h.tag(p)?;
        if tag == PT_TAG_SUBQUERY_SCAN {
            kids.push(extra);
        } else {
            kids.extend(h.list_collect(extra)?);
        }
    }
    Ok((info[0], kids))
}

fn find_cte_subplan_in<H: PlanTailHost>(
    h: &H,
    stmt: u64,
    root: u64,
    ctename: u64,
) -> Result<Option<(u64, i32)>, H::Error> {
    if root == 0 {
        return Ok(None);
    }
    h.check_interrupts()?;
    let m = h.ext(AK_EXT_CTE_SP_MATCH, stmt, root, ctename, 0, &[], &[])?;
    if m[0] != 0 {
        return Ok(Some((m[0], m[1] as i32)));
    }
    let (_, kids) = plan_children(h, root)?;
    for k in kids {
        if let Some(found) = find_cte_subplan_in(h, stmt, k, ctename)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

fn find_agg_scan_node<H: PlanTailHost>(h: &H, p: u64) -> Result<u64, H::Error> {
    if p == 0 {
        return Ok(0);
    }
    h.check_interrupts()?;
    let (flags, kids) = plan_children(h, p)?;
    for k in kids {
        let hit = find_agg_scan_node(h, k)?;
        if hit != 0 {
            return Ok(hit);
        }
    }
    if (flags & 1) != 0 {
        return Ok(p);
    }
    Ok(0)
}

fn plan_reads_cte<H: PlanTailHost>(h: &H, p: u64, cte_plan_id: i32) -> Result<bool, H::Error> {
    if p == 0 {
        return Ok(false);
    }
    h.check_interrupts()?;
    match h.tag(p)? {
        PT_TAG_CTESCAN => {
            let id = h.ext(AK_EXT_PLAN_NODE_INFO, p, 0, 0, 1, &[], &[])?[0] as i32;
            Ok(id == cte_plan_id)
        }
        PT_TAG_SUBQUERY_SCAN => {
            let sub = h.ext(AK_EXT_PLAN_NODE_INFO, p, 0, 0, 0, &[], &[])?[3];
            plan_reads_cte(h, sub, cte_plan_id)
        }
        PT_TAG_RESULT | PT_TAG_SORT | PT_TAG_UNIQUE | PT_TAG_AGG | PT_TAG_HASH
        | PT_TAG_MATERIAL | PT_TAG_LIMIT | PT_TAG_MEMOIZE => {
            let lt = h.ext(AK_EXT_PLAN_NODE_INFO, p, 0, 0, 0, &[], &[])?[1];
            plan_reads_cte(h, lt, cte_plan_id)
        }
        _ => Ok(false),
    }
}

fn sum_cte_probe_work<H: PlanTailHost>(
    h: &H,
    p: u64,
    cte_plan_id: i32,
    arms: &mut i32,
    per_key_cost: &mut f64,
) -> Result<(), H::Error> {
    if p == 0 {
        return Ok(());
    }
    h.check_interrupts()?;
    let (flags, kids) = plan_children(h, p)?;
    if h.tag(p)? == PT_TAG_NESTLOOP {
        let info = h.ext(AK_EXT_PLAN_NODE_INFO, p, 0, 0, 0, &[], &[])?;
        let (outer, inner) = (info[1], info[2]);
        if outer != 0
            && inner != 0
            && plan_reads_cte(h, outer, cte_plan_id)?
            && !matches!(h.tag(inner)?, PT_TAG_MATERIAL | PT_TAG_MEMOIZE)
            && (flags & 2) != 0
        {
            let icost_bits = h.ext(AK_EXT_PLAN_NODE_INFO, inner, 0, 0, 2, &[], &[])?[0];
            *arms += 1;
            *per_key_cost += f64::from_bits(icost_bits);
        }
    }
    for k in kids {
        sum_cte_probe_work(h, k, cte_plan_id, arms, per_key_cost)?;
    }
    Ok(())
}

fn cte_outputs_match<H: PlanTailHost>(h: &H, a: u64, b: u64) -> Result<bool, H::Error> {
    let ca = h.pg(PT_OP_NODE_GET, a, 0, 0, PT_NG_CTE)?;
    let cb = h.pg(PT_OP_NODE_GET, b, 0, 0, PT_NG_CTE)?;
    if (ca[2] >> 8) != 0
        || (cb[2] >> 8) != 0
        || h.pg(PT_OP_EXPR, ca[0], cb[0], 0, PT_EX_STR_EQ)?[0] == 0
        || h.tag(ca[1])? != PT_TAG_QUERY
        || h.tag(cb[1])? != PT_TAG_QUERY
    {
        return Ok(false);
    }
    let qa = h.query_info(ca[1])?;
    let qb = h.query_info(cb[1])?;
    if (qa.flags & PT_QF_SELECT) == 0
        || (qb.flags & PT_QF_SELECT) == 0
        || (qa.flags & PT_QF_HAS_ROWMARKS) != 0
        || (qb.flags & PT_QF_HAS_ROWMARKS) != 0
        || h.is_volatile(ca[1])?
    {
        return Ok(false);
    }
    let mut ta = Vec::new();
    for te in h.list_collect(qa.target_list)? {
        let ti = h.tle_info(te)?;
        if !ti.resjunk {
            ta.push(h.expr_type_info(ti.expr)?.0);
        }
    }
    let mut tb = Vec::new();
    for te in h.list_collect(qb.target_list)? {
        let ti = h.tle_info(te)?;
        if !ti.resjunk {
            tb.push(h.expr_type_info(ti.expr)?.0);
        }
    }
    Ok(ta == tb)
}

fn clauses_non_junk<H: PlanTailHost>(h: &H, tlist: u64, clauses: u64) -> Result<bool, H::Error> {
    if clauses == 0 {
        return Ok(true);
    }
    let tles = h.list_collect(tlist)?;
    let mut refs = Vec::new();
    for te in tles {
        let ti = h.tle_info(te)?;
        if !ti.resjunk {
            refs.push(ti.ressortgroupref);
        }
    }
    for sgc in h.list_collect(clauses)? {
        let r = h.pg(PT_OP_NODE_GET, sgc, 0, 0, PT_NG_SGC)?[0] as u32;
        if !refs.contains(&r) {
            return Ok(false);
        }
    }
    Ok(true)
}

struct ProbeCteCand {
    cte_idx: i32,
    ctename: u64,
    cte_cost: f64,
    est_keys: f64,
    per_key_cost: f64,
    probe_arms: i32,
}

fn find_probe_cte_candidate<H: PlanTailHost>(
    h: &H,
    plain_q: u64,
    alt_q: u64,
    plain_stmt: u64,
    plain_root: u64,
) -> Result<Option<ProbeCteCand>, H::Error> {
    if plain_q == 0 || alt_q == 0 || plain_stmt == 0 {
        return Ok(None);
    }
    let pq = h.query_info(plain_q)?;
    let aq = h.query_info(alt_q)?;
    let need = PT_QF_SELECT | PT_QF_HAS_CTES;
    let forbid = PT_QF_HAS_SETOP
        | PT_QF_HAS_ROWMARKS
        | PT_QF_HAS_MOD_CTE
        | PT_QF_HAS_RLS
        | PT_QF_HAS_WINFUNCS
        | PT_QF_HAS_SRFS;
    if (pq.flags & need) != need
        || (aq.flags & need) != need
        || (pq.flags & forbid) != 0
        || (aq.flags & PT_QF_HAS_SETOP) != 0
        || pq.target_list == 0
    {
        return Ok(None);
    }
    let qp2 = h.query_part(plain_q, 2)?;
    if !clauses_non_junk(h, pq.target_list, qp2[1])?
        || !clauses_non_junk(h, pq.target_list, qp2[0])?
        || h.is_volatile(qp2[2])?
        || h.is_volatile(qp2[3])?
    {
        return Ok(None);
    }
    let mut has_agg = (pq.flags & (PT_QF_HAS_AGGS | PT_QF_HAS_GROUP | PT_QF_HAS_GSETS)) != 0;
    for rte in h.list_collect(pq.rtable)? {
        let ri = h.rte_info(rte)?;
        if ri.kind() == PT_RK_FUNCTION && ri.flag(PT_RF_LATERAL) {
            return Ok(None);
        }
        if !has_agg && ri.kind() == PT_RK_SUBQUERY {
            let sq = h.rte_part(rte, 1)?[0];
            if sq != 0
                && (h.query_info(sq)?.flags & (PT_QF_HAS_AGGS | PT_QF_HAS_GROUP | PT_QF_HAS_GSETS))
                    != 0
            {
                has_agg = true;
            }
        }
    }
    if !has_agg {
        return Ok(None);
    }
    let p_ctes = h.list_collect(h.query_part(plain_q, 3)?[0])?;
    let a_ctes = h.list_collect(h.query_part(alt_q, 3)?[0])?;
    let mut best: Option<ProbeCteCand> = None;
    for (idx, (&pcte, &acte)) in p_ctes.iter().zip(a_ctes.iter()).enumerate() {
        if !cte_outputs_match(h, pcte, acte)? {
            break;
        }
        let pci = h.pg(PT_OP_NODE_GET, pcte, 0, 0, PT_NG_CTE)?;
        let aci = h.pg(PT_OP_NODE_GET, acte, 0, 0, PT_NG_CTE)?;
        let pmat = pci[2] & 0xFF;
        let amat = aci[2] & 0xFF;
        let pref = pci[3] as i32;
        if amat != PT_CTE_MAT_NEVER
            && (pmat == PT_CTE_MAT_ALWAYS || (pmat == PT_CTE_MAT_DEFAULT && pref >= 2))
            && let Some((plan, pid)) = find_cte_subplan_in(h, plain_stmt, plain_root, pci[0])?
        {
            let mut arms = 0i32;
            let mut pkc = 0.0f64;
            sum_cte_probe_work(h, plain_root, pid, &mut arms, &mut pkc)?;
            let best_arms = best.as_ref().map_or(0, |b| b.probe_arms);
            if arms >= 2 && pkc > 0.0 && arms > best_arms {
                let cinfo = h.ext(AK_EXT_PLAN_NODE_INFO, plan, 0, 0, 2, &[], &[])?;
                best = Some(ProbeCteCand {
                    cte_idx: idx as i32,
                    ctename: pci[0],
                    cte_cost: f64::from_bits(cinfo[0]),
                    est_keys: f64::from_bits(cinfo[1]).max(1.0),
                    per_key_cost: pkc,
                    probe_arms: arms,
                });
            }
        }
    }
    Ok(best)
}

fn routed_arms_valid<H: PlanTailHost>(h: &H, routed_root: u64) -> Result<bool, H::Error> {
    let mut p = routed_root;
    for _ in 0..64 {
        if p == 0 {
            break;
        }
        let t = h.tag(p)?;
        if t == PT_TAG_APPEND || t == PT_TAG_MERGE_APPEND {
            break;
        }
        let info = h.ext(AK_EXT_PLAN_NODE_INFO, p, 0, 0, 0, &[], &[])?;
        if t == PT_TAG_CUSTOM_SCAN {
            if h.list_len(info[3])? != 1 {
                return Ok(false);
            }
            p = h.list_nth(info[3], 0)?;
        } else if t == PT_TAG_SUBQUERY_SCAN {
            p = info[3];
        } else {
            p = info[1];
        }
    }
    if p == 0 {
        return Ok(false);
    }
    let t = h.tag(p)?;
    if t != PT_TAG_APPEND && t != PT_TAG_MERGE_APPEND {
        return Ok(false);
    }
    let arms = h.ext(AK_EXT_PLAN_NODE_INFO, p, 0, 0, 0, &[], &[])?[3];
    if h.list_len(arms)? != 2 {
        return Ok(false);
    }
    let a0 = h.list_nth(arms, 0)?;
    let a1 = h.list_nth(arms, 1)?;
    Ok(find_agg_scan_node(h, a0)? == 0 && find_agg_scan_node(h, a1)? != 0)
}

/// Entrypoint for `sift_agg_try_adaptive_key_plan`.
pub fn run_try_adaptive_key_plan<H: PlanTailHost>(
    h: &H,
    parse: u64,
    alt_snap: u64,
    plain: u64,
    rewritten: u64,
) -> Result<u64, H::Error> {
    if alt_snap == 0 {
        return Ok(0);
    }
    let plain_root = h.ext(AK_EXT_STMT_INFO, plain, 0, 0, 0, &[], &[])?[0];
    let Some(cand) = find_probe_cte_candidate(h, parse, alt_snap, plain, plain_root)? else {
        return Ok(0);
    };
    let mut need_force = false;
    let scan_work = if h.ext(AK_EXT_RUNS_AGG, rewritten, 0, 0, 0, &[], &[])?[0] != 0 {
        let rew_root = h.ext(AK_EXT_STMT_INFO, rewritten, 0, 0, 0, &[], &[])?[0];
        let Some((rew_cte, _)) = find_cte_subplan_in(h, rewritten, rew_root, cand.ctename)? else {
            return Ok(0);
        };
        let rcost = f64::from_bits(h.ext(AK_EXT_PLAN_NODE_INFO, rew_root, 0, 0, 2, &[], &[])?[0]);
        let ccost = f64::from_bits(h.ext(AK_EXT_PLAN_NODE_INFO, rew_cte, 0, 0, 2, &[], &[])?[0]);
        (rcost - ccost).max(0.0)
    } else {
        let forced = h.ext(AK_EXT_PLAN_FORCED_AGG, alt_snap, plain, 0, 0, &[], &[])?[0];
        if forced == 0 || h.ext(AK_EXT_RUNS_AGG, forced, 0, 0, 0, &[], &[])?[0] == 0 {
            return Ok(0);
        }
        let froot = h.ext(AK_EXT_STMT_INFO, forced, 0, 0, 0, &[], &[])?[0];
        let Some((rew_cte, _)) = find_cte_subplan_in(h, forced, froot, cand.ctename)? else {
            return Ok(0);
        };
        let agg_node = find_agg_scan_node(h, froot)?;
        if agg_node == 0 {
            return Ok(0);
        }
        let fcost = f64::from_bits(h.ext(AK_EXT_PLAN_NODE_INFO, froot, 0, 0, 2, &[], &[])?[0]);
        let acost = f64::from_bits(h.ext(AK_EXT_PLAN_NODE_INFO, agg_node, 0, 0, 2, &[], &[])?[0]);
        let ccost = f64::from_bits(h.ext(AK_EXT_PLAN_NODE_INFO, rew_cte, 0, 0, 2, &[], &[])?[0]);
        let inside = find_cte_subplan_in(h, forced, agg_node, cand.ctename)?.is_some();
        need_force = true;
        compute_forced_scan_work(fcost, acost, ccost, inside)
    };
    let plain_cost =
        f64::from_bits(h.ext(AK_EXT_PLAN_NODE_INFO, plain_root, 0, 0, 2, &[], &[])?[0]);
    let Some(threshold) = compute_adaptive_threshold(
        plain_cost,
        cand.cte_cost,
        cand.est_keys,
        cand.per_key_cost,
        scan_work,
    ) else {
        return Ok(0);
    };
    let adaptive = h.ext(
        AK_EXT_BUILD_ADAPTIVE,
        parse,
        alt_snap,
        threshold as u64,
        cand.cte_idx,
        &[],
        &[],
    )?[0];
    if adaptive == 0 {
        return Ok(0);
    }
    let routed = h.ext(
        AK_EXT_PLAN_ROUTED,
        adaptive,
        u64::from(need_force),
        0,
        0,
        &[],
        &[],
    )?[0];
    if routed == 0 || h.ext(AK_EXT_RUNS_AGG, routed, 0, 0, 0, &[], &[])?[0] == 0 {
        return Ok(0);
    }
    let rroot = h.ext(AK_EXT_STMT_INFO, routed, 0, 0, 0, &[], &[])?[0];
    if routed_arms_valid(h, rroot)? {
        Ok(routed)
    } else {
        Ok(0)
    }
}
