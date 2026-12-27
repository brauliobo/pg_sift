//! Pure-Rust logic for `src/agg/join/td_order.c`:
//! ordering main dimensions around raising `test_dim` EXISTS probes,
//! preserved-EXISTS ordering, and refusing unsafe error orderings.

use crate::agg_join::cut_param::PARAM_INFO_REQ;
use crate::agg_join::host::AggJoinOp;
use crate::agg_join::host::ELEM_EACH;
use crate::agg_join::host::ELEM_EACH_TEXT;
use crate::agg_join::host::ELEM_ELEMS_TEXT;
use crate::agg_join::host::ELEM_MEMBERS;
use crate::agg_join::host::ELEM_OBJECT_KEYS;
use crate::agg_join::host::ELEM_UNNEST;
use crate::agg_join::host::EMPTY_ALL;
use crate::agg_join::host::EMPTY_NONE;
use crate::agg_join::host::JM_RIGHT_EQUI;
use crate::agg_join::host::JoinHost;
use crate::agg_join::host::MAX_STAR_DIMS;
use crate::agg_join::host::MAX_XTESTS;
use crate::agg_join::host::PG_JOIN_ANTI;
use crate::agg_join::host::PG_JOIN_FULL;
use crate::agg_join::host::PG_JOIN_RIGHT;
use crate::agg_join::host::PG_JOIN_RIGHT_ANTI;
use crate::agg_join::host::PTAG_APPEND;
use crate::agg_join::host::PTAG_HASH;
use crate::agg_join::host::PTAG_MEMOIZE;
use crate::agg_join::host::PTAG_MERGE;
use crate::agg_join::host::PTAG_MERGE_APPEND;
use crate::agg_join::host::PTAG_NEST;
use crate::agg_join::host::RelSet;
use crate::agg_join::host::join_keeps_side;
use crate::agg_join::host::star_emptied_by_dim;
use crate::agg_join::host::star_keeps_fact;
use crate::agg_join::host::star_preserves_dim;

// Module-local ext ops for td_order.c
pub(crate) const TD_EXT_TD_INFO: u32 = 220;
pub(crate) const TD_EXT_JSONB_TYPEOF: u32 = 221;
pub(crate) const TD_EXT_ABOVE_EMPTY: u32 = 222;
pub(crate) const TD_EXT_UPPER_OUT_PATHS: u32 = 223;
pub(crate) const TD_EXT_SCHEDULE: u32 = 224;
pub(crate) const TD_EXT_COMMIT: u32 = 225;
pub(crate) const TD_EXT_PRESERVED_READS: u32 = 226;

const TD_EMPTY_ALL: u32 = 1;
const TD_EMPTY_NONE: u32 = 2;
const TD_EMPTY_UNSAFE: u32 = 3;

#[derive(Default)]
struct TdWalk {
    found: bool,
    unsafe_walk: bool,
    multi_empty_none: bool,
    ppi_outer: RelSet,
    below_rels: RelSet,
    above_rels: RelSet,
    empty_none_rels: RelSet,
    empty_any_row_rels: RelSet,
    empty_all_rels: RelSet,
    resid_above: Vec<u64>,
    resid_below: Vec<u64>,
}

impl TdWalk {
    fn merge_from(&mut self, src: &TdWalk) {
        self.unsafe_walk |= src.unsafe_walk;
        self.multi_empty_none |= src.multi_empty_none;
        self.below_rels.union_with(&src.below_rels);
        self.above_rels.union_with(&src.above_rels);
        self.empty_none_rels.union_with(&src.empty_none_rels);
        self.empty_any_row_rels.union_with(&src.empty_any_row_rels);
        self.empty_all_rels.union_with(&src.empty_all_rels);
        for &ri in &src.resid_above {
            if !self.resid_above.contains(&ri) {
                self.resid_above.push(ri);
            }
        }
        for &ri in &src.resid_below {
            if !self.resid_below.contains(&ri) {
                self.resid_below.push(ri);
            }
        }
    }
}

struct TdShapeCache {
    fact_ptr: u64,
    fact_rels: RelSet,
    elem_relid: u32,
    elem_rels: RelSet,
    elem_sub_rels: RelSet,
    outer_join_rels: RelSet,
    sub_qual: u64,
    non_elem_resid: Vec<u64>,
    main_dim_rels: Vec<RelSet>,
}

