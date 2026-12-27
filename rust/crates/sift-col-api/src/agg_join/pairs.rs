//! Pure-Rust logic for `src/agg/join/pairs.c`:
//! pair column resolution, placeholder analysis, residual/split/ON seeding,
//! custom-path detection, path-tree raise analysis, blocking checks, and index-key matching.

use crate::agg_join::host::AggJoinOp;
use crate::agg_join::host::JoinHost;
use crate::agg_join::host::NTAG_AGGREF;
use crate::agg_join::host::NTAG_AND;
use crate::agg_join::host::NTAG_CASE;
use crate::agg_join::host::NTAG_COALESCE;
use crate::agg_join::host::NTAG_COERCE_IO;
use crate::agg_join::host::NTAG_CONST;
use crate::agg_join::host::NTAG_FUNCEXPR;
use crate::agg_join::host::NTAG_JSONEXPR;
use crate::agg_join::host::NTAG_LIST;
use crate::agg_join::host::NTAG_MINMAX;
use crate::agg_join::host::NTAG_NULLIF;
use crate::agg_join::host::NTAG_NULLTEST;
use crate::agg_join::host::NTAG_OPEXPR;
use crate::agg_join::host::NTAG_OR;
use crate::agg_join::host::NTAG_PARAM;
use crate::agg_join::host::NTAG_PHV;
use crate::agg_join::host::NTAG_RELABEL;
use crate::agg_join::host::NTAG_ROWCOMPARE;
use crate::agg_join::host::NTAG_SUBLINK;
use crate::agg_join::host::NTAG_SUBPLAN;
use crate::agg_join::host::NTAG_VAR;
use crate::agg_join::host::NTAG_WINDOWFUNC;
use crate::agg_join::host::PTAG_AGG;
use crate::agg_join::host::PTAG_APPEND;
use crate::agg_join::host::PTAG_CUSTOM;
use crate::agg_join::host::PTAG_LIMIT;
use crate::agg_join::host::PTAG_LOCK_ROWS;
use crate::agg_join::host::PTAG_MEMOIZE;
use crate::agg_join::host::PTAG_MERGE_APPEND;
use crate::agg_join::host::PTAG_MODIFY_TABLE;
use crate::agg_join::host::PTAG_NEST;
use crate::agg_join::host::PTAG_PROJ;
use crate::agg_join::host::PTAG_REC_UNION;
use crate::agg_join::host::PTAG_SETOP;
use crate::agg_join::host::PTAG_SORT;
use crate::agg_join::host::PTAG_SUBQUERY;
use crate::agg_join::host::PTAG_UNIQUE;
use crate::agg_join::host::RelSet;
use crate::agg_join::host::star_preserves_dim;
use crate::agg_join::rels::path_raises_lookup;
use crate::agg_join::rels::path_raises_store;
use crate::agg_join::rels::search_quals_raise;

// Module-local ext ops for pairs.c
pub(crate) const PR_EXT_PAIR_COL_CHECK: u32 = 180;
pub(crate) const PR_EXT_PAIR_VAR_HELPERS: u32 = 181;
pub(crate) const PR_EXT_NULL_ON_NULL: u32 = 182;
pub(crate) const PR_EXT_PHV_INFO: u32 = 183;
pub(crate) const PR_EXT_EC_PHVS: u32 = 184;
pub(crate) const PR_EXT_SEED_COND: u32 = 185;
pub(crate) const PR_EXT_SEED_SPLIT: u32 = 186;
pub(crate) const PR_EXT_IS_SIP_PATH: u32 = 187;
pub(crate) const PR_EXT_PATH_RAISE_META: u32 = 188;
pub(crate) const PR_EXT_BLOCK_META: u32 = 189;
pub(crate) const PR_EXT_REL_INDEX_KEY: u32 = 190;
pub(crate) const PR_EXT_PAIR_EXPR_RUN: u32 = 191;

/// Action codes returned by `pair_var_step` to C's lightweight `expression_tree_mutator` bridge.
pub(crate) const PV_ACT_RETURN_NODE: u32 = 0;
pub(crate) const PV_ACT_FAIL: u32 = 1;
pub(crate) const PV_ACT_RETURN_REPL: u32 = 2;
pub(crate) const PV_ACT_RECURSE_SUB: u32 = 3;
pub(crate) const PV_ACT_RECURSE_REPL: u32 = 4;
pub(crate) const PV_ACT_RECURSE_SHORT: u32 = 5;
pub(crate) const PV_ACT_RECURSE_STD: u32 = 6;

