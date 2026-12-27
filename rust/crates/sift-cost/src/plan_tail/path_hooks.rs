//! Safe-Rust path building, distinct-key presence, parent-EXISTS inversion, and
//! ordered subquery helpers for `src/agg/plan/path_build.c` and `src/agg/plan/pg_hooks.c`.

use super::host::*;

/// Extension ops for `path_build.c` and `pg_hooks.c`.
pub(crate) const PHK_EXT_OP: u32 = 1;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum PathHookOp {
    PathFields = 1,
    CompareCosts = 2,
    SortPath = 3,
    GsetsCreate = 4,
    PathkeysIn = 6,
    PriceDistSort = 7,
    InvertCheckUnique = 8,
    InvertBuild = 9,
    ExpandGsets = 10,
    DistKeyBuild = 11,
    SubqConstFor = 12,
    SubqAddOrdered = 13,
}

/// Returns true when any subpath under `p` contains a `GatherPath` or `GatherMergePath`.
pub fn subpath_has_gather<H: PlanTailHost>(h: &H, mut p: u64) -> Result<bool, H::Error> {
    while p != 0 {
        let tag = h.tag(p)?;
        if tag == PT_TAG_GATHER_PATH || tag == PT_TAG_GATHER_MERGE_PATH {
            return Ok(true);
        }
        let f = h.ext(PHK_EXT_OP, p, 0, 0, PathHookOp::PathFields as i32, &[], &[])?;
        match tag {
            PT_TAG_SORT_PATH | PT_TAG_INCSORT_PATH | PT_TAG_PROJ_PATH | PT_TAG_MAT_PATH
            | PT_TAG_MEMO_PATH | PT_TAG_UNIQUE_PATH | PT_TAG_SUBQ_PATH | PT_TAG_LIMIT_PATH
            | PT_TAG_LOCKROWS_PATH | PT_TAG_AGG_PATH | PT_TAG_GROUP_PATH | PT_TAG_GSETS_PATH
            | PT_TAG_WINAGG_PATH => p = f[0],
            PT_TAG_NEST_PATH | PT_TAG_MERGE_PATH | PT_TAG_HASH_PATH => {
                if subpath_has_gather(h, f[0])? {
                    return Ok(true);
                }
                p = f[1];
            }
            PT_TAG_APPEND_PATH | PT_TAG_MERGE_APPEND_PATH | PT_TAG_CUSTOM_PATH => {
                for child in h.list_collect(f[0])? {
                    if subpath_has_gather(h, child)? {
                        return Ok(true);
                    }
                }
                return Ok(false);
            }
            _ => return Ok(false),
        }
    }
    Ok(false)
}

fn serial_fallback_path_ok<H: PlanTailHost>(h: &H, p: u64) -> Result<bool, H::Error> {
    let f = h.ext(PHK_EXT_OP, p, 1, 0, PathHookOp::PathFields as i32, &[], &[])?;
    // f[0] = (param_info==NULL) | ((!parallel_aware)<<1) | (parallel_safe<<2)
    Ok((f[0] & 7) == 7 && !subpath_has_gather(h, p)?)
}

/// Finds cheapest serial-safe fallback path from `input_rel`.
pub fn serial_input_path<H: PlanTailHost>(
    h: &H,
    cheapest: u64,
    pathlist: u64,
) -> Result<u64, H::Error> {
    if cheapest != 0 && serial_fallback_path_ok(h, cheapest)? {
        return Ok(cheapest);
    }
    let mut best = 0u64;
    for p in h.list_collect(pathlist)? {
        if serial_fallback_path_ok(h, p)?
            && (best == 0
                || (h.ext(
                    PHK_EXT_OP,
                    p,
                    best,
                    0,
                    PathHookOp::CompareCosts as i32,
                    &[],
                    &[],
                )?[0] as i64)
                    < 0)
        {
            best = p;
        }
    }
    Ok(best)
}

