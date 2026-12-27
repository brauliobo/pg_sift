//! Safe-Rust placeholder resolution engine for `src/agg/plan/placeholder.c`.

use super::host::*;
use crate::plan_tail::key_push::BMS_SINGLETON;

/// Extension ops in `placeholder.c`.
pub(crate) const PH_EXT_OP: u32 = 1;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum PlaceholderOp {
    OuterNulling = 1,
    IsExpr = 2,
    JoinInfoList = 3,
    RtKind = 4,
    EvalAt = 5,
    PlanMeta = 6,
    AddNulling = 7,
    FactPresent = 8,
    ElemPresentVar = 9,
    BelowJoin = 10,
}

fn bms_empty<H: PlanTailHost>(h: &H, b: u64) -> Result<bool, H::Error> {
    Ok(h.bitmap_empty(b)?)
}

fn bms_singleton<H: PlanTailHost>(h: &H, b: u64) -> Result<Option<u32>, H::Error> {
    if h.bitmap_membership(b)? == BMS_SINGLETON {
        Ok(Some(h.bitmap_first(b)? as u32))
    } else {
        Ok(None)
    }
}

fn ph_join_list<H: PlanTailHost>(
    h: &H,
    root: u64,
) -> Result<sift_host::StackVec<u64, 16>, H::Error> {
    let list = h.ext(
        PH_EXT_OP,
        root,
        0,
        0,
        PlaceholderOp::JoinInfoList as i32,
        &[],
        &[],
    )?[0];
    h.list_collect(list)
}

