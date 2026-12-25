//! Safe-Rust placeholder resolution engine for `src/agg/plan/placeholder.c`.

use super::host::*;
use crate::plan_tail::key_push::BMS_SINGLETON;

/// Extension ops in `placeholder.c`.
pub const PH_EXT_OP: u32 = 1;

pub const PH_OP_OUTER_NULLING: i32 = 1;
pub const PH_OP_IS_EXPR: i32 = 2;
pub const PH_OP_JOIN_INFO_LIST: i32 = 3;
pub const PH_OP_RT_KIND: i32 = 4;
pub const PH_OP_EVAL_AT: i32 = 5;
pub const PH_OP_PLAN_META: i32 = 6;
pub const PH_OP_ADD_NULLING: i32 = 7;
pub const PH_OP_FACT_PRESENT: i32 = 8;
pub const PH_OP_ELEM_PRESENT_VAR: i32 = 9;
pub const PH_OP_BELOW_JOIN: i32 = 10;

fn bms_empty<H: PlanTailHost>(h: &H, b: u64) -> Result<bool, H::Error> {
    Ok(h.pg(PT_OP_EXPR, b, 0, 0, PT_EX_BMS)?[0] != 0)
}

fn bms_singleton<H: PlanTailHost>(h: &H, b: u64) -> Result<Option<u32>, H::Error> {
    if h.pg(PT_OP_EXPR, b, 0, 1, PT_EX_BMS)?[0] == BMS_SINGLETON {
        Ok(Some(h.pg(PT_OP_EXPR, b, 0, 2, PT_EX_BMS)?[0] as u32))
    } else {
        Ok(None)
    }
}