fn find_groupingsets_path<H: PlanTailHost>(
    h: &H,
    paths: u64,
    serial_only: bool,
) -> Result<(u64, u64), H::Error> {
    for path in h.list_collect(paths)? {
        match h.tag(path)? {
            PT_TAG_GSETS_PATH => {
                let sub = h.ext(
                    PHK_EXT_OP,
                    path,
                    0,
                    0,
                    PathHookOp::PathFields as i32,
                    &[],
                    &[],
                )?[0];
                if !serial_only || serial_fallback_path_ok(h, sub)? {
                    return Ok((path, 0));
                }
            }
            PT_TAG_PROJ_PATH => {
                let sub = h.ext(
                    PHK_EXT_OP,
                    path,
                    0,
                    0,
                    PathHookOp::PathFields as i32,
                    &[],
                    &[],
                )?[0];
                if h.tag(sub)? == PT_TAG_GSETS_PATH {
                    let gsub = h.ext(
                        PHK_EXT_OP,
                        sub,
                        0,
                        0,
                        PathHookOp::PathFields as i32,
                        &[],
                        &[],
                    )?[0];
                    if !serial_only || serial_fallback_path_ok(h, gsub)? {
                        return Ok((sub, path));
                    }
                }
            }
            _ => {}
        }
    }
    Ok((0, 0))
}

fn find_gsp_in_out<H: PlanTailHost>(
    h: &H,
    out_paths: u64,
    serial_only: bool,
) -> Result<(u64, u64), H::Error> {
    let (mut gsp, mut pp) = find_groupingsets_path(h, out_paths, serial_only)?;
    if gsp == 0 {
        for p in h.list_collect(out_paths)? {
            if h.tag(p)? == PT_TAG_CUSTOM_PATH {
                let cp = h.ext(PHK_EXT_OP, p, 0, 0, PathHookOp::PathFields as i32, &[], &[])?[0];
                let (g, pr) = find_groupingsets_path(h, cp, serial_only)?;
                if g != 0 {
                    gsp = g;
                    pp = pr;
                    break;
                }
            }
        }
    }
    Ok((gsp, pp))
}

/// Builds a fresh PostgreSQL `GroupingSetsPath` fallback (`path_build.c:postgres_groupingsets_path`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_postgres_groupingsets_path<H: PlanTailHost>(
    h: &H,
    root: u64,
    input_rel: u64,
    input_cheapest: u64,
    input_paths: u64,
    out_rel: u64,
    out_paths: u64,
    target: u64,
    having: u64,
    serial_only: bool,
) -> Result<u64, H::Error> {
    let (mut gsp, mut pp) = find_gsp_in_out(h, out_paths, serial_only)?;
    if gsp == 0 && serial_only {
        let (g, pr) = find_gsp_in_out(h, out_paths, false)?;
        gsp = g;
        pp = pr;
    }
    if gsp == 0 {
        return Ok(0);
    }
    let gsp_sub = h.ext(
        PHK_EXT_OP,
        gsp,
        0,
        0,
        PathHookOp::PathFields as i32,
        &[],
        &[],
    )?[0];
    let mut subpath = gsp_sub;
    if serial_only && !serial_fallback_path_ok(h, subpath)? {
        subpath = serial_input_path(h, input_cheapest, input_paths)?;
        if subpath == 0 {
            return Ok(0);
        }
        let gsp_pks = h.ext(
            PHK_EXT_OP,
            gsp_sub,
            1,
            0,
            PathHookOp::PathFields as i32,
            &[],
            &[],
        )?[1];
        let sub_pks = h.ext(
            PHK_EXT_OP,
            subpath,
            1,
            0,
            PathHookOp::PathFields as i32,
            &[],
            &[],
        )?[1];
        if gsp_pks != 0
            && h.ext(
                PHK_EXT_OP,
                gsp_pks,
                sub_pks,
                0,
                PathHookOp::PathkeysIn as i32,
                &[],
                &[],
            )?[0]
                == 0
        {
            subpath = h.ext(
                PHK_EXT_OP,
                root,
                input_rel,
                subpath,
                PathHookOp::SortPath as i32,
                &[gsp_pks],
                &[],
            )?[0];
        }
    }
    let fresh = h.ext(
        PHK_EXT_OP,
        root,
        out_rel,
        gsp,
        PathHookOp::GsetsCreate as i32,
        &[subpath, having, pp, target],
        &[],
    )?[0];
    Ok(fresh)
}