fn is_elem_sub_rels(ir: &RelSet, sc: &TdShapeCache) -> bool {
    if sc.elem_relid == 0 {
        return false;
    }
    let mut r = ir.clone();
    if !sc.outer_join_rels.is_empty() {
        r.del_members(&sc.outer_join_rels);
    }
    r.contains(sc.elem_relid) && r.is_subset(&sc.elem_sub_rels)
}

fn test_dim_may_raise<H: JoinHost>(h: &H, root: u64, sh: u64, td: u64) -> Result<bool, H::Error> {
    let info = h.ext(TD_EXT_TD_INFO, td, 0, 0, &[], &[], &mut [])?;
    let arr = info[0];
    let fn_kind = info[1] as u32;
    if h.pg(AggJoinOp::ExprRaises as u32, root, arr, 0)?[0] != 0 {
        return Ok(true);
    }
    if fn_kind == ELEM_UNNEST {
        return Ok(false);
    }
    let want = match fn_kind {
        ELEM_ELEMS_TEXT | ELEM_MEMBERS => 1,
        ELEM_EACH | ELEM_EACH_TEXT | ELEM_OBJECT_KEYS => 2,
        _ => return Ok(true),
    };
    Ok(h.ext(TD_EXT_JSONB_TYPEOF, root, sh, want, &[arr], &[], &mut [])?[0] == 0)
}

fn clean_rels_of<H: JoinHost>(h: &H, p: u64, sc: &TdShapeCache) -> Result<RelSet, H::Error> {
    let mut r = h.path_rels(p)?;
    r.del_members(&sc.fact_rels);
    if sc.elem_relid != 0 {
        r.del_members(&sc.elem_rels);
    }
    if !sc.outer_join_rels.is_empty() {
        r.del_members(&sc.outer_join_rels);
    }
    Ok(r)
}