fn elem_left_join<H: PlanTailHost>(h: &H, root: u64, oj: u32) -> Result<bool, H::Error> {
    for sj in ph_join_list(h, root)? {
        let si = h.read_sjinfo(sj)?;
        if (si[0] & 0xFFFF_FFFF) as u32 == oj && (si[0] >> 32) == PT_JOIN_LEFT {
            let mut r = -1i64;
            loop {
                r = h.bitmap_next(si[2], r as i32)? as i64;
                if r < 0 {
                    break;
                }
                if h.ext(
                    PH_EXT_OP,
                    root,
                    r as u64,
                    0,
                    PlaceholderOp::RtKind as i32,
                    &[],
                    &[],
                )?[0]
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
    for sj in ph_join_list(h, root)? {
        let si = h.read_sjinfo(sj)?;
        if (si[0] & 0xFFFF_FFFF) as u32 == oj {
            let jtype = si[0] >> 32;
            let eq_r = h.bitmap_equal(si[2], rels)?;
            let eq_l = jtype == PT_JOIN_FULL && h.bitmap_equal(si[1], rels)?;
            return Ok((eq_r || eq_l) && (jtype == PT_JOIN_LEFT || jtype == PT_JOIN_FULL));
        }
    }
    Ok(false)
}

fn input_nulled_by<H: PlanTailHost>(h: &H, root: u64, phv: u64, oj: u64) -> Result<bool, H::Error> {
    let Some(oj_id) = bms_singleton(h, oj)? else {
        return Ok(false);
    };
    let pi = h.read_phv(phv)?;
    if pi[3] != 0 || h.is_volatile(pi[0])? || h.expr_misc_contains(pi[0])?[1] != 0 {
        return Ok(false);
    }
    for sj in ph_join_list(h, root)? {
        let si = h.read_sjinfo(sj)?;
        if (si[0] & 0xFFFF_FFFF) as u32 == oj_id {
            if (si[0] >> 32) != PT_JOIN_LEFT {
                return Ok(false);
            }
            let vars = h.expr_pull_varnos(root, pi[0], u64::MAX)?;
            return Ok(h.bitmap_subset(vars, si[2])?);
        }
    }
    Ok(false)
}

fn one_rel_placeholder<H: PlanTailHost>(h: &H, root: u64, phv: u64) -> Result<bool, H::Error> {
    let pi = h.read_phv(phv)?;
    if pi[3] != 0 || h.is_volatile(pi[0])? {
        return Ok(false);
    }
    let eval_at = h.ext(
        PH_EXT_OP,
        root,
        phv,
        0,
        PlaceholderOp::EvalAt as i32,
        &[],
        &[],
    )?[0];
    Ok(bms_singleton(h, eval_at)?.is_some())
}

/// Entrypoint for `sift_agg_nulled_placeholder`.
pub fn run_nulled_placeholder<H: PlanTailHost>(h: &H, n: u64, root: u64) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(false);
    }
    if h.tag(n)? == PT_TAG_PHV {
        let oj = h.ext(
            PH_EXT_OP,
            root,
            n,
            0,
            PlaceholderOp::OuterNulling as i32,
            &[],
            &[],
        )?[0];
        if !bms_empty(h, oj)?
            && h.ext(
                PH_EXT_OP,
                root,
                n,
                0,
                PlaceholderOp::IsExpr as i32,
                &[],
                &[],
            )?[0]
                == 0
        {
            let pi = h.read_phv(n)?;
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
        let oj = h.ext(
            PH_EXT_OP,
            root,
            n,
            0,
            PlaceholderOp::OuterNulling as i32,
            &[],
            &[],
        )?[0];
        if !bms_empty(h, oj)? && !input_nulled_by(h, root, n, oj)? {
            break;
        }
        n = h.read_phv(n)?[0];
    }
    Ok(n)
}

fn join_nulls<H: PlanTailHost>(h: &H, sj: u64, rel: u32) -> Result<bool, H::Error> {
    let si = h.read_sjinfo(sj)?;
    if h.bitmap_contains(si[2], rel as i32)? {
        return Ok(true);
    }
    Ok((si[0] >> 32) == PT_JOIN_FULL && h.bitmap_contains(si[1], rel as i32)?)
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
    let list = h.ext(
        PH_EXT_OP,
        c.root,
        0,
        0,
        PlaceholderOp::JoinInfoList as i32,
        &[],
        &[],
    )?[0];
    for sj in h.list_collect(list)? {
        let si = h.read_sjinfo(sj)?;
        if (si[0] & 0xFFFF_FFFF) as u32 == oid && join_nulls(h, sj, c.relid)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn scan_side<H: PlanTailHost>(h: &H, c: &PhContents, phv: u64) -> Result<bool, H::Error> {
    let phexpr = h.read_phv(phv)?[0];
    let vars = h.expr_pull_varnos(c.root, phexpr, u64::MAX)?;
    Ok(h.bitmap_subset(vars, c.scan_relids)?)
}

fn fact_nulled<H: PlanTailHost>(h: &H, c: &PhContents, phv: u64) -> Result<bool, H::Error> {
    let oj = h.ext(
        PH_EXT_OP,
        c.root,
        phv,
        0,
        PlaceholderOp::OuterNulling as i32,
        &[],
        &[],
    )?[0];
    let Some(oid) = bms_singleton(h, oj)? else {
        return Ok(false);
    };
    let phrels = h.read_phv(phv)?[1];
    Ok(h.bitmap_equal(phrels, c.rel_relids)? && fact_left_join(h, c.root, oid, phrels)?)
}

fn kept_by<H: PlanTailHost>(h: &H, c: &PhContents, oj: u32) -> Result<u64, H::Error> {
    let arg = if oj == c.elem_oj && c.elem_oj != 0 {
        h.ext(
            PH_EXT_OP,
            0,
            0,
            0,
            PlaceholderOp::ElemPresentVar as i32,
            &[],
            &[],
        )?[0]
    } else {
        h.ext(
            PH_EXT_OP,
            oj as u64,
            0,
            0,
            PlaceholderOp::FactPresent as i32,
            &[],
            &[],
        )?[0]
    };
    if arg == 0 {
        return Ok(0);
    }
    Ok(h.build_nulltest(PT_NT_IS_NOT_NULL, arg)?)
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
    let phexpr = h.read_phv(n)?[0];
    let e = contents_mutator(h, phexpr, c)?;
    let ojs = h.ext(
        PH_EXT_OP,
        c.root,
        n,
        0,
        PlaceholderOp::OuterNulling as i32,
        &[],
        &[],
    )?[0];
    if bms_empty(h, ojs)? {
        return Ok(e);
    }
    if h.ext(
        PH_EXT_OP,
        c.root,
        n,
        0,
        PlaceholderOp::IsExpr as i32,
        &[],
        &[],
    )?[0]
        != 0
    {
        return Ok(h.ext(
            PH_EXT_OP,
            c.root,
            n,
            e,
            PlaceholderOp::AddNulling as i32,
            &[ojs],
            &[],
        )?[0]);
    }
    if kept_dims_join(h, c, n, ojs)? {
        if scan_side(h, c, n)? {
            return Ok(h.ext(
                PH_EXT_OP,
                n,
                e,
                0,
                PlaceholderOp::BelowJoin as i32,
                &[],
                &[],
            )?[0]);
        }
        let bt = h.build_const_bool(1)?;
        let bj = h.ext(
            PH_EXT_OP,
            n,
            bt,
            0,
            PlaceholderOp::BelowJoin as i32,
            &[],
            &[],
        )?[0];
        return Ok(h.build_case_when(bj, e)?);
    }
    let mut kept = 0u64;
    let mut has_null = false;
    let mut oj = -1i64;
    loop {
        oj = h.bitmap_next(ojs, oj as i32)? as i64;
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
        return Ok(h.build_case_when(cond, e)?);
    }
    if c.key && fact_nulled(h, c, n)? {
        c.unmatched = true;
        if c.outer {
            let (t, m, coll) = h.expr_type_info(e)?;
            return Ok(h.build_const_null(t | (u64::from(m as u32) << 32), coll)?);
        }
        return Ok(e);
    }
    c.ok = false;
    Ok(e)
}

fn init_contents<H: PlanTailHost>(h: &H, key: bool, outer: bool) -> Result<PhContents, H::Error> {
    let m = h.ext(PH_EXT_OP, 0, 0, 0, PlaceholderOp::PlanMeta as i32, &[], &[])?;
    let root = m[0];
    let relid = (m[1] & 0xFFFF_FFFF) as u32;
    let elem_oj = (m[1] >> 32) as u32;
    let rel_relids = m[2];
    let elem_relids = m[3] & !(1u64 << 63);
    let has_preserved_dim = (m[3] >> 63) != 0;
    let scan_relids = if elem_relids != 0 {
        h.bitmap_union(rel_relids, elem_relids)?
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
pub(crate) fn run_placeholder_values<H: PlanTailHost>(
    h: &H,
    n: u64,
) -> Result<(bool, u64), H::Error> {
    let mut c = init_contents(h, false, false)?;
    let out = contents_mutator(h, n, &mut c)?;
    Ok((c.ok, out))
}

/// Entrypoint for `sift_agg_placeholder_key`.
pub(crate) fn run_placeholder_key<H: PlanTailHost>(
    h: &H,
    n: u64,
) -> Result<(bool, u64, bool), H::Error> {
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
    let nonstrict = h.expr_nonstrict(above)? != 0;
    Ok((!nonstrict, out, true))
}

/// Entrypoint for `sift_agg_placeholder_above_join`.
pub fn below_join_as_null<H: PlanTailHost>(h: &H, n: u64) -> Result<u64, H::Error> {
    if n == 0 {
        return Ok(0);
    }
    if h.tag(n)? == PT_TAG_PHV && bms_empty(h, h.read_phv(n)?[2])? {
        return h.make_null_like(n);
    }
    mutate_kids(h, n, 0, |k| below_join_as_null(h, k))
}