/// Entrypoint for `sift_agg_price_distinct_sorts`.
pub(crate) fn run_price_distinct_sorts<H: PlanTailHost>(
    h: &H,
    root: u64,
    out_paths: u64,
) -> Result<bool, H::Error> {
    let mut priced = false;
    for path in h.list_collect(out_paths)? {
        if h.tag(path)? != PT_TAG_AGG_PATH {
            continue;
        }
        let sub = h.ext(
            PHK_EXT_OP,
            path,
            0,
            0,
            PathHookOp::PathFields as i32,
            &[],
            &[],
        )?[0];
        if subpath_has_gather(h, sub)? {
            continue;
        }
        if h.ext(
            PHK_EXT_OP,
            root,
            path,
            0,
            PathHookOp::PriceDistSort as i32,
            &[],
            &[],
        )?[0]
            != 0
        {
            priced = true;
        }
    }
    Ok(priced)
}

/// Entrypoint for `sift_agg_invert_parents` (`pg_hooks.c`).
pub(crate) fn run_invert_parents<H: PlanTailHost>(h: &H, q: u64) -> Result<bool, H::Error> {
    let qi = h.query_info(q)?;
    if h.list_len(qi.target_list)? != 1 {
        return Ok(false);
    }
    let cnt = h.list_nth(qi.target_list, 0)?;
    let a = h.tle_info(cnt)?.expr;
    if a == 0 || h.tag(a)? != PT_TAG_AGGREF {
        return Ok(false);
    }
    let a1 = h.read_aggref(a)?;
    let a2 = h.read_aggref2(a)?;
    let fnoid = a1[0] & 0xFFFF_FFFF;
    let agg_flags = a2[3];
    // F_COUNT_ (star count), level 0, no filter/order/distinct
    let is_count_star = ((agg_flags >> 24) & 1) != 0
        && h.expr_func_name_kind(fnoid)?[0] == PT_FN_COUNT
        && h.expr_func_name_kind(fnoid)?[1] == PT_OID_PG_CATALOG;
    if !is_count_star || (agg_flags & 0xFFFF) != 0 || a1[3] != 0 || a2[2] != 0 || a2[1] != 0 {
        return Ok(false);
    }
    let need = PT_QF_SELECT | PT_QF_HAS_AGGS | PT_QF_HAS_SUBLINKS;
    let forbid = PT_QF_HAS_WINFUNCS
        | PT_QF_HAS_SRFS
        | PT_QF_HAS_SETOP
        | PT_QF_HAS_CTES
        | PT_QF_HAS_ROWMARKS
        | PT_QF_HAS_GROUP
        | PT_QF_HAS_GSETS
        | PT_QF_HAS_HAVING
        | PT_QF_HAS_DISTINCT
        | PT_QF_HAS_SORT
        | PT_QF_HAS_LIMIT
        | PT_QF_HAS_OFFSET;
    if (qi.flags & need) != need
        || (qi.flags & forbid) != 0
        || h.list_len(qi.rtable)? != 1
        || qi.jointree == 0
    {
        return Ok(false);
    }
    let jf = h.read_from(qi.jointree)?;
    if h.list_len(jf[0])? != 1 || h.tag(h.list_nth(jf[0], 0)?)? != PT_TAG_RTREF || jf[1] == 0 {
        return Ok(false);
    }
    let rte = h.rt_fetch(1, qi.rtable)?;
    let ri = h.rte_info(rte)?;
    if ri.kind() != PT_RK_RELATION
        || ri.relkind() != PT_RELKIND_RELATION
        || h.expr_rel_props(ri.relid)?[1] != 0
        || ri.flag(PT_RF_TABLESAMPLE)
    {
        return Ok(false);
    }
    let mut link = 0u64;
    let mut is_not = false;
    let mut prest = 0u64;
    for c in h.list_collect(h.ands_implicit(jf[1])?)? {
        let isn = h.expr_is_not(c)?;
        let nt = isn[0] != 0;
        let n = if nt { isn[1] } else { c };
        if link == 0 && h.tag(n)? == PT_TAG_SUBLINK && h.read_sublink(n)?[0] == PT_SL_EXISTS {
            link = n;
            is_not = nt;
        } else if h.has_sublink(c)? || h.is_volatile(c)? || h.may_raise(c)? {
            return Ok(false);
        } else {
            prest = h.lappend(prest, c)?;
        }
    }
    if link == 0 {
        return Ok(false);
    }
    let sub = h.read_sublink(link)?[2];
    let sqi = h.query_info(sub)?;
    if h.expr_one_table_ties(sub, 0)?[0] == 0
        || (sqi.flags & (PT_QF_HAS_GROUP | PT_QF_HAS_AGGS)) != 0
    {
        return Ok(false);
    }
    let sp = h.expr_one_table_ties(sub, 1)?;
    if sp[0] == 0 || h.list_len(sp[1])? != 1 {
        return Ok(false);
    }
    let eq = h.list_nth(sp[1], 0)?;
    let ke = h.expr_key_equality(eq)?;
    let (ckey, pkey) = (ke[1], ke[2]);
    let pv = h.var_info(pkey)?;
    let cv = h.var_info(ckey)?;
    if pv.varno != 1 || !matches!(cv.vartype, PT_OID_INT2 | PT_OID_INT4 | PT_OID_INT8) {
        return Ok(false);
    }
    if h.ext(
        PHK_EXT_OP,
        ri.relid,
        pkey,
        eq,
        PathHookOp::InvertCheckUnique as i32,
        &[],
        &[],
    )?[0]
        == 0
    {
        return Ok(false);
    }
    Ok(h.ext(
        PHK_EXT_OP,
        q,
        sub,
        u64::from(is_not),
        PathHookOp::InvertBuild as i32,
        &[cnt, eq, ckey, prest, sp[2]],
        &[],
    )?[0]
        != 0)
}