fn rinfo_list_member<H: JoinHost>(h: &H, rinfos: u64, target: u64) -> Result<bool, H::Error> {
    if rinfos == 0 {
        return Ok(false);
    }
    let tgt_cl = h.pg(AggJoinOp::RinfoInfo as u32, target, 0, 0)?[0];
    for r in h.list_ptrs(rinfos)? {
        if r == target {
            return Ok(true);
        }
        let rcl = h.pg(AggJoinOp::RinfoInfo as u32, r, 0, 0)?[0];
        if h.pg_equal(rcl, tgt_cl)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn join_non_elem_resid<H: JoinHost>(
    h: &H,
    jri_list: u64,
    sc: &TdShapeCache,
    mut out: Option<&mut Vec<u64>>,
) -> Result<bool, H::Error> {
    let mut has = false;
    for &sri in &sc.non_elem_resid {
        if rinfo_list_member(h, jri_list, sri)? {
            has = true;
            if let Some(ref mut v) = out
                && !v.contains(&sri)
            {
                v.push(sri);
            }
        }
    }
    Ok(has)
}

fn find_single_dim(sc: &TdShapeCache, co: &RelSet) -> Option<usize> {
    sc.main_dim_rels.iter().position(|dr| dr == co)
}

#[allow(clippy::too_many_arguments)]
fn above_join_empty<H: JoinHost>(
    h: &H,
    root: u64,
    sh: u64,
    jp: u64,
    jt: i32,
    join_kind: u8,
    td_outer: bool,
    other: u64,
    co: &RelSet,
    sc: &TdShapeCache,
) -> Result<(u32, bool), H::Error> {
    let keeps_td = join_keeps_side(jt, td_outer);
    let keeps_other = join_keeps_side(jt, false);
    let jd_idx = find_single_dim(sc, co).map(|i| i as i32).unwrap_or(-1);
    let co_bms = h.bms_build(co)?;
    let fl = (join_kind as i32)
        | (if keeps_td { 1 << 8 } else { 0 })
        | (if keeps_other { 1 << 9 } else { 0 })
        | (if td_outer { 1 << 10 } else { 0 });
    let r = h.ext(
        TD_EXT_ABOVE_EMPTY,
        root,
        sh,
        fl,
        &[jp, other, co_bms],
        &[jd_idx],
        &mut [],
    )?;
    Ok((r[0] as u32, r[1] != 0))
}

fn walk_td_path<H: JoinHost>(
    h: &H,
    root: u64,
    p: u64,
    sh: u64,
    ri: u64,
    sc: &TdShapeCache,
) -> Result<TdWalk, H::Error> {
    let mut w = TdWalk::default();
    if p == 0 {
        return Ok(w);
    }
    let pi = h.path_info(p)?;
    let inp = if pi.tag == PTAG_MEMOIZE {
        pi.subpath_or_list
    } else {
        h.path_whole_input(p)?
    };
    if inp != 0 {
        return walk_td_path(h, root, inp, sh, ri, sc);
    }
    if pi.is_scan {
        if pi.parent == sc.fact_ptr {
            let bri = h.pg(
                crate::agg_join::host::AggJoinOp::RelInfo as u32,
                pi.parent,
                0,
                0,
            )?[2];
            w.found = rinfo_list_member(h, bri, ri)?;
        }
        if pi.has_param_info {
            let ppi = h.pg(PARAM_INFO_REQ, pi.param_info, 0, 0)?;
            let ppi_clauses = ppi[1];
            if !w.found {
                w.found = rinfo_list_member(h, ppi_clauses, ri)?;
            }
            for &sri in &sc.non_elem_resid {
                if rinfo_list_member(h, ppi_clauses, sri)? {
                    if w.found {
                        w.unsafe_walk = true;
                    } else if !w.resid_below.contains(&sri) {
                        w.resid_below.push(sri);
                    }
                }
            }
            if w.found {
                w.ppi_outer = h.bms_read(ppi[0])?;
            }
        }
        if w.found {
            w.below_rels = clean_rels_of(h, p, sc)?;
        }
        return Ok(w);
    }
    if pi.tag == PTAG_APPEND || pi.tag == PTAG_MERGE_APPEND {
        let mut first = true;
        for sub in h.list_ptrs(h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?[0])? {
            let sw = walk_td_path(h, root, sub, sh, ri, sc)?;
            w.merge_from(&sw);
            if first {
                w.found = sw.found;
                w.ppi_outer = sw.ppi_outer;
                first = false;
            } else {
                if w.found != sw.found {
                    w.unsafe_walk = true;
                }
                w.ppi_outer.union_with(&sw.ppi_outer);
            }
        }
        return Ok(w);
    }
    if matches!(pi.tag, PTAG_NEST | PTAG_HASH | PTAG_MERGE) {
        let ch = h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?;
        let outer = ch[0];
        let inner = ch[1];
        let ji = h.pg(AggJoinOp::PathJoinInfo as u32, p, 0, 0)?;
        let jt = (ji[0] & 0xffff_ffff) as i32;
        let jri = ji[1];
        let wo = walk_td_path(h, root, outer, sh, ri, sc)?;
        let wi = walk_td_path(h, root, inner, sh, ri, sc)?;
        w.merge_from(&wo);
        w.merge_from(&wi);
        if w.unsafe_walk || (wo.found && wi.found) {
            w.unsafe_walk = true;
            w.found = wo.found || wi.found;
            return Ok(w);
        }
        w.found = wo.found || wi.found;
        let or = h.path_rels(outer)?;
        let ir = h.path_rels(inner)?;
        if !w.found {
            w.found = rinfo_list_member(h, jri, ri)?;
            let has_resid = join_non_elem_resid(
                h,
                jri,
                sc,
                if w.found {
                    None
                } else {
                    Some(&mut w.resid_below)
                },
            )?;
            if w.found {
                if (sc.elem_relid != 0
                    && (or.overlaps(&sc.elem_rels) || ir.overlaps(&sc.elem_rels)))
                    || has_resid
                    || matches!(jt, PG_JOIN_ANTI | PG_JOIN_RIGHT_ANTI | PG_JOIN_RIGHT)
                {
                    w.unsafe_walk = true;
                } else {
                    w.below_rels.union_with(&clean_rels_of(h, outer, sc)?);
                    w.below_rels.union_with(&clean_rels_of(h, inner, sc)?);
                }
            }
        } else if !wo.ppi_outer.is_empty() || !wi.ppi_outer.is_empty() {
            if wi.found
                && !wi.ppi_outer.is_empty()
                && pi.tag == PTAG_NEST
                && !matches!(
                    jt,
                    PG_JOIN_ANTI | PG_JOIN_RIGHT_ANTI | PG_JOIN_RIGHT | PG_JOIN_FULL
                )
                && wi.ppi_outer.overlaps(&or)
            {
                let has_resid = join_non_elem_resid(h, jri, sc, None)?;
                if (sc.elem_relid != 0 && or.overlaps(&sc.elem_rels)) || has_resid {
                    w.unsafe_walk = true;
                } else {
                    w.below_rels.union_with(&clean_rels_of(h, outer, sc)?);
                    w.ppi_outer = wi.ppi_outer.difference(&or);
                }
            } else if wo.found
                && !wo.ppi_outer.is_empty()
                && pi.tag == PTAG_NEST
                && is_elem_sub_rels(&ir, sc)
                && !join_non_elem_resid(h, jri, sc, None)?
            {
                w.ppi_outer = wo.ppi_outer;
            } else {
                w.unsafe_walk = true;
            }
        } else if !(pi.tag == PTAG_NEST && wo.found && is_elem_sub_rels(&ir, sc)) {
            let other = if wo.found { inner } else { outer };
            let tested = if wo.found { outer } else { inner };
            let co = clean_rels_of(h, other, sc)?;
            let jk = match pi.tag {
                PTAG_NEST => 0,
                PTAG_HASH => 1,
                PTAG_MERGE => 2,
                _ => 3,
            };
            let (ek, any_row) = above_join_empty(h, root, sh, p, jt, jk, wo.found, other, &co, sc)?;
            let _ = join_non_elem_resid(h, jri, sc, Some(&mut w.resid_above))?;
            let tested_has_param = h.path_info(tested)?.has_param_info;
            if ek == TD_EMPTY_UNSAFE || (ri == sc.sub_qual && tested_has_param) {
                w.unsafe_walk = true;
            } else if ek == TD_EMPTY_NONE {
                w.empty_none_rels.union_with(&co);
                if any_row {
                    w.empty_any_row_rels.union_with(&co);
                }
                if find_single_dim(sc, &co).is_none() {
                    w.multi_empty_none = true;
                }
            } else if ek == TD_EMPTY_ALL {
                w.empty_all_rels.union_with(&co);
            }
            w.above_rels.union_with(&co);
        }
    }
    Ok(w)
}

fn dim_depends_on<H: JoinHost>(
    h: &H,
    root: u64,
    sh: u64,
    d: usize,
    rels: &RelSet,
) -> Result<bool, H::Error> {
    let jd = h.shape_dim(sh, d)?;
    for k in 0..jd.nkeys {
        let probe = h.shape_dim_key(sh, d, k)?.probe;
        if h.pull_varnos(root, probe)?.overlaps(rels) {
            return Ok(true);
        }
    }
    for ri in h.list_ptrs(jd.on_list)? {
        let cl = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[2];
        if h.bms_read(cl)?.overlaps(rels) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn td_paths<H: JoinHost>(h: &H, root: u64, upper: u64, out: u64) -> Result<Vec<u64>, H::Error> {
    let meta = h.ext(TD_EXT_UPPER_OUT_PATHS, root, upper, 0, &[out], &[], &mut [])?;
    let no_limit = meta[0] != 0;
    let upper_pl = meta[1];
    let upper_par = meta[2];
    let out_par = meta[3];
    if upper != 0 && no_limit {
        let mut kept = h.list_ptrs(upper_pl)?;
        for p in h.list_ptrs(upper_par)? {
            if h.pg(AggJoinOp::PathHasCustom as u32, p, 0, 0)?[0] == 0 {
                kept.push(p);
            }
        }
        if !kept.is_empty() {
            return Ok(kept);
        }
    }
    let gp_list = h.pg(AggJoinOp::GuardPaths as u32, root, out, 0)?[0];
    let mut kept = h.list_ptrs(gp_list)?;
    for p in h.list_ptrs(out_par)? {
        if h.pg(AggJoinOp::PathHasCustom as u32, p, 0, 0)?[0] == 0 {
            kept.push(p);
        }
    }
    Ok(kept)
}

fn build_shape_cache<H: JoinHost>(h: &H, root: u64, sh: u64) -> Result<TdShapeCache, H::Error> {
    let hdr = h.shape_hdr(sh)?;
    let fact_rels = RelSet::singleton(hdr.fact_relid);
    let elem_rels = if hdr.elem_relid != 0 {
        RelSet::singleton(hdr.elem_relid)
    } else {
        RelSet::empty()
    };
    let oj_bms = h.pg(AggJoinOp::RootInfo as u32, root, 2, 0)?[0];
    let outer_join_rels = h.bms_read(oj_bms)?;
    let mut non_elem_resid = Vec::new();
    for sri in h.list_ptrs(hdr.resid_list)? {
        let cl_bms = h.pg(AggJoinOp::RinfoInfo as u32, sri, 0, 0)?[2];
        if hdr.elem_relid == 0 || !h.bms_read(cl_bms)?.contains(hdr.elem_relid) {
            non_elem_resid.push(sri);
        }
    }
    let mut elem_sub_rels = elem_rels.clone();
    let nmain = hdr.eff_nmain();
    let mut main_dim_rels = Vec::with_capacity(nmain);
    for d in 0..hdr.nd {
        let jd = h.shape_dim(sh, d)?;
        let dr = h.bms_read(jd.rels_bms)?;
        if hdr.elem_relid != 0 && jd.lateral && star_keeps_fact(jd.mode) {
            let mut dep = jd.under_bms != 0 && h.bms_read(jd.under_bms)?.contains(hdr.elem_relid);
            for k in 0..jd.nkeys {
                if dep {
                    break;
                }
                let probe = h.shape_dim_key(sh, d, k)?.probe;
                dep = h.pull_varnos(root, probe)?.contains(hdr.elem_relid);
            }
            for ri in h.list_ptrs(jd.on_list)? {
                if dep {
                    break;
                }
                let cl = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[2];
                dep = h.bms_read(cl)?.contains(hdr.elem_relid);
            }
            if dep {
                elem_sub_rels.union_with(&dr);
            }
        }
        if d < nmain {
            main_dim_rels.push(dr);
        }
    }
    Ok(TdShapeCache {
        fact_ptr: hdr.fact_ptr,
        fact_rels,
        elem_relid: hdr.elem_relid,
        elem_rels,
        elem_sub_rels,
        outer_join_rels,
        sub_qual: hdr.sub_qual,
        non_elem_resid,
        main_dim_rels,
    })
}

fn preserved_exists_order<H: JoinHost>(
    h: &H,
    root: u64,
    upper: u64,
    out: u64,
    sh: u64,
    sc: &TdShapeCache,
) -> Result<bool, H::Error> {
    let hdr = h.shape_hdr(sh)?;
    let nmain = hdr.eff_nmain();
    let mut ci: i32 = -1;
    for i in (0..nmain).rev() {
        let jd = h.shape_dim(sh, i)?;
        if jd.closing && star_preserves_dim(jd.mode) {
            ci = i as i32;
            break;
        }
    }
    let paths = td_paths(h, root, upper, out)?;
    let pe_meta = h.ext(TD_EXT_UPPER_OUT_PATHS, root, upper, 1, &[], &[], &mut [])?;
    let gate_ok = pe_meta[0] != 0;
    let can_pick_cheapest = pe_meta[1] != 0;
    let upper_pl = pe_meta[2];

    if ci < 0
        || h.shape_dim(sh, ci as usize)?.mode != JM_RIGHT_EQUI
        || paths.is_empty()
        || h.shape_dim(sh, ci as usize)?.on_list != 0
        || !gate_ok
    {
        return Ok(false);
    }
    let ci_u = ci as usize;
    let preserved = &sc.main_dim_rels[ci_u];
    let mut below_expected = RelSet::empty();
    for dr in &sc.main_dim_rels[..ci_u] {
        below_expected.union_with(dr);
    }
    let mut cheapest = 0u64;
    if can_pick_cheapest {
        for path in h.list_ptrs(upper_pl)? {
            if h.pg(AggJoinOp::PathHasCustom as u32, path, 0, 0)?[0] == 0
                && (cheapest == 0
                    || (h.pg(AggJoinOp::ComparePathCosts as u32, path, cheapest, 0)?[0] as i64) < 0)
            {
                cheapest = path;
            }
        }
    }
    let mut seen = false;
    let mut skip_empty = false;
    let mut skip_nulls = false;
    for path in paths {
        if cheapest != 0
            && (h.pg(AggJoinOp::ComparePathCosts as u32, path, cheapest, 0)?[0] as i64) > 0
        {
            continue;
        }
        let w = walk_td_path(h, root, path, sh, hdr.sub_qual, sc)?;
        if !w.found
            || w.unsafe_walk
            || !w.ppi_outer.is_empty()
            || w.below_rels != below_expected
            || &w.above_rels != preserved
        {
            return Ok(false);
        }
        let empty = &w.empty_none_rels == preserved;
        let nulls = empty && w.empty_any_row_rels.is_empty();
        if seen && (empty != skip_empty || nulls != skip_nulls) {
            return Ok(false);
        }
        seen = true;
        skip_empty = empty;
        skip_nulls = nulls;
    }
    let td_empty_none = if skip_empty { 1u32 << ci_u } else { 0 };
    let td_empty_any_row = if skip_empty && !skip_nulls {
        td_empty_none
    } else {
        0
    };
    let _ = h.ext(
        TD_EXT_COMMIT,
        sh,
        0,
        0,
        &[td_empty_none as u64, td_empty_any_row as u64],
        &[],
        &mut [],
    )?;
    Ok(seen)
}

pub(crate) fn preserved_exists_reads<H: JoinHost>(
    h: &H,
    plan: u64,
    sh: u64,
    fact_raises: bool,
) -> Result<bool, H::Error> {
    let r = h.ext(TD_EXT_PRESERVED_READS, plan, sh, 0, &[], &[], &mut [])?;
    let td_empty_none = r[0] as u32;
    let td_empty_any_row = r[1] as u32;
    let empty_reads = if td_empty_none != 0 {
        EMPTY_NONE
    } else {
        EMPTY_ALL
    };
    let dim_null_skips_fact = td_empty_none & !td_empty_any_row;
    let _ = h.ext(
        TD_EXT_PRESERVED_READS,
        plan,
        sh,
        1,
        &[
            empty_reads as u64,
            td_empty_none as u64,
            dim_null_skips_fact as u64,
        ],
        &[],
        &mut [],
    )?;
    Ok(fact_raises)
}

#[derive(Default)]
struct TdSched {
    td: u64,
    below: RelSet,
    above: RelSet,
    empty_none: RelSet,
    empty_any_row: RelSet,
    empty_all: RelSet,
    res_above: Vec<u64>,
    res_below: Vec<u64>,
    pre_mask: u32,
    has_post_drop: bool,
    stage: i32,
}

pub(crate) fn prep_test_dim<H: JoinHost>(
    h: &H,
    root: u64,
    upper: u64,
    out: u64,
    sh: u64,
) -> Result<(bool, bool), H::Error> {
    let hdr = h.shape_hdr(sh)?;
    let _ = h.ext(TD_EXT_COMMIT, sh, 0, 1, &[hdr.nmain as u64], &[], &mut [])?;
    let sc = build_shape_cache(h, root, sh)?;

    if hdr.preserved_exists {
        let ok = preserved_exists_order(h, root, upper, out, sh, &sc)?;
        if !ok {
            let _ = h.ext(TD_EXT_COMMIT, sh, 0, 2, &[], &[], &mut [])?;
        }
        return Ok((ok, false));
    }
    if hdr.test_dims_list == 0 {
        return Ok((true, false));
    }
    let mut raising_tds: Vec<(u64, u64, u64, u64)> = Vec::new();
    for tdi in h.list_ptrs(hdr.test_dims_list)? {
        let _ = h.ext(TD_EXT_TD_INFO, tdi, hdr.nmain as u64, 1, &[], &[], &mut [])?;
        let ti = h.ext(TD_EXT_TD_INFO, tdi, 0, 2, &[], &[], &mut [])?;
        let ri = ti[0];
        let resid = ti[1];
        let elem_quals = ti[2];
        if ri != 0 && test_dim_may_raise(h, root, sh, tdi)? {
            let req_bms = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[3];
            if !h.bms_read(req_bms)?.is_subset(&sc.fact_rels) {
                raising_tds.push((tdi, ri, resid, elem_quals));
            }
        }
    }
    if raising_tds.is_empty() {
        return Ok((true, false));
    }
    let paths = td_paths(h, root, upper, out)?;
    if paths.is_empty() || raising_tds.len() > MAX_XTESTS {
        let _ = h.ext(TD_EXT_COMMIT, sh, 0, 2, &[], &[], &mut [])?;
        return Ok((false, false));
    }

    let mut dims_meta = Vec::with_capacity(hdr.nmain);
    for d in 0..hdr.nmain {
        dims_meta.push(h.shape_dim(sh, d)?);
    }

    let mut scheds: Vec<TdSched> = Vec::with_capacity(raising_tds.len());
    let mut any_post_drop = false;

    for (td, ri, td_resid, td_elem_quals) in raising_tds {
        let mut ts = TdSched {
            td,
            ..Default::default()
        };
        let mut first_empty_none = RelSet::empty();
        let mut first_empty_any_row = RelSet::empty();
        let mut post_rels = RelSet::empty();
        let mut empty_disagree = false;
        let mut multi_empty_none = false;
        let mut has_unsafe = false;
        let mut first_walk = true;

        for &path in &paths {
            let w = walk_td_path(h, root, path, sh, ri, &sc)?;
            if !w.found || !w.ppi_outer.is_empty() || (w.unsafe_walk && hdr.split_semi) {
                let _ = h.ext(TD_EXT_COMMIT, sh, 0, 2, &[], &[], &mut [])?;
                return Ok((false, false));
            }
            has_unsafe |= w.unsafe_walk;
            if first_walk {
                first_empty_none = w.empty_none_rels.clone();
                first_empty_any_row = w.empty_any_row_rels.clone();
                first_walk = false;
            } else if w.empty_none_rels != first_empty_none
                || w.empty_any_row_rels != first_empty_any_row
            {
                empty_disagree = true;
            }
            multi_empty_none |= w.multi_empty_none;
            ts.below.union_with(&w.below_rels);
            ts.above.union_with(&w.above_rels);
            ts.empty_none.union_with(&w.empty_none_rels);
            ts.empty_any_row.union_with(&w.empty_any_row_rels);
            ts.empty_all.union_with(&w.empty_all_rels);
            for sri in w.resid_above {
                if !ts.res_above.contains(&sri) {
                    ts.res_above.push(sri);
                }
            }
            for sri in w.resid_below {
                if !ts.res_below.contains(&sri) {
                    ts.res_below.push(sri);
                }
            }
        }

        let td_req_rels = h.bms_read(h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[3])?;
        for (d, jd) in dims_meta.iter().enumerate().take(hdr.nmain) {
            let dr = &sc.main_dim_rels[d];
            let ov_below = dr.overlaps(&ts.below);
            let ov_above = dr.overlaps(&ts.above);
            let drops = !star_keeps_fact(jd.mode);
            let td_req = td_req_rels.overlaps(dr);

            if drops && ov_below && ov_above {
                let need_split = !hdr.split_semi && !dr.is_subset(&ts.below);
                let _ = h.ext(TD_EXT_COMMIT, sh, 0, 2, &[], &[], &mut [])?;
                return Ok((false, need_split));
            }
            if ov_below && !ov_above {
                ts.pre_mask |= 1u32 << d;
            } else if td_req {
                let _ = h.ext(TD_EXT_COMMIT, sh, 0, 2, &[], &[], &mut [])?;
                return Ok((false, false));
            } else {
                post_rels.union_with(dr);
                ts.has_post_drop |= drops;
            }
        }
        if has_unsafe {
            let _ = h.ext(TD_EXT_COMMIT, sh, 0, 2, &[], &[], &mut [])?;
            return Ok((false, false));
        }
        ts.has_post_drop |= !ts.res_above.is_empty();
        if !ts.has_post_drop {
            scheds.push(ts);
            continue;
        }
        any_post_drop = true;
        if empty_disagree
            || multi_empty_none
            || ts.empty_none.overlaps(&ts.empty_all)
            || !ts.empty_none.is_subset(&post_rels)
            || h.pg(AggJoinOp::RinfosRaise as u32, root, td_resid, 0)?[0] != 0
            || h.pg(AggJoinOp::RinfosRaise as u32, root, td_elem_quals, 0)?[0] != 0
        {
            let _ = h.ext(TD_EXT_COMMIT, sh, 0, 2, &[], &[], &mut [])?;
            return Ok((false, false));
        }
        for (d, jd) in dims_meta.iter().enumerate().take(hdr.nmain) {
            let dr = &sc.main_dim_rels[d];
            let in_pre = ((ts.pre_mask >> d) & 1) != 0;
            if in_pre && (star_preserves_dim(jd.mode) || jd.closing) {
                let _ = h.ext(TD_EXT_COMMIT, sh, 0, 2, &[], &[], &mut [])?;
                return Ok((false, false));
            }
            if !in_pre
                && dr.overlaps(&ts.empty_none)
                && (!dr.is_subset(&ts.empty_none) || !star_emptied_by_dim(jd.mode))
            {
                let _ = h.ext(TD_EXT_COMMIT, sh, 0, 2, &[], &[], &mut [])?;
                return Ok((false, false));
            }
        }
        scheds.push(ts);
    }

    if !any_post_drop {
        return Ok((true, false));
    }

    let mut after = [0u32; MAX_STAR_DIMS];
    for (a, after_a) in after.iter_mut().enumerate().take(hdr.nmain) {
        for (b, dm_b) in dims_meta.iter().enumerate().take(hdr.nmain) {
            if a == b {
                continue;
            }
            if dim_depends_on(h, root, sh, b, &sc.main_dim_rels[a])?
                || star_preserves_dim(dm_b.mode)
                || dm_b.closing
            {
                *after_a |= 1u32 << b;
            }
        }
    }

    // Pack schedule inputs and invoke existing Rust scheduler via TD_EXT_SCHEDULE
    let nt = scheds.len();
    let mut in_u64 = Vec::with_capacity(hdr.nmain + nt);
    for &am in &after[..hdr.nmain] {
        in_u64.push(am as u64);
    }
    for ts in &scheds {
        in_u64.push((ts.pre_mask as u64) | (if ts.has_post_drop { 1u64 << 32 } else { 0 }));
    }
    let mut io_buf = vec![0u8; (MAX_STAR_DIMS + MAX_XTESTS) * 4];
    let sr = h.ext(
        TD_EXT_SCHEDULE,
        hdr.nmain as u64,
        nt as u64,
        0,
        &in_u64,
        &[],
        &mut io_buf,
    )?;
    if sr[0] == 0 {
        let _ = h.ext(TD_EXT_COMMIT, sh, 0, 2, &[], &[], &mut [])?;
        return Ok((false, false));
    }
    let min_stage = sr[1] as i32;
    let mut order = [0usize; MAX_STAR_DIMS];
    for (p, slot) in order.iter_mut().enumerate().take(hdr.nmain) {
        let b = &io_buf[p * 4..(p + 1) * 4];
        *slot = i32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as usize;
    }
    for (t, ts) in scheds.iter_mut().enumerate() {
        let off = (MAX_STAR_DIMS + t) * 4;
        let b = &io_buf[off..off + 4];
        ts.stage = i32::from_ne_bytes([b[0], b[1], b[2], b[3]]);
    }

    for ts in &scheds {
        if !ts.has_post_drop {
            continue;
        }
        let mut fact_pre = sc.fact_rels.clone();
        for &ord_d in &order[..ts.stage as usize] {
            fact_pre.union_with(&sc.main_dim_rels[ord_d]);
        }
        if !sc.outer_join_rels.is_empty() {
            fact_pre.union_with(&sc.outer_join_rels);
        }
        for &sri in &sc.non_elem_resid {
            let cl = h.bms_read(h.pg(AggJoinOp::RinfoInfo as u32, sri, 0, 0)?[2])?;
            let in_pre = cl.is_subset(&fact_pre);
            if (ts.res_above.contains(&sri) && in_pre) || (ts.res_below.contains(&sri) && !in_pre) {
                let _ = h.ext(TD_EXT_COMMIT, sh, 0, 2, &[], &[], &mut [])?;
                return Ok((false, false));
            }
        }
        let _ = h.ext(TD_EXT_TD_INFO, ts.td, ts.stage as u64, 1, &[], &[], &mut [])?;
    }

    let mut td_empty_none = 0u32;
    let mut td_empty_any_row = 0u32;
    let mut order_i32 = Vec::with_capacity(hdr.nmain);
    for (p, &d) in order.iter().enumerate().take(hdr.nmain) {
        order_i32.push(d as i32);
        for ts in &scheds {
            if ts.has_post_drop
                && (p as i32) >= ts.stage
                && sc.main_dim_rels[d].overlaps(&ts.empty_none)
            {
                td_empty_none |= 1u32 << p;
                if sc.main_dim_rels[d].overlaps(&ts.empty_any_row) {
                    td_empty_any_row |= 1u32 << p;
                }
            }
        }
    }
    let _ = h.ext(
        TD_EXT_COMMIT,
        sh,
        0,
        3,
        &[
            min_stage as u64,
            td_empty_none as u64,
            td_empty_any_row as u64,
        ],
        &order_i32,
        &mut [],
    )?;
    Ok((true, false))
}
