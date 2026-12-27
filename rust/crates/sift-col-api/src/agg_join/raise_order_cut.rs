//! Pure-Rust cut/param/sorted-beaten path analysis for `src/agg/join/raise_order.c`.

use super::host::AggJoinOp;
use super::host::{
    JM_INNER_EQUI, JM_SEMI_EQUI, JoinHost, NTAG_AND, NTAG_OPEXPR, NTAG_OR, NTAG_ROWCOMPARE,
    NTAG_SCALAR_ARRAY_OP, NTAG_VAR, PG_JOIN_INNER, PG_JOIN_SEMI, PTAG_APPEND, PTAG_GATHER_MERGE,
    PTAG_HASH, PTAG_LIMIT, PTAG_MEMOIZE, PTAG_MERGE, PTAG_MERGE_APPEND, PTAG_NEST, PTAG_PROJ,
    PTAG_SORT, RelSet, star_preserves_dim,
};
use crate::agg_join::cut_param::PARAM_INFO_REQ;
use crate::agg_join::cut_param::param_scan_covers_sf_rels;

// Module-local ext ops for raise_order.c (shared between raise_order_cut and raise_order_ops)
pub(crate) const RO_EXT_MEMOIZE_PARAMS: u32 = 240;
pub(crate) const RO_EXT_OUT_PATHS_META: u32 = 241;
pub(crate) const RO_EXT_ROW_COMPARE_ARGS: u32 = 242;
pub(crate) const RO_EXT_STAR_FILTER_META: u32 = 243;
pub(crate) const RO_EXT_SORTED_META: u32 = 244;
pub(crate) const RO_EXT_LIMIT_META: u32 = 245;
pub(crate) const RO_EXT_EMPTY_PATHS_DIMS: u32 = 246;
pub(crate) const RO_EXT_UNORDERED_EQ_OK: u32 = 247;
pub(crate) const RO_EXT_ELEM_FN_RAISES: u32 = 248;
pub(crate) const RO_EXT_FACT_PROBED_META: u32 = 249;
pub(crate) const RO_EXT_FACT_PROBED_COMMIT: u32 = 250;
pub(crate) const RO_EXT_DIM_GUARD_META: u32 = 251;
pub(crate) const RO_EXT_POST_DERIVE_META: u32 = 252;
pub(crate) const RO_EXT_PIPED_META: u32 = 253;
pub(crate) const RO_EXT_FINAL_META: u32 = 254;
pub(crate) const RO_EXT_PROBE_META: u32 = 255;