fn mutate_distinct_key<H: PlanTailHost>(
    h: &H,
    q: u64,
    group_clause: &[u64],
    tlist: u64,
    has_gsets: bool,
    sets: &[u64],
    n: u64,
    changed: &mut bool,
) -> Result<u64, H::Error> {
    if n == 0 {
        return Ok(0);
    }
    h.mutate_expr(n, &mut |x| {
        if h.tag(x)? == PT_TAG_AGGREF {
            let a1 = h.read_aggref(x)?;
            let a2 = h.read_aggref2(x)?;
            let fnoid = a1[0] & 0xFFFF_FFFF;
            let aggtype = a1[0] >> 32;
            let flags = a2[3];
            let fnk = h.expr_func_name_kind(fnoid)?;
            let is_count_any = fnk[0] == PT_FN_COUNT
                && fnk[1] == PT_OID_PG_CATALOG
                && aggtype == PT_OID_INT8
                && ((flags >> 24) & 1) == 0;
            if (flags & 0xFFFF) == 0
                && is_count_any
                && ((flags >> 25) & 1) == 0
                && ((flags >> 16) & 0xFF) == 0
                && a2[2] == 0
                && h.list_len(a1[2])? == 1
                && h.list_len(a2[1])? == 1
            {
                let te = h.tle_info(h.list_nth(a1[2], 0)?)?;
                let dsgc = h.read_sgc(h.list_nth(a2[1], 0)?)?;
                let mut gexpr = 0u64;
                if te.ressortgroupref != 0
                    && dsgc[0] as u32 == te.ressortgroupref
                    && dsgc[1] != PT_OID_INVALID
                    && te.expr != 0
                    && !h.is_volatile(te.expr)?
                    && !h.has_sublink(te.expr)?
                    && h.expr_ret_set(te.expr)? == 0
                {
                    let ac = h.expr_type_info(te.expr)?.2;
                    let ab = h.strip_relabel(h.expr_ungroup(q, te.expr)?, 4)?.1;
                    for &sgc in group_clause {
                        let si = h.read_sgc(sgc)?;
                        let mut in_all = true;
                        if has_gsets {
                            for &set in sets {
                                if !h.list_member_int(set, si[0] as i32)? {
                                    in_all = false;
                                    break;
                                }
                            }
                        }
                        if !in_all || si[1] == PT_OID_INVALID || si[1] != dsgc[1] {
                            continue;
                        }
                        let ge = h.expr_sgc_expr(sgc, tlist)?;
                        if ge != 0 && h.expr_type_info(ge)?.2 == ac {
                            let gb = h.strip_relabel(h.expr_ungroup(q, ge)?, 4)?.1;
                            if h.equal(ab, gb)? {
                                gexpr = ge;
                                break;
                            }
                        }
                    }
                }
                if gexpr != 0 {
                    *changed = true;
                    return Ok(Some(
                        h.ext(
                            PHK_EXT_OP,
                            x,
                            gexpr,
                            0,
                            PathHookOp::DistKeyBuild as i32,
                            &[],
                            &[],
                        )?[0],
                    ));
                }
            }
        }
        Ok(None)
    })
}