fn elem_left_join<H: PlanTailHost>(h: &H, root: u64, oj: u32) -> Result<bool, H::Error> {
    let list = h.ext(PH_EXT_OP, root, 0, 0, PH_OP_JOIN_INFO_LIST, &[], &[])?[0];
    for sj in h.list_collect(list)? {
        let si = h.pg(PT_OP_NODE_GET, sj, 0, 0, PT_NG_SJINFO)?;
        if (si[0] & 0xFFFF_FFFF) as u32 == oj && (si[0] >> 32) == PT_JOIN_LEFT {
            let mut r = -1i64;
            loop {
                r = h.pg(PT_OP_EXPR, si[2], r as u64, 6, PT_EX_BMS)?[0] as i64;
                if r < 0 {
                    break;
                }
                if h.ext(PH_EXT_OP, root, r as u64, 0, PH_OP_RT_KIND, &[], &[])?[0]
                    == PT_RK_FUNCTION
                {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn fact_left_join<H: PlanTailHost>(h: &H, root: u64, oj: u32, rels: u64) -> Result<bool, H::Error> {
    if bms_singleton(h, rels)?.is_none() {
        return Ok(false);
    }
    let list = h.ext(PH_EXT_OP, root, 0, 0, PH_OP_JOIN_INFO_LIST, &[], &[])?[0];
    for sj in h.list_collect(list)? {
        let si = h.pg(PT_OP_NODE_GET, sj, 0, 0, PT_NG_SJINFO)?;
        if (si[0] & 0xFFFF_FFFF) as u32 == oj {
            let jtype = si[0] >> 32;
            let eq_r = h.pg(PT_OP_EXPR, si[2], rels, 4, PT_EX_BMS)?[0] != 0;
            let eq_l =
                jtype == PT_JOIN_FULL && h.pg(PT_OP_EXPR, si[1], rels, 4, PT_EX_BMS)?[0] != 0;
            return Ok((eq_r || eq_l) && (jtype == PT_JOIN_LEFT || jtype == PT_JOIN_FULL));
        }
    }
    Ok(false)
}

fn input_nulled_by<H: PlanTailHost>(h: &H, root: u64, phv: u64, oj: u64) -> Result<bool, H::Error> {
    let Some(oj_id) = bms_singleton(h, oj)? else {
        return Ok(false);
    };
    let pi = h.pg(PT_OP_NODE_GET, phv, 0, 0, PT_NG_PHV)?;
    if pi[3] != 0
        || h.is_volatile(pi[0])?
        || h.pg(PT_OP_EXPR, pi[0], 0, 0, PT_EX_MISC_CONTAINS)?[1] != 0
    {
        return Ok(false);
    }
    let list = h.ext(PH_EXT_OP, root, 0, 0, PH_OP_JOIN_INFO_LIST, &[], &[])?[0];
    for sj in h.list_collect(list)? {
        let si = h.pg(PT_OP_NODE_GET, sj, 0, 0, PT_NG_SJINFO)?;
        if (si[0] & 0xFFFF_FFFF) as u32 == oj_id {
            if (si[0] >> 32) != PT_JOIN_LEFT {
                return Ok(false);
            }
            let vars = h.pg(PT_OP_EXPR, root, pi[0], u64::MAX, PT_EX_PULL_VARNOS)?[0];
            return Ok(h.pg(PT_OP_EXPR, vars, si[2], 5, PT_EX_BMS)?[0] != 0);
        }
    }
    Ok(false)
}

fn one_rel_placeholder<H: PlanTailHost>(h: &H, root: u64, phv: u64) -> Result<bool, H::Error> {
    let pi = h.pg(PT_OP_NODE_GET, phv, 0, 0, PT_NG_PHV)?;
    if pi[3] != 0 || h.is_volatile(pi[0])? {
        return Ok(false);
    }
    let eval_at = h.ext(PH_EXT_OP, root, phv, 0, PH_OP_EVAL_AT, &[], &[])?[0];
    Ok(bms_singleton(h, eval_at)?.is_some())
}

/// Entrypoint for `sift_agg_nulled_placeholder`.
pub fn run_nulled_placeholder<H: PlanTailHost>(h: &H, n: u64, root: u64) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(false);
    }
    if h.tag(n)? == PT_TAG_PHV {
        let oj = h.ext(PH_EXT_OP, root, n, 0, PH_OP_OUTER_NULLING, &[], &[])?[0];
        if !bms_empty(h, oj)? && h.ext(PH_EXT_OP, root, n, 0, PH_OP_IS_EXPR, &[], &[])?[0] == 0 {
            let pi = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_PHV)?;
            let single_ok = if let Some(oid) = bms_singleton(h, oj)? {
                elem_left_join(h, root, oid)? || fact_left_join(h, root, oid, pi[1])?
            } else {
                false
            };
            if !single_ok && !input_nulled_by(h, root, n, oj)? && !one_rel_placeholder(h, root, n)?
            {
                return Ok(true);
            }
        }
    }
    for k in h.walk_children(n, 0, 0)? {
        if run_nulled_placeholder(h, k, root)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Entrypoint for `sift_agg_placeholder_unwrap`.
pub fn run_placeholder_unwrap<H: PlanTailHost>(
    h: &H,
    root: u64,
    mut n: u64,
) -> Result<u64, H::Error> {
    while n != 0 && h.tag(n)? == PT_TAG_PHV {
        let oj = h.ext(PH_EXT_OP, root, n, 0, PH_OP_OUTER_NULLING, &[], &[])?[0];
        if !bms_empty(h, oj)? && !input_nulled_by(h, root, n, oj)? {
            break;
        }
        n = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_PHV)?[0];
    }
    Ok(n)
}

fn join_nulls<H: PlanTailHost>(h: &H, sj: u64, rel: u32) -> Result<bool, H::Error> {
    let si = h.pg(PT_OP_NODE_GET, sj, 0, 0, PT_NG_SJINFO)?;
    if h.pg(PT_OP_EXPR, si[2], rel as u64, 3, PT_EX_BMS)?[0] != 0 {
        return Ok(true);
    }
    Ok((si[0] >> 32) == PT_JOIN_FULL && h.pg(PT_OP_EXPR, si[1], rel as u64, 3, PT_EX_BMS)?[0] != 0)
}

struct PhContents {
    root: u64,
    relid: u32,
    rel_relids: u64,
    scan_relids: u64,
    elem_oj: u32,
    has_preserved_dim: bool,
    ok: bool,
    key: bool,
    unmatched: bool,
    outer: bool,
}

fn kept_dims_join<H: PlanTailHost>(
    h: &H,
    c: &PhContents,
    phv: u64,
    oj: u64,
) -> Result<bool, H::Error> {
    if !c.has_preserved_dim || !input_nulled_by(h, c.root, phv, oj)? {
        return Ok(false);
    }
    let Some(oid) = bms_singleton(h, oj)? else {
        return Ok(false);
    };
    let list = h.ext(PH_EXT_OP, c.root, 0, 0, PH_OP_JOIN_INFO_LIST, &[], &[])?[0];
    for sj in h.list_collect(list)? {
        let si = h.pg(PT_OP_NODE_GET, sj, 0, 0, PT_NG_SJINFO)?;
        if (si[0] & 0xFFFF_FFFF) as u32 == oid && join_nulls(h, sj, c.relid)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn scan_side<H: PlanTailHost>(h: &H, c: &PhContents, phv: u64) -> Result<bool, H::Error> {
    let phexpr = h.pg(PT_OP_NODE_GET, phv, 0, 0, PT_NG_PHV)?[0];
    let vars = h.pg(PT_OP_EXPR, c.root, phexpr, u64::MAX, PT_EX_PULL_VARNOS)?[0];
    Ok(h.pg(PT_OP_EXPR, vars, c.scan_relids, 5, PT_EX_BMS)?[0] != 0)
}

fn fact_nulled<H: PlanTailHost>(h: &H, c: &PhContents, phv: u64) -> Result<bool, H::Error> {
    let oj = h.ext(PH_EXT_OP, c.root, phv, 0, PH_OP_OUTER_NULLING, &[], &[])?[0];
    let Some(oid) = bms_singleton(h, oj)? else {
        return Ok(false);
    };
    let phrels = h.pg(PT_OP_NODE_GET, phv, 0, 0, PT_NG_PHV)?[1];
    Ok(
        h.pg(PT_OP_EXPR, phrels, c.rel_relids, 4, PT_EX_BMS)?[0] != 0
            && fact_left_join(h, c.root, oid, phrels)?,
    )
}

fn kept_by<H: PlanTailHost>(h: &H, c: &PhContents, oj: u32) -> Result<u64, H::Error> {
    let arg = if oj == c.elem_oj && c.elem_oj != 0 {
        h.ext(PH_EXT_OP, 0, 0, 0, PH_OP_ELEM_PRESENT_VAR, &[], &[])?[0]
    } else {
        h.ext(PH_EXT_OP, oj as u64, 0, 0, PH_OP_FACT_PRESENT, &[], &[])?[0]
    };
    if arg == 0 {
        return Ok(0);
    }
    Ok(h.pg(PT_OP_BUILD, PT_NT_IS_NOT_NULL, arg, 0, PT_BLD_NULLTEST)?[0])
}

fn contents_mutator<H: PlanTailHost>(h: &H, n: u64, c: &mut PhContents) -> Result<u64, H::Error> {
    if n == 0 {
        return Ok(0);
    }
    if h.tag(n)? != PT_TAG_PHV {
        let kids = h.walk_children(n, 1, 0)?;
        let mut out = Vec::with_capacity(kids.len());
        for k in kids {
            out.push(contents_mutator(h, k, c)?);
        }
        return h.mutate_children(n, &out);
    }
    let phexpr = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_PHV)?[0];
    let e = contents_mutator(h, phexpr, c)?;
    let ojs = h.ext(PH_EXT_OP, c.root, n, 0, PH_OP_OUTER_NULLING, &[], &[])?[0];
    if bms_empty(h, ojs)? {
        return Ok(e);
    }
    if h.ext(PH_EXT_OP, c.root, n, 0, PH_OP_IS_EXPR, &[], &[])?[0] != 0 {
        return Ok(h.ext(PH_EXT_OP, c.root, n, e, PH_OP_ADD_NULLING, &[ojs], &[])?[0]);
    }
    if kept_dims_join(h, c, n, ojs)? {
        if scan_side(h, c, n)? {
            return Ok(h.ext(PH_EXT_OP, n, e, 0, PH_OP_BELOW_JOIN, &[], &[])?[0]);
        }
        let bt = h.pg(PT_OP_BUILD, 1, 0, 0, PT_BLD_CONST_BOOL)?[0];
        let bj = h.ext(PH_EXT_OP, n, bt, 0, PH_OP_BELOW_JOIN, &[], &[])?[0];
        return Ok(h.pg(PT_OP_BUILD, bj, e, 0, PT_BLD_CASE_WHEN)?[0]);
    }
    let mut kept = 0u64;
    let mut has_null = false;
    let mut oj = -1i64;
    loop {
        oj = h.pg(PT_OP_EXPR, ojs, oj as u64, 6, PT_EX_BMS)?[0] as i64;
        if oj < 0 {
            break;
        }
        let kb = kept_by(h, c, oj as u32)?;
        if kb == 0 {
            has_null = true;
        }
        kept = h.lappend(kept, kb)?;
    }
    if !has_null {
        let cond = h.ands_explicit(kept)?;
        return Ok(h.pg(PT_OP_BUILD, cond, e, 0, PT_BLD_CASE_WHEN)?[0]);
    }
    if c.key && fact_nulled(h, c, n)? {
        c.unmatched = true;
        if c.outer {
            let (t, m, coll) = h.expr_type_info(e)?;
            return Ok(h.pg(
                PT_OP_BUILD,
                t | (u64::from(m as u32) << 32),
                coll,
                0,
                PT_BLD_CONST_NULL,
            )?[0]);
        }
        return Ok(e);
    }
    c.ok = false;
    Ok(e)
}

fn init_contents<H: PlanTailHost>(h: &H, key: bool, outer: bool) -> Result<PhContents, H::Error> {
    let m = h.ext(PH_EXT_OP, 0, 0, 0, PH_OP_PLAN_META, &[], &[])?;
    let root = m[0];
    let relid = (m[1] & 0xFFFF_FFFF) as u32;
    let elem_oj = (m[1] >> 32) as u32;
    let rel_relids = m[2];
    let elem_relids = m[3] & !(1u64 << 63);
    let has_preserved_dim = (m[3] >> 63) != 0;
    let scan_relids = if elem_relids != 0 {
        h.pg(PT_OP_EXPR, rel_relids, elem_relids, 9, PT_EX_BMS)?[0]
    } else {
        rel_relids
    };
    Ok(PhContents {
        root,
        relid,
        rel_relids,
        scan_relids,
        elem_oj,
        has_preserved_dim,
        ok: true,
        key,
        unmatched: false,
        outer,
    })
}

/// Entrypoint for `sift_agg_placeholder_values`.
pub fn run_placeholder_values<H: PlanTailHost>(h: &H, n: u64) -> Result<(bool, u64), H::Error> {
    let mut c = init_contents(h, false, false)?;
    let out = contents_mutator(h, n, &mut c)?;
    Ok((c.ok, out))
}

/// Entrypoint for `sift_agg_placeholder_key`.
pub fn run_placeholder_key<H: PlanTailHost>(h: &H, n: u64) -> Result<(bool, u64, bool), H::Error> {
    let mut c = init_contents(h, true, false)?;
    let out = contents_mutator(h, n, &mut c)?;
    if !c.ok {
        return Ok((false, out, c.unmatched));
    }
    if !c.unmatched {
        return Ok((true, out, false));
    }
    let mut o = init_contents(h, true, true)?;
    let outer_e = contents_mutator(h, n, &mut o)?;
    let above = below_join_as_null(h, outer_e)?;
    let nonstrict = h.pg(PT_OP_EXPR, above, 0, 0, PT_EX_NONSTRICT)?[0] != 0;
    Ok((!nonstrict, out, true))
}

/// Entrypoint for `sift_agg_placeholder_above_join`.
pub fn below_join_as_null<H: PlanTailHost>(h: &H, n: u64) -> Result<u64, H::Error> {
    if n == 0 {
        return Ok(0);
    }
    if h.tag(n)? == PT_TAG_PHV && bms_empty(h, h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_PHV)?[2])? {
        return h.make_null_like(n);
    }
    mutate_kids(h, n, 0, |k| below_join_as_null(h, k))
}