pub(crate) fn nulled_var<H: JoinHost>(h: &H, n: u64) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(false);
    }
    if h.node_tag(n)? == NTAG_VAR {
        let has_nulling = h.pg(AggJoinOp::VarInfo as u32, n, 1, 0)?[0] != 0;
        if has_nulling {
            return Ok(true);
        }
    }
    let ch = h.pg(AggJoinOp::WalkExprChildren as u32, n, 0, 0)?[0];
    for c in h.list_ptrs(ch)? {
        if nulled_var(h, c)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn memoize_probe_safe<H: JoinHost>(
    h: &H,
    root: u64,
    sh: u64,
    cut: &RelSet,
    mp: u64,
) -> Result<bool, H::Error> {
    if sh == 0 {
        return Ok(false);
    }
    let hdr = h.shape_hdr(sh)?;
    let fact_bri = h.pg(super::host::AggJoinOp::RelInfo as u32, hdr.fact_ptr, 0, 0)?[2];
    let mm = h.ext(RO_EXT_MEMOIZE_PARAMS, mp, 0, 0, &[], &[], &mut [])?;
    let param_exprs = mm[0];
    let sub_parent_rels_bms = mm[1];
    let mut ok = hdr.elem_ptr == 0
        && hdr.splits_list == 0
        && hdr.test_dims_list == 0
        && hdr.resid_list == 0
        && !cut.contains(hdr.fact_relid)
        && h.pg(AggJoinOp::RinfosRaise as u32, root, fact_bri, 0)?[0] == 0
        && sub_parent_rels_bms != 0;
    if !ok {
        return Ok(false);
    }
    let sub_rels = h.bms_read(sub_parent_rels_bms)?;
    for pe in h.list_ptrs(param_exprs)? {
        if ok && h.pg(AggJoinOp::ExprRaises as u32, root, pe, 0)?[0] != 0 {
            ok = false;
            for d in 0..hdr.nd {
                if ok {
                    break;
                }
                let jd = h.shape_dim(sh, d)?;
                if star_preserves_dim(jd.mode)
                    || jd.on_list != 0
                    || !h.bms_read(jd.rels_bms)?.overlaps(&sub_rels)
                {
                    continue;
                }
                for k in 0..jd.nkeys {
                    let probe = h.shape_dim_key(sh, d, k)?.probe;
                    if h.pg_equal(pe, probe)? {
                        ok = true;
                        break;
                    }
                }
            }
        }
    }
    Ok(ok)
}

fn path_param_rels<H: JoinHost>(
    h: &H,
    root: u64,
    sh: u64,
    cut: &RelSet,
    p: u64,
    memoize_raises: &mut bool,
) -> Result<RelSet, H::Error> {
    if p == 0 {
        return Ok(RelSet::empty());
    }
    let pi = h.path_info(p)?;
    let mut rels = if pi.has_param_info {
        h.path_rels(p)?
    } else {
        RelSet::empty()
    };
    if pi.tag == PTAG_MEMOIZE {
        let pexprs = h.ext(RO_EXT_MEMOIZE_PARAMS, p, 0, 0, &[], &[], &mut [])?[0];
        if h.pg(AggJoinOp::ExprRaises as u32, root, pexprs, 0)?[0] != 0
            && !memoize_probe_safe(h, root, sh, cut, p)?
        {
            *memoize_raises = true;
        }
        rels.union_with(&path_param_rels(
            h,
            root,
            sh,
            cut,
            pi.subpath_or_list,
            memoize_raises,
        )?);
        return Ok(rels);
    }
    let inp = h.path_whole_input(p)?;
    if inp != 0 || pi.tag == PTAG_LIMIT {
        let sub = if inp != 0 { inp } else { pi.subpath_or_list };
        rels.union_with(&path_param_rels(h, root, sh, cut, sub, memoize_raises)?);
        return Ok(rels);
    }
    if pi.tag == PTAG_APPEND || pi.tag == PTAG_MERGE_APPEND {
        for sub in h.list_ptrs(h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?[0])? {
            rels.union_with(&path_param_rels(h, root, sh, cut, sub, memoize_raises)?);
        }
    } else if matches!(pi.tag, PTAG_NEST | PTAG_HASH | PTAG_MERGE) {
        let ch = h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?;
        rels.union_with(&path_param_rels(h, root, sh, cut, ch[0], memoize_raises)?);
        rels.union_with(&path_param_rels(h, root, sh, cut, ch[1], memoize_raises)?);
    }
    Ok(rels)
}

pub(crate) fn out_param_rels<H: JoinHost>(
    h: &H,
    root: u64,
    out: u64,
    sh: u64,
    cut: &RelSet,
) -> Result<(RelSet, bool, bool), H::Error> {
    let mut memoize_raises = false;
    if out == 0 {
        let all = h.bms_read(h.pg(AggJoinOp::RootInfo as u32, root, 0, 0)?[0])?;
        return Ok((all, false, true));
    }
    let om = h.ext(RO_EXT_OUT_PATHS_META, out, 0, 0, &[], &[], &mut [])?;
    let mut rels = RelSet::empty();
    let mut seen = false;
    for list in [om[0], om[1]] {
        for p in h.list_ptrs(list)? {
            if h.pg(AggJoinOp::PathHasCustom as u32, p, 1, 0)?[0] == 0 {
                rels.union_with(&path_param_rels(h, root, sh, cut, p, &mut memoize_raises)?);
                seen = true;
            }
        }
    }
    if !seen {
        let all = h.bms_read(h.pg(AggJoinOp::RootInfo as u32, root, 0, 0)?[0])?;
        return Ok((all, memoize_raises, true));
    }
    Ok((rels, memoize_raises, false))
}

fn index_key<H: JoinHost>(h: &H, root: u64, param_rels: &RelSet, e: u64) -> Result<bool, H::Error> {
    if param_rels.is_empty() || nulled_var(h, e)? {
        return Ok(false);
    }
    let arr_size = h.pg(AggJoinOp::RootInfo as u32, root, 0, 0)?[1] as i32;
    for r in 1..arr_size {
        let rel = h.pg(AggJoinOp::RootRel as u32, root, 0, r)?[0];
        if rel == 0 {
            continue;
        }
        let rids_bms = h.pg(super::host::AggJoinOp::RelInfo as u32, rel, 3, 0)?[0];
        if h.bms_read(rids_bms)?.overlaps(param_rels)
            && h.ext(RO_EXT_ROW_COMPARE_ARGS, root, rel, 1, &[e], &[], &mut [])?[0] != 0
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn any_index_key<H: JoinHost>(
    h: &H,
    root: u64,
    param_rels: &RelSet,
    args_list: u64,
) -> Result<bool, H::Error> {
    let mut key = false;
    for a in h.list_ptrs(args_list)? {
        key |= index_key(h, root, param_rels, a)?;
    }
    Ok(key)
}

pub(crate) fn index_comparison<H: JoinHost>(
    h: &H,
    root: u64,
    param_rels: &RelSet,
    e: u64,
) -> Result<bool, H::Error> {
    match h.node_tag(e)? {
        NTAG_OPEXPR => {
            let oi = h.pg(AggJoinOp::OpexprInfo as u32, e, 0, 0)?;
            if (oi[1] & 0xffff_ffff) != 2 {
                return Ok(false);
            }
            Ok(index_key(h, root, param_rels, oi[2])? || index_key(h, root, param_rels, oi[3])?)
        }
        NTAG_SCALAR_ARRAY_OP => {
            let arg0 = h.pg(AggJoinOp::BoolArgs as u32, e, 0, 0)?[0];
            index_key(h, root, param_rels, arg0)
        }
        NTAG_ROWCOMPARE => {
            let rc = h.ext(RO_EXT_ROW_COMPARE_ARGS, e, 0, 0, &[], &[], &mut [])?;
            Ok(any_index_key(h, root, param_rels, rc[0])?
                || any_index_key(h, root, param_rels, rc[1])?)
        }
        NTAG_AND | NTAG_OR => {
            let mut cmp = false;
            let args_list = h.pg(AggJoinOp::BoolArgs as u32, e, 1, 0)?[0];
            for a in h.list_ptrs(args_list)? {
                cmp |= index_comparison(h, root, param_rels, a)?;
            }
            Ok(cmp)
        }
        _ => Ok(false),
    }
}

pub(crate) fn join_side_whole<H: JoinHost>(h: &H, p: u64, outer: bool) -> Result<bool, H::Error> {
    Ok(h.pg(
        AggJoinOp::JoinSideWhole as u32,
        p,
        if outer { 1 } else { 0 },
        0,
    )?[0]
        != 0)
}

pub(crate) fn cut_rels_of_path<H: JoinHost>(h: &H, root: u64, p: u64) -> Result<RelSet, H::Error> {
    let pi = h.path_info(p)?;
    if pi.has_param_info {
        return h.path_rels(p);
    }
    let inp = h.path_whole_input(p)?;
    if inp != 0 {
        return cut_rels_of_path(h, root, inp);
    }
    if pi.is_scan {
        return Ok(RelSet::empty());
    }
    if pi.tag == PTAG_APPEND || pi.tag == PTAG_MERGE_APPEND {
        let mut cut = RelSet::empty();
        for sub in h.list_ptrs(h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?[0])? {
            cut.union_with(&cut_rels_of_path(h, root, sub)?);
        }
        return Ok(cut);
    }
    if matches!(pi.tag, PTAG_NEST | PTAG_HASH | PTAG_MERGE) {
        let ch = h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?;
        let mut out = if join_side_whole(h, p, true)? {
            cut_rels_of_path(h, root, ch[0])?
        } else {
            h.path_rels(ch[0])?
        };
        let rhs = if join_side_whole(h, p, false)? {
            cut_rels_of_path(h, root, ch[1])?
        } else {
            h.path_rels(ch[1])?
        };
        out.union_with(&rhs);
        return Ok(out);
    }
    if pi.is_upper_rel {
        h.bms_read(h.pg(AggJoinOp::RootInfo as u32, root, 0, 0)?[0])
    } else {
        h.path_rels(p)
    }
}

pub(crate) fn join_cut_rels<H: JoinHost>(h: &H, root: u64, out: u64) -> Result<RelSet, H::Error> {
    let paths = h.list_ptrs(h.pg(AggJoinOp::OwnPaths as u32, root, out, 0)?[0])?;
    if paths.is_empty() {
        return h.bms_read(h.pg(AggJoinOp::RootInfo as u32, root, 0, 0)?[0]);
    }
    let mut cut = RelSet::empty();
    for p in paths {
        cut.union_with(&cut_rels_of_path(h, root, p)?);
    }
    Ok(cut)
}

pub(crate) fn star_filter_covers_cut<H: JoinHost>(
    h: &H,
    plan: u64,
    sh: u64,
) -> Result<Option<RelSet>, H::Error> {
    let hdr = h.shape_hdr(sh)?;
    let meta = h.ext(RO_EXT_STAR_FILTER_META, plan, sh, 0, &[], &[], &mut [])?;
    let x_present = (meta[0] & 1) != 0;
    let elem_semi = ((meta[0] >> 1) & 1) != 0;
    let has_x_resid = ((meta[0] >> 2) & 1) != 0;
    let limit_d = meta[1] as usize;
    if !x_present || elem_semi || hdr.splits_list != 0 {
        return Ok(None);
    }
    if has_x_resid {
        for ri in h.list_ptrs(hdr.resid_list)? {
            let cl = h.bms_read(h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[2])?;
            if hdr.elem_ptr == 0 || !cl.contains(hdr.elem_relid) {
                return Ok(None);
            }
        }
    }
    let mut rels = RelSet::empty();
    for d in 0..limit_d {
        let dm = h.ext(
            RO_EXT_STAR_FILTER_META,
            plan,
            sh,
            (d + 1) as i32,
            &[],
            &[],
            &mut [],
        )?;
        let mode = dm[0] as u32;
        if mode != JM_INNER_EQUI && mode != JM_SEMI_EQUI {
            continue;
        }
        if dm[1] == 0 {
            return Ok(None);
        }
        rels.union_with(&h.bms_read(h.shape_dim(sh, d)?.rels_bms)?);
    }
    if rels.is_empty() {
        Ok(None)
    } else {
        Ok(Some(rels))
    }
}

#[allow(clippy::too_many_arguments)]
fn fact_cut_params<H: JoinHost>(
    h: &H,
    root: u64,
    p: u64,
    sh: u64,
    fact_relid: u32,
    sf_rels: &RelSet,
    outers: &mut Vec<u64>,
    seen_param: &mut bool,
    seen_unparam: &mut bool,
) -> Result<bool, H::Error> {
    let pi = h.path_info(p)?;
    let inp = h.path_whole_input(p)?;
    if inp != 0 && (!pi.has_param_info || h.path_info(inp)?.has_param_info) {
        return fact_cut_params(
            h,
            root,
            inp,
            sh,
            fact_relid,
            sf_rels,
            outers,
            seen_param,
            seen_unparam,
        );
    }
    if pi.tag == PTAG_APPEND || pi.tag == PTAG_MERGE_APPEND {
        for sub in h.list_ptrs(h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?[0])? {
            if !fact_cut_params(
                h,
                root,
                sub,
                sh,
                fact_relid,
                sf_rels,
                outers,
                seen_param,
                seen_unparam,
            )? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if pi.has_param_info {
        let rids = h.path_rels(p)?;
        if !pi.is_upper_rel && !rids.contains(fact_relid) {
            return Ok(true);
        }
        let req = h.bms_read(h.pg(PARAM_INFO_REQ, pi.param_info, 0, 0)?[0])?;
        if !rids.is_singleton()
            || req.is_empty()
            || !req.is_subset(sf_rels)
            || !param_scan_covers_sf_rels(h, root, p, sh, sf_rels, outers)?
        {
            return Ok(false);
        }
        *seen_param = true;
        return Ok(true);
    }
    if pi.is_scan {
        *seen_unparam |= h.path_rels(p)?.contains(fact_relid);
        return Ok(true);
    }
    if matches!(pi.tag, PTAG_NEST | PTAG_HASH | PTAG_MERGE) {
        let ch = h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?;
        let outer = ch[0];
        let inner = ch[1];
        let ji = h.pg(AggJoinOp::PathJoinInfo as u32, p, 0, 0)?;
        let jt = (ji[0] & 0xffff_ffff) as i32;
        let outer_has_fact = h.path_rels(outer)?.contains(fact_relid);
        let inner_has_fact = h.path_rels(inner)?.contains(fact_relid);
        if (!join_side_whole(h, p, true)? && outer_has_fact)
            || (!join_side_whole(h, p, false)? && inner_has_fact)
        {
            return Ok(false);
        }
        if !fact_cut_params(
            h,
            root,
            outer,
            sh,
            fact_relid,
            sf_rels,
            outers,
            seen_param,
            seen_unparam,
        )? {
            return Ok(false);
        }
        let push_frame =
            pi.tag == PTAG_NEST && (jt == PG_JOIN_INNER || jt == PG_JOIN_SEMI) && inner_has_fact;
        if push_frame {
            outers.push(outer);
        }
        let ok = fact_cut_params(
            h,
            root,
            inner,
            sh,
            fact_relid,
            sf_rels,
            outers,
            seen_param,
            seen_unparam,
        )?;
        if push_frame {
            outers.pop();
        }
        return Ok(ok);
    }
    Ok(!pi.is_upper_rel && !h.path_rels(p)?.contains(fact_relid))
}

fn sorted_beaten<H: JoinHost>(
    h: &H,
    root: u64,
    out: u64,
    s: u64,
    winners: &[u64],
) -> Result<bool, H::Error> {
    let unused = h.ext(RO_EXT_SORTED_META, root, s, 0, &[], &[], &mut [])?[0] != 0;
    for &q in winners {
        if h.ext(
            RO_EXT_SORTED_META,
            root,
            out,
            if unused { 2 } else { 1 },
            &[s, q],
            &[],
            &mut [],
        )?[0]
            != 0
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn path_sorts_all<H: JoinHost>(h: &H, mut p: u64) -> Result<bool, H::Error> {
    loop {
        let pi = h.path_info(p)?;
        if pi.tag == PTAG_PROJ || pi.tag == PTAG_GATHER_MERGE {
            p = h.path_whole_input(p)?;
            if p == 0 {
                return Ok(false);
            }
        } else {
            return Ok(pi.tag == PTAG_SORT);
        }
    }
}

fn limit_sorts_all<H: JoinHost>(h: &H, root: u64, paths: &[u64]) -> Result<bool, H::Error> {
    if h.ext(RO_EXT_LIMIT_META, root, 0, 0, &[], &[], &mut [])?[0] == 0 {
        return Ok(false);
    }
    for &p in paths {
        if path_sorts_all(h, p)? {
            continue;
        }
        if h.ext(RO_EXT_LIMIT_META, root, p, 1, &[], &[], &mut [])?[0] != 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn cut_param_rels_match<H: JoinHost>(
    h: &H,
    root: u64,
    out: u64,
    sh: u64,
    sf_rels: &RelSet,
) -> Result<bool, H::Error> {
    let paths = h.list_ptrs(h.pg(AggJoinOp::OwnPaths as u32, root, out, 0)?[0])?;
    if paths.is_empty() || sf_rels.is_empty() {
        return Ok(false);
    }
    let fact_relid = h.shape_hdr(sh)?.fact_relid;
    let mut param: Vec<u64> = Vec::new();
    let mut unparam: Vec<u64> = Vec::new();
    for (idx, &path) in paths.iter().enumerate() {
        let mut p = false;
        let mut u = false;
        let mut outers = Vec::new();
        if !fact_cut_params(
            h,
            root,
            path,
            sh,
            fact_relid,
            sf_rels,
            &mut outers,
            &mut p,
            &mut u,
        )? || (p && u)
            || (idx == 0 && (!p || u))
        {
            return Ok(false);
        }
        if u {
            unparam.push(path);
        } else if p {
            param.push(path);
        }
    }
    let lm = h.ext(RO_EXT_LIMIT_META, root, 0, 2, &[], &[], &mut [])?;
    let has_limit = lm[0] != 0;
    let has_any_pk = lm[1] != 0;
    if !unparam.is_empty() && has_limit && !limit_sorts_all(h, root, &unparam)? {
        return Ok(false);
    }
    if has_any_pk {
        for &s in &unparam {
            if !sorted_beaten(h, root, out, s, &param)? {
                return Ok(false);
            }
        }
    }
    Ok(!param.is_empty())
}

pub(crate) fn unparam_cut_safe<H: JoinHost>(
    h: &H,
    root: u64,
    out: u64,
    fact_relid: u32,
    elem_rels_bms: u64,
) -> Result<Option<(u32, u64)>, H::Error> {
    let paths = h.list_ptrs(h.pg(AggJoinOp::OwnPaths as u32, root, out, 0)?[0])?;
    if paths.is_empty() || cut_rels_of_path(h, root, paths[0])?.contains(fact_relid) {
        return Ok(None);
    }
    let mut unparam = Vec::new();
    let mut cut_paths = Vec::new();
    for &p in &paths {
        if !cut_rels_of_path(h, root, p)?.contains(fact_relid) {
            unparam.push(p);
        } else {
            cut_paths.push(p);
        }
    }
    let has_limit = h.ext(RO_EXT_LIMIT_META, root, 0, 2, &[], &[], &mut [])?[0] != 0;
    if has_limit && !limit_sorts_all(h, root, &cut_paths)? {
        return Ok(None);
    }
    for &p in &cut_paths {
        if !sorted_beaten(h, root, out, p, &unparam)? {
            return Ok(None);
        }
    }
    let om = h.ext(RO_EXT_OUT_PATHS_META, out, 0, 0, &[], &[], &mut [])?;
    let consider_par = om[2] != 0;
    let par_list = om[1];
    let mut cheapest_par = 0u64;
    if consider_par && par_list != 0 {
        let mut par_u = Vec::new();
        let mut par_cut = Vec::new();
        for p in h.list_ptrs(par_list)? {
            if h.pg(AggJoinOp::PathHasCustom as u32, p, 1, 0)?[0] == 0 {
                if cheapest_par == 0
                    || (h.pg(AggJoinOp::ComparePathCosts as u32, p, cheapest_par, 0)?[0] as i64) < 0
                {
                    cheapest_par = p;
                }
                if !cut_rels_of_path(h, root, p)?.contains(fact_relid) {
                    par_u.push(p);
                } else {
                    par_cut.push(p);
                }
            }
        }
        if cheapest_par != 0 && cut_rels_of_path(h, root, cheapest_par)?.contains(fact_relid) {
            return Ok(None);
        }
        if has_limit && !limit_sorts_all(h, root, &par_cut)? {
            return Ok(None);
        }
        for &p in &par_cut {
            if h.path_info(p)?.has_pathkeys && !sorted_beaten(h, root, out, p, &par_u)? {
                return Ok(None);
            }
        }
    }
    let unparam_list = h.list_make_ptrs(&unparam)?;
    let r = h.ext(
        RO_EXT_EMPTY_PATHS_DIMS,
        root,
        unparam_list,
        fact_relid as i32,
        &[cheapest_par, elem_rels_bms],
        &[],
        &mut [],
    )?;
    Ok(Some((r[0] as u32, r[1])))
}