fn walk_distinct_keys<H: PlanTailHost>(h: &H, n: u64, found: &mut bool) -> Result<(), H::Error> {
    if n == 0 {
        return Ok(());
    }
    h.check_interrupts()?;
    if h.tag(n)? == PT_TAG_QUERY {
        *found |= run_distinct_key_presence(h, n)?;
    } else {
        let _ = h.visit_children(n, 0, 1, &mut |k| {
            walk_distinct_keys(h, k, found)?;
            Ok(false)
        })?;
    }
    Ok(())
}

/// Entrypoint for `sift_agg_distinct_key_presence` (`pg_hooks.c`).
pub(crate) fn run_distinct_key_presence<H: PlanTailHost>(h: &H, q: u64) -> Result<bool, H::Error> {
    let mut found = false;
    let qi = h.query_info(q)?;
    let need = PT_QF_SELECT | PT_QF_HAS_AGGS | PT_QF_HAS_GROUP;
    let forbid = PT_QF_HAS_ROWMARKS | PT_QF_HAS_SETOP;
    if (qi.flags & need) == need && (qi.flags & forbid) == 0 {
        let qp1 = h.read_grouping(q)?;
        let has_gsets = (qi.flags & PT_QF_HAS_GSETS) != 0;
        let sets = if has_gsets {
            let sl = h.ext(
                PHK_EXT_OP,
                q,
                0,
                0,
                PathHookOp::ExpandGsets as i32,
                &[],
                &[],
            )?[0];
            h.list_collect(sl)?
        } else {
            sift_host::StackVec::new()
        };
        if !has_gsets || (!sets.is_empty() && sets.len() < 256) {
            let gc = h.list_collect(qp1[0])?;
            let mut changed = false;
            let ntl = mutate_distinct_key(
                h,
                q,
                &gc,
                qi.target_list,
                has_gsets,
                &sets,
                qi.target_list,
                &mut changed,
            )?;
            h.set_q_tlist(q, ntl)?;
            if qp1[2] != 0 {
                let nhav = mutate_distinct_key(
                    h,
                    q,
                    &gc,
                    qi.target_list,
                    has_gsets,
                    &sets,
                    qp1[2],
                    &mut changed,
                )?;
                h.set_q_having(q, nhav)?;
            }
            if changed {
                let cur_tl = h.query_info(q)?.target_list;
                let cur_hav = h.read_grouping(q)?[2];
                let still_aggs = h.aggs_of_level(cur_tl, 0)? || h.aggs_of_level(cur_hav, 0)?;
                h.set_q_flags(q, PT_QF_HAS_AGGS, u64::from(still_aggs))?;
                found = true;
            }
        }
    }
    for k in h.walk_children(q, 2, 0)? {
        walk_distinct_keys(h, k, &mut found)?;
    }
    Ok(found)
}

/// Entrypoint for `sift_agg_subquery_ordered` (`pg_hooks.c`).
pub(crate) fn run_subquery_ordered<H: PlanTailHost>(
    h: &H,
    root: u64,
    rel: u64,
    rti: u32,
    q_pathkeys: u64,
    rel_paths: u64,
) -> Result<(), H::Error> {
    if q_pathkeys == 0 {
        return Ok(());
    }
    let qpks = h.list_collect(q_pathkeys)?;
    let mut to_add = Vec::new();
    for p in h.list_collect(rel_paths)? {
        let info = h.ext(PHK_EXT_OP, p, 2, 0, PathHookOp::PathFields as i32, &[], &[])?;
        if info[0] == 0 || info[1] == 0 {
            continue;
        }
        let own_pks = h.list_collect(info[1])?;
        let mut own = 0usize;
        let mut n = 0usize;
        for &pk in &qpks {
            if own < own_pks.len() && own_pks[own] == pk {
                own += 1;
            } else if h.ext(
                PHK_EXT_OP,
                rel,
                pk,
                rti as u64,
                PathHookOp::SubqConstFor as i32,
                &[],
                &[],
            )?[0]
                == 0
            {
                break;
            }
            n += 1;
        }
        if own == own_pks.len() && n > own_pks.len() {
            to_add.push((p, n));
        }
    }
    for (p, n) in to_add {
        let _ = h.ext(
            PHK_EXT_OP,
            rel,
            p,
            q_pathkeys,
            PathHookOp::SubqAddOrdered as i32,
            &[],
            &[n as i32],
        )?;
    }
    let _ = root;
    Ok(())
}