pub(crate) fn null_on_null<H: JoinHost>(h: &H, e: u64) -> Result<bool, H::Error> {
    if h.node_tag(e)? == NTAG_NULLIF {
        let oi = h.pg(crate::agg_join::host::AggJoinOp::OpexprInfo as u32, e, 0, 0)?;
        let lhs = oi[2];
        let rhs = oi[3];
        let rhs_nonstrict = h.ext(PR_EXT_NULL_ON_NULL, rhs, 1, 0, &[], &[], &mut [])?[0] != 0;
        return Ok(null_on_null(h, lhs)? && !rhs_nonstrict);
    }
    Ok(h.ext(PR_EXT_NULL_ON_NULL, e, 0, 0, &[], &[], &mut [])?[0] != 0)
}

pub fn column_free_safe<H: JoinHost>(h: &H, n: u64) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(true);
    }
    match h.node_tag(n)? {
        NTAG_RELABEL => {
            let arg = h.pg(AggJoinOp::WalkExprChildren as u32, n, 1, 0)?[0];
            column_free_safe(h, arg)
        }
        NTAG_LIST => {
            for e in h.list_ptrs(n)? {
                if !column_free_safe(h, e)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        NTAG_CONST => Ok(true),
        NTAG_PARAM => {
            // PARAM_EXTERN == 0
            Ok(h.pg(AggJoinOp::ParamInfo as u32, n, 0, 0)?[0] == 0)
        }
        _ => Ok(false),
    }
}

pub(crate) fn raises_without_columns<H: JoinHost>(h: &H, n: u64) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(false);
    }
    if h.pg(AggJoinOp::ContainVar as u32, n, 0, 0)?[0] == 0 {
        return Ok(!column_free_safe(h, n)?);
    }
    let ch = h.pg(AggJoinOp::WalkExprChildren as u32, n, 0, 0)?[0];
    for c in h.list_ptrs(ch)? {
        if raises_without_columns(h, c)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn placeholder_is_expr<H: JoinHost>(
    h: &H,
    root: u64,
    phv: u64,
) -> Result<bool, H::Error> {
    let info = h.ext(PR_EXT_PHV_INFO, root, phv, 0, &[], &[], &mut [])?;
    let phexpr = info[0];
    let phlevelsup = info[1];
    let eval_at_bms = info[2];
    if phlevelsup != 0 {
        return Ok(false);
    }
    let vars = h.pull_varnos(root, phexpr)?;
    if vars.is_empty() {
        return Ok(false);
    }
    let eval_at = h.bms_read(eval_at_bms)?;
    if !vars.is_subset(&eval_at) {
        return Ok(false);
    }
    Ok(null_on_null(h, phexpr)?
        && !raises_without_columns(h, phexpr)?
        && h.pg(AggJoinOp::ContainVolatile as u32, phexpr, 0, 0)?[0] == 0
        && h.pg(AggJoinOp::ContainSubplans as u32, phexpr, 0, 0)?[0] == 0)
}

fn opaque_placeholder<H: JoinHost>(h: &H, root: u64, n: u64) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(false);
    }
    if h.node_tag(n)? == NTAG_PHV && !placeholder_is_expr(h, root, n)? {
        return Ok(true);
    }
    let ch = h.pg(AggJoinOp::WalkExprChildren as u32, n, 0, 0)?[0];
    for c in h.list_ptrs(ch)? {
        if opaque_placeholder(h, root, c)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn join_placeholder_in_quals<H: JoinHost>(
    h: &H,
    root: u64,
    base_bms: u64,
) -> Result<bool, H::Error> {
    let ec_info = h.ext(PR_EXT_EC_PHVS, root, 0, 0, &[], &[], &mut [])?;
    if ec_info[0] == 0 {
        return Ok(false);
    }
    let base = h.bms_read(base_bms)?;
    for r in base.members() {
        let rel = h.pg(AggJoinOp::RootRel as u32, root, 0, r as i32)?[0];
        if rel == 0 {
            continue;
        }
        let bri = h.pg(AggJoinOp::RelInfo as u32, rel, 0, 0)?[2];
        let jinfo = h.pg(AggJoinOp::RelsJoininfo as u32, rel, 0, 0)?[0];
        for list in [bri, jinfo] {
            for ri in h.list_ptrs(list)? {
                let cl = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[0];
                if opaque_placeholder(h, root, cl)? {
                    return Ok(true);
                }
            }
        }
    }
    let em_list = ec_info[1];
    for expr in h.list_ptrs(em_list)? {
        if opaque_placeholder(h, root, expr)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Evaluates a single AST node visit inside `pair_var` (called by C's mutator bridge).
pub(crate) fn pair_var_step<H: JoinHost>(
    h: &H,
    plan: u64,
    root: u64,
    n: u64,
    in_sub: i32,
    in_short: i32,
) -> Result<(u32, u64), H::Error> {
    if n == 0 {
        return Ok((PV_ACT_RETURN_NODE, n));
    }
    let tag = h.node_tag(n)?;
    if tag == NTAG_SUBPLAN && h.ext(PR_EXT_PAIR_VAR_HELPERS, root, n, 0, &[], &[], &mut [])?[0] != 0
    {
        return Ok((PV_ACT_RECURSE_SUB, n));
    }
    if tag == NTAG_PARAM && in_sub > 0 {
        return Ok((PV_ACT_RETURN_NODE, n));
    }
    if tag == NTAG_PHV && placeholder_is_expr(h, root, n)? {
        let phexpr = h.ext(PR_EXT_PHV_INFO, root, n, 0, &[], &[], &mut [])?[0];
        return Ok((PV_ACT_RECURSE_REPL, phexpr));
    }
    let below_join = h.ext(PR_EXT_PAIR_VAR_HELPERS, plan, n, 1, &[], &[], &mut [])?[0] != 0;
    if below_join {
        let nv = try_pair_column(h, plan, n, in_short)?;
        if nv != 0 {
            return Ok((PV_ACT_RETURN_REPL, nv));
        }
    }
    if matches!(
        tag,
        NTAG_PHV | NTAG_PARAM | NTAG_SUBLINK | NTAG_SUBPLAN | NTAG_AGGREF | NTAG_WINDOWFUNC
    ) {
        return Ok((PV_ACT_FAIL, n));
    }
    if tag == NTAG_NULLTEST {
        let repl = h.ext(PR_EXT_PAIR_VAR_HELPERS, plan, n, 2, &[], &[], &mut [])?[0];
        if repl != 0 {
            return Ok((PV_ACT_RECURSE_REPL, repl));
        }
    }
    let nv = try_pair_column(h, plan, n, in_short)?;
    if nv != 0 {
        return Ok((PV_ACT_RETURN_REPL, nv));
    }
    if matches!(
        tag,
        NTAG_CASE
            | NTAG_COALESCE
            | NTAG_MINMAX
            | NTAG_ROWCOMPARE
            | NTAG_JSONEXPR
            | NTAG_AND
            | NTAG_OR
    ) {
        return Ok((PV_ACT_RECURSE_SHORT, n));
    }
    if tag != NTAG_VAR {
        return Ok((PV_ACT_RECURSE_STD, n));
    }
    Ok((PV_ACT_FAIL, n))
}

fn try_pair_column<H: JoinHost>(h: &H, plan: u64, n: u64, in_short: i32) -> Result<u64, H::Error> {
    let r = h.ext(PR_EXT_PAIR_COL_CHECK, plan, n, in_short, &[], &[], &mut [])?;
    let src = r[0];
    let fl = r[1];
    let each_read = (fl & 1) != 0;
    let phv_below = ((fl >> 1) & 1) != 0;
    let may_raise = ((fl >> 2) & 1) != 0;
    let stag = h.node_tag(src)?;
    if stag != NTAG_VAR
        && !phv_below
        && !each_read
        && (!matches!(stag, NTAG_FUNCEXPR | NTAG_OPEXPR | NTAG_COERCE_IO)
            || h.pg(AggJoinOp::ContainVar as u32, src, 0, 0)?[0] == 0)
    {
        return Ok(0);
    }
    if in_short > 0 && stag != NTAG_VAR && !phv_below && may_raise {
        return Ok(0);
    }
    Ok(h.ext(PR_EXT_PAIR_COL_CHECK, plan, n, -1, &[src], &[], &mut [])?[0])
}

fn seed_conditions<H: JoinHost>(
    h: &H,
    plan: u64,
    root: u64,
    quals: u64,
    target_dim: i32,
) -> Result<bool, H::Error> {
    if quals == 0 {
        return Ok(true);
    }
    let ordered = h.ext(PR_EXT_SEED_COND, root, quals, 0, &[], &[], &mut [])?[0];
    for ri in h.list_ptrs(ordered)? {
        let cl = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[0];
        if h.pg(AggJoinOp::ContainVolatile as u32, cl, 0, 0)?[0] != 0 {
            return Ok(false);
        }
        let e = h.ext(PR_EXT_PAIR_EXPR_RUN, plan, cl, 0, &[], &[], &mut [])?[0];
        if e == 0 {
            return Ok(false);
        }
        let _ = h.ext(PR_EXT_SEED_COND, plan, e, target_dim + 2, &[], &[], &mut [])?;
    }
    Ok(true)
}

fn cond_level(dim_rels: &[RelSet], cl_rels: &RelSet, lateral: &RelSet) -> usize {
    let mut level = 0usize;
    for (d, dr) in dim_rels.iter().enumerate() {
        if cl_rels.overlaps(dr) {
            level = d + 1;
        }
    }
    if cl_rels.overlaps(lateral) {
        dim_rels.len() + 1
    } else {
        level
    }
}

pub(crate) fn seed_resid<H: JoinHost>(
    h: &H,
    plan: u64,
    root: u64,
    sh: u64,
) -> Result<bool, H::Error> {
    let hdr = h.shape_hdr(sh)?;
    let mut dim_rels = Vec::with_capacity(hdr.nd);
    let mut preserves_any = false;
    for d in 0..hdr.nd {
        let jd = h.shape_dim(sh, d)?;
        preserves_any |= star_preserves_dim(jd.mode);
        dim_rels.push(h.bms_read(jd.rels_bms)?);
    }
    if preserves_any {
        if !seed_conditions(h, plan, root, hdr.resid_list, -1)? {
            return Ok(false);
        }
    } else {
        let mut lateral = if hdr.elem_ptr != 0 {
            let nest_bms = h.ext(PR_EXT_SEED_SPLIT, sh, 0, 0, &[], &[], &mut [])?[0];
            let mut l = h.bms_read(nest_bms)?;
            l.insert(hdr.elem_relid);
            l
        } else {
            RelSet::empty()
        };
        let _ = &mut lateral;
        let resid = h.list_ptrs(hdr.resid_list)?;
        let mut buckets: Vec<Vec<u64>> = vec![Vec::new(); hdr.nd + 2];
        for ri in resid {
            let cl_bms = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[2];
            let cl_rels = h.bms_read(cl_bms)?;
            let lvl = cond_level(&dim_rels, &cl_rels, &lateral);
            buckets[lvl].push(ri);
        }
        for bucket in &buckets {
            if !bucket.is_empty() {
                let list = h.list_make_ptrs(bucket)?;
                if !seed_conditions(h, plan, root, list, -1)? {
                    return Ok(false);
                }
            }
        }
    }
    for sx in h.list_ptrs(hdr.splits_list)? {
        if h.ext(PR_EXT_SEED_SPLIT, plan, sx, 1, &[], &[], &mut [])?[0] == 0 {
            return Ok(false);
        }
    }
    let on_nd = if hdr.has_test_dims { hdr.nmain } else { hdr.nd };
    for d in 0..on_nd {
        let on_list = h.shape_dim(sh, d)?.on_list;
        if !seed_conditions(h, plan, root, on_list, d as i32)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn has_custom_path<H: JoinHost>(
    h: &H,
    p: u64,
    allow_sip: bool,
) -> Result<bool, H::Error> {
    if p == 0 {
        return Ok(false);
    }
    let pi = h.path_info(p)?;
    if pi.tag == PTAG_CUSTOM {
        if !allow_sip {
            return Ok(true);
        }
        return Ok(h.ext(PR_EXT_IS_SIP_PATH, p, 0, 0, &[], &[], &mut [])?[0] == 0);
    }
    let inp = h.path_whole_input(p)?;
    if inp != 0 {
        return has_custom_path(h, inp, allow_sip);
    }
    match pi.tag {
        PTAG_LIMIT | PTAG_MEMOIZE | PTAG_LOCK_ROWS | PTAG_MODIFY_TABLE => {
            has_custom_path(h, pi.subpath_or_list, allow_sip)
        }
        PTAG_SETOP
        | PTAG_REC_UNION
        | PTAG_NEST
        | crate::agg_join::host::PTAG_HASH
        | crate::agg_join::host::PTAG_MERGE => {
            let ch = h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?;
            Ok(has_custom_path(h, ch[0], allow_sip)? || has_custom_path(h, ch[1], allow_sip)?)
        }
        PTAG_APPEND | PTAG_MERGE_APPEND => {
            any_append_child(h, p, |sub| has_custom_path(h, sub, allow_sip))
        }
        _ => Ok(false),
    }
}

fn any_append_child<H: JoinHost>(
    h: &H,
    p: u64,
    mut f: impl FnMut(u64) -> Result<bool, H::Error>,
) -> Result<bool, H::Error> {
    for sub in h.list_ptrs(h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?[0])? {
        if f(sub)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn target_raises<H: JoinHost>(h: &H, root: u64, pt: u64) -> Result<bool, H::Error> {
    if pt == 0 {
        return Ok(false);
    }
    let exprs = h.ext(PR_EXT_PATH_RAISE_META, pt, 0, 0, &[], &[], &mut [])?[0];
    Ok(exprs != 0 && h.pg(AggJoinOp::ExprRaises as u32, root, exprs, 0)?[0] != 0)
}

fn path_tree_raises_uncached<H: JoinHost>(h: &H, root: u64, p: u64) -> Result<bool, H::Error> {
    let meta = h.ext(PR_EXT_PATH_RAISE_META, p, 1, 0, &[], &[], &mut [])?;
    let ppi_clauses = meta[0];
    let pt = meta[1];
    if (ppi_clauses != 0 && h.pg(AggJoinOp::RinfosRaise as u32, root, ppi_clauses, 0)?[0] != 0)
        || target_raises(h, root, pt)?
    {
        return Ok(true);
    }
    let pi = h.path_info(p)?;
    match pi.tag {
        PTAG_NEST | crate::agg_join::host::PTAG_HASH | crate::agg_join::host::PTAG_MERGE => {
            let jri = h.pg(AggJoinOp::PathJoinInfo as u32, p, 0, 0)?[1];
            if h.pg(AggJoinOp::RinfosRaise as u32, root, jri, 0)?[0] != 0 {
                return Ok(true);
            }
            let ch = h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?;
            Ok(path_tree_raises(h, root, ch[0])? || path_tree_raises(h, root, ch[1])?)
        }
        PTAG_APPEND | PTAG_MERGE_APPEND => {
            any_append_child(h, p, |sub| path_tree_raises(h, root, sub))
        }
        PTAG_LIMIT | PTAG_MEMOIZE => path_tree_raises(h, root, pi.subpath_or_list),
        _ => {
            let inp = h.path_whole_input(p)?;
            if inp != 0 {
                path_tree_raises(h, root, inp)
            } else {
                Ok(false)
            }
        }
    }
}

pub(crate) fn path_tree_raises<H: JoinHost>(h: &H, root: u64, p: u64) -> Result<bool, H::Error> {
    if p == 0 {
        return Ok(false);
    }
    let pt = h.ext(PR_EXT_PATH_RAISE_META, p, 1, 0, &[], &[], &mut [])?[1];
    if let Some(cached) = path_raises_lookup(h, root, p, pt)? {
        return Ok(cached);
    }
    let raises = path_tree_raises_uncached(h, root, p)?;
    path_raises_store(h, root, p, pt, raises)?;
    Ok(raises)
}

fn path_base_raises<H: JoinHost>(
    h: &H,
    root: u64,
    p: u64,
    root_quals_raise: bool,
) -> Result<bool, H::Error> {
    let rels_bms = h.pg(crate::agg_join::host::AggJoinOp::PathRelids as u32, p, 0, 0)?[0];
    if !root_quals_raise {
        let rels = h.bms_read(rels_bms)?;
        let all_base = h.bms_read(h.pg(AggJoinOp::RootInfo as u32, root, 0, 0)?[0])?;
        if rels.is_subset(&all_base) {
            return Ok(false);
        }
    }
    Ok(h.pg(AggJoinOp::DimQualsRaise as u32, root, rels_bms, 0)?[0] != 0)
}

pub(crate) fn path_raises<H: JoinHost>(
    h: &H,
    root: u64,
    p: u64,
    joinquals: u64,
) -> Result<bool, H::Error> {
    if h.pg(AggJoinOp::RinfosRaise as u32, root, joinquals, 0)?[0] != 0 {
        return Ok(true);
    }
    if p == 0 {
        return Ok(false);
    }
    Ok(path_base_raises(h, root, p, true)? || path_tree_raises(h, root, p)?)
}

pub(crate) fn search_paths_raise<H: JoinHost>(
    h: &H,
    root: u64,
    join_rels_bms: u64,
    outer: u64,
    inner: u64,
    joinquals: u64,
) -> Result<bool, H::Error> {
    let root_quals_raise = search_quals_raise(h, root)?;
    if root_quals_raise {
        let all_base = h.bms_read(h.pg(AggJoinOp::RootInfo as u32, root, 0, 0)?[0])?;
        let jrels = h.bms_read(join_rels_bms)?;
        if !all_base.difference(&jrels).is_empty() {
            return Ok(true);
        }
    }
    Ok(
        h.pg(AggJoinOp::RinfosRaise as u32, root, joinquals, 0)?[0] != 0
            || path_base_raises(h, root, outer, root_quals_raise)?
            || path_tree_raises(h, root, outer)?
            || path_base_raises(h, root, inner, root_quals_raise)?
            || path_tree_raises(h, root, inner)?,
    )
}

pub(crate) fn need_block<H: JoinHost>(h: &H, root: u64) -> Result<bool, H::Error> {
    Ok(h.ext(PR_EXT_BLOCK_META, root, 0, 0, &[], &[], &mut [])?[0] != 0)
}

pub(crate) fn whole_input_block<H: JoinHost>(
    h: &H,
    root: u64,
    p: u64,
    need_blk: bool,
) -> Result<bool, H::Error> {
    let pi = h.path_info(p)?;
    let bm = h.ext(PR_EXT_BLOCK_META, root, p, pi.tag as i32, &[], &[], &mut [])?;
    match pi.tag {
        PTAG_SORT => Ok(bm[0] != 0 || target_raises(h, root, bm[1])?),
        PTAG_AGG => {
            let self_raises = bm[0] != 0 || target_raises(h, root, bm[1])?;
            let hash_or_plain = bm[2] != 0;
            Ok(if hash_or_plain && !self_raises {
                false
            } else {
                need_blk || self_raises
            })
        }
        PTAG_UNIQUE => {
            if bm[2] != 0 {
                Ok(bm[0] != 0 || target_raises(h, root, bm[1])?)
            } else {
                Ok(need_blk)
            }
        }
        PTAG_PROJ => Ok(need_blk || target_raises(h, root, bm[1])?),
        _ => Ok(need_blk),
    }
}

pub(crate) fn subquery_blocking<H: JoinHost>(h: &H, root: u64, p: u64) -> Result<bool, H::Error> {
    let pi = h.path_info(p)?;
    if pi.tag != PTAG_SUBQUERY {
        return Ok(false);
    }
    let meta = h.ext(PR_EXT_BLOCK_META, root, p, 100, &[], &[], &mut [])?;
    let subroot = meta[0];
    let parent_bri = meta[1];
    let pt = meta[2];
    let mut sub = meta[3];
    if subroot == 0
        || h.pg(AggJoinOp::RinfosRaise as u32, root, parent_bri, 0)?[0] != 0
        || target_raises(h, root, pt)?
    {
        return Ok(false);
    }
    while sub != 0 && h.path_info(sub)?.tag == PTAG_PROJ {
        let spt = h.ext(PR_EXT_PATH_RAISE_META, sub, 1, 0, &[], &[], &mut [])?[1];
        if target_raises(h, subroot, spt)? {
            return Ok(false);
        }
        sub = h.path_whole_input(sub)?;
    }
    if sub != 0 && h.path_info(sub)?.tag == PTAG_LIMIT {
        let lm = h.ext(PR_EXT_BLOCK_META, subroot, sub, 101, &[], &[], &mut [])?;
        if lm[0] != 0 {
            return Ok(false);
        }
        sub = lm[1];
    }
    if sub == 0 {
        return Ok(false);
    }
    let spi = h.path_info(sub)?;
    if spi.tag == PTAG_SORT {
        return Ok(true);
    }
    if spi.tag == PTAG_CUSTOM {
        return Ok(h.ext(PR_EXT_BLOCK_META, subroot, sub, 102, &[], &[], &mut [])?[0] != 0);
    }
    Ok(false)
}

pub(crate) fn rel_index_key<H: JoinHost>(
    h: &H,
    root: u64,
    rel: u64,
    e: u64,
) -> Result<bool, H::Error> {
    Ok(h.ext(PR_EXT_REL_INDEX_KEY, root, rel, 0, &[e], &[], &mut [])?[0] != 0)
}
