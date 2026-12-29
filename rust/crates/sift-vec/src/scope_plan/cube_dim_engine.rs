//! Safe-Rust planner engines for `src/agg/scope/list_cube.c` and
//! `src/agg/scope/dim_expr.c`.

use crate::scope_plan::ScopeHost;

use crate::scope_plan::AGG_AVG;
use crate::scope_plan::AGG_COUNT;
use crate::scope_plan::AGG_COUNT_STAR;
use crate::scope_plan::AGG_MAX;
use crate::scope_plan::AGG_MIN;
use crate::scope_plan::AGG_SUM;
use crate::scope_plan::LAYOUT_LC_STR_CAP;
use crate::scope_plan::LC_FLT_EQ;
use crate::scope_plan::LC_FLT_IS_NOT_NULL;
use crate::scope_plan::LC_FLT_IS_NULL;
use crate::scope_plan::LC_FLT_NE;
use crate::scope_plan::MAX_LC_FILTERS;
use crate::scope_plan::OID_INT8;
use crate::scope_plan::OID_TEXT;
use crate::scope_plan::OID_TEXTARRAY;
use crate::scope_plan::SE_CHECK_INTERRUPTS;
use crate::scope_plan::SE_COLL_DET;
use crate::scope_plan::SE_COLL_IS_DET;
use crate::scope_plan::SE_CONTAIN_VOLATILE;
use crate::scope_plan::SE_EXPR_MAY_RAISE;
use crate::scope_plan::SE_NODE_COLLS_DET;
use crate::scope_plan::SE_OPCODE;
use crate::scope_plan::SE_RETURNS_SET;
use crate::scope_plan::SN_AGGREF;
use crate::scope_plan::SN_FUNCEXPR;
use crate::scope_plan::SN_NULLTEST;
use crate::scope_plan::SN_OPEXPR;
use crate::scope_plan::SN_PARAM;
use crate::scope_plan::SN_RESTRICTINFO;
use crate::scope_plan::SN_TLE;
use crate::scope_plan::ST_AGGREF;
use crate::scope_plan::ST_ALT_SUBPLAN;
use crate::scope_plan::ST_ARRAYEXPR;
use crate::scope_plan::ST_CONST;
use crate::scope_plan::ST_CURRENTOF;
use crate::scope_plan::ST_FUNCEXPR;
use crate::scope_plan::ST_GROUPINGFUNC;
use crate::scope_plan::ST_INT_OID_XID_LIST;
use crate::scope_plan::ST_NEXTVALUE;
use crate::scope_plan::ST_NULLTEST;
use crate::scope_plan::ST_OPEXPR;
use crate::scope_plan::ST_PARAM;
use crate::scope_plan::ST_PHV;
use crate::scope_plan::ST_QUERY;
use crate::scope_plan::ST_SUBLINK;
use crate::scope_plan::ST_SUBPLAN;
use crate::scope_plan::ST_SUBSCRIPTING;
use crate::scope_plan::ST_VAR;
use crate::scope_plan::ST_WINDOWFUNC;
use crate::scope_plan::ScopeHostExt;

const F_TEXTEQ: u32 = 67;
const F_TEXTNE: u32 = 157;
const F_JSONB_EXTRACT_PATH: u32 = 3217;
const F_JSONB_OBJECT_FIELD: u32 = 3478;

const SN_ARRAYEXPR: i32 = 18;

/// Pure path key validation matching `map_path_key_ok` in `src/agg/scope/dim_expr.c`.
pub fn map_path_key_ok(ks: &[u8], object_only: bool) -> bool {
    for &b in ks {
        if matches!(b, b'.' | b'[' | b']' | b'*' | b'#') {
            return false;
        }
    }
    if !object_only {
        return true;
    }
    let idx = ks
        .iter()
        .position(|&b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c))
        .unwrap_or(ks.len());
    if idx >= ks.len() {
        return true;
    }
    !matches!(ks[idx], b' ' | b'+' | b'-' | b'0'..=b'9')
}

/// Pure list-cube column path suffix match: checks `leaf_path == "{want_path}.{cname}"`.
pub fn lc_path_matches_col(leaf_path: &[u8], want_path: &[u8], cname: &[u8]) -> bool {
    let plen = want_path.len();
    leaf_path.len() == plen + 1 + cname.len()
        && &leaf_path[..plen] == want_path
        && leaf_path[plen] == b'.'
        && &leaf_path[plen + 1..] == cname
}

/// Pure list-cube group slot assignment (`sift_agg_scope_list_cube_group`).
pub fn lc_assign_group_slot(group_strs: &mut [u8], ngroup_strs: &mut u8, sidx: u8) -> Option<i32> {
    let n = usize::from(*ngroup_strs);
    for (i, &g) in group_strs.iter().take(n).enumerate() {
        if g == sidx {
            return Some(i as i32);
        }
    }
    if n >= LAYOUT_LC_STR_CAP || n >= group_strs.len() {
        return None;
    }
    group_strs[n] = sidx;
    *ngroup_strs = (n + 1) as u8;
    Some(n as i32)
}

/// Pure list-cube output column lookup (`sift_agg_scope_list_cube_out_col`).
pub fn lc_find_or_add_out_col(
    group_strs: &mut [u8],
    ngroup_strs: &mut u8,
    filters: &[(u8, u8, u8)], // (str_idx, op, is_where)
    sidx: u8,
) -> i32 {
    let n = usize::from(*ngroup_strs);
    for (i, &g) in group_strs.iter().take(n).enumerate() {
        if g == sidx {
            return i as i32;
        }
    }
    for &(f_sidx, f_op, f_where) in filters {
        if f_where != 0
            && f_op == LC_FLT_EQ
            && f_sidx == sidx
            && n < LAYOUT_LC_STR_CAP
            && n < group_strs.len()
        {
            group_strs[n] = sidx;
            *ngroup_strs = (n + 1) as u8;
            return n as i32;
        }
    }
    -1
}

#[derive(Debug)]
pub struct LcFinalizeFlagsOkArgs {
    pub has_dim_usage: bool,
    pub by_member: bool,
    pub has_distinct_agg: bool,
    pub nlookups: i32,
    pub nbin_bands: i32,
    pub nperiods: i32,
    pub nkey_rel_groups: i32,
    pub month_shifted: bool,
    pub map_each: bool,
    pub windows_whole: bool,
}
/// Pure list-cube finalization flag check (`sift_agg_scope_list_cube_finalize`).
pub const fn lc_finalize_flags_ok(
    LcFinalizeFlagsOkArgs {
        has_dim_usage,
        by_member,
        has_distinct_agg,
        nlookups,
        nbin_bands,
        nperiods,
        nkey_rel_groups,
        month_shifted,
        map_each,
        windows_whole: _,
    }: LcFinalizeFlagsOkArgs,
) -> bool {
    !has_dim_usage
        && !by_member
        && !has_distinct_agg
        && nlookups == 0
        && nbin_bands == 0
        && nperiods == 0
        && nkey_rel_groups == 0
        && !month_shifted
        && !map_each
}

/// List-cube extension opcodes (`ext_cb`).
pub(crate) const LC_TRY_REL_FN: u32 = 100;
pub(crate) const LC_TRY_PAIR: u32 = 101;
pub(crate) const LC_VAR_COL: u32 = 102;
pub(crate) const LC_ADD_FILTER: u32 = 103;
pub(crate) const LC_PREPARE_CTX: u32 = 104;
pub(crate) const LC_AGG_KIND: u32 = 105;

/// Matches `sift_agg_scope_try_list_cube` in `src/agg/scope/list_cube.c`.
pub fn run_try_list_cube<H: ScopeHost>(
    h: &H,
    root: u64,
    rels: u64,
    folded: u32,
) -> Result<bool, H::Error> {
    if h.sbms_count(rels)? != 3 {
        return Ok(false);
    }
    let mut lc_rel = 0u64;
    let mut r = -1i32;
    loop {
        r = h.sbms_next(rels, r)?;
        if r < 0 {
            break;
        }
        let rel = h.srel(root, 100 + r)?[0];
        if h.ext0(LC_TRY_REL_FN, root, rel, 0)?[0] != 0 {
            if lc_rel != 0 {
                return Ok(false);
            }
            lc_rel = rel;
        }
    }
    if lc_rel == 0 || h.ext0(LC_TRY_REL_FN, root, lc_rel, 1)?[0] == 0 {
        return Ok(false);
    }
    let jlen = h.srel(root, 2)?[0] as i32;
    if jlen > 1 + i32::from(folded != 0) {
        return Ok(false);
    }
    let lc_relid = h.srel(lc_rel, 0)?[0] as i32;
    let no_lc = h.sbms_del(h.sbms_copy(rels)?, lc_relid)?;
    let a = h.sbms_next(no_lc, -1)?;
    let b = h.sbms_next(no_lc, a)?;
    for swap in 0..2 {
        let f_rti = if swap != 0 { b } else { a };
        let p_rti = if swap != 0 { a } else { b };
        if h.ext(LC_TRY_PAIR, lc_rel, 0, 0, &[], &[f_rti, p_rti], &mut [])?[0] != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Matches `compile_lc_pred` in `src/agg/scope/list_cube.c`.
pub fn run_compile_lc_pred_pub<H: ScopeHost>(
    h: &H,
    p: u64,
    pred: u64,
    is_where: bool,
) -> Result<Option<i32>, H::Error> {
    run_compile_lc_pred(h, p, pred, is_where)
}

pub(crate) fn run_compile_lc_pred<H: ScopeHost>(
    h: &H,
    p: u64,
    pred: u64,
    is_where: bool,
) -> Result<Option<i32>, H::Error> {
    let (tag, n) = h.strip_relabel(pred)?;
    if n == 0 {
        return Ok(None);
    }
    let nflt = h.ext0(LC_VAR_COL, p, 0, 2)?[0] as usize;
    if nflt >= MAX_LC_FILTERS {
        return Ok(None);
    }
    if tag == ST_NULLTEST {
        let nt = h.snode(n, SN_NULLTEST)?;
        if nt[2] != 0 {
            return Ok(None);
        }
        let sr = h.ext0(LC_VAR_COL, p, nt[0], 0)?;
        if sr[0] == 0 {
            return Ok(None);
        }
        let op = if nt[1] == 0 {
            LC_FLT_IS_NULL
        } else {
            LC_FLT_IS_NOT_NULL
        };
        let fidx = h.ext(
            LC_ADD_FILTER,
            p,
            0,
            i32::from(is_where),
            &[],
            &[sr[1] as i32, i32::from(op)],
            &mut [],
        )?[0] as i32;
        return Ok(Some(fidx));
    }
    if tag == ST_OPEXPR {
        let op = h.snode(n, SN_OPEXPR)?;
        let args = op[0];
        let incoll = (op[3] >> 32) as u32;
        if h.slist_len(args)? != 2 {
            return Ok(None);
        }
        if incoll != 0 && !h.sexpr_bool(SE_COLL_IS_DET, u64::from(incoll), 0)? {
            return Ok(None);
        }
        let opcode = h.sexpr_u64(SE_OPCODE, op[1], 0)? as u32;
        if opcode != F_TEXTEQ && opcode != F_TEXTNE {
            return Ok(None);
        }
        let (ltag, lhs) = h.strip_relabel(h.slist_nth(args, 0)?)?;
        let (rtag, rhs) = h.strip_relabel(h.slist_nth(args, 1)?)?;
        let ls = h.ext0(LC_VAR_COL, p, lhs, 0)?;
        let rs = h.ext0(LC_VAR_COL, p, rhs, 0)?;
        let (sidx, cnode) = if ls[0] != 0 && rtag == ST_CONST {
            (ls[1] as i32, rhs)
        } else if rs[0] != 0 && ltag == ST_CONST {
            (rs[1] as i32, lhs)
        } else {
            return Ok(None);
        };
        let ci = h.sconst(cnode)?;
        if ci[0] != 0 || ci[1] as u32 != OID_TEXT {
            return Ok(None);
        }
        let fop = if opcode == F_TEXTEQ {
            LC_FLT_EQ
        } else {
            LC_FLT_NE
        };
        let fidx = h.ext(
            LC_ADD_FILTER,
            p,
            cnode,
            i32::from(is_where),
            &[],
            &[sidx, i32::from(fop)],
            &mut [],
        )?[0] as i32;
        return Ok(Some(fidx));
    }
    Ok(None)
}

/// Matches `sift_agg_scope_list_cube_prepare` WHERE-clause loop + schema check.
pub fn run_lc_prepare_where<H: ScopeHost>(h: &H, p: u64) -> Result<bool, H::Error> {
    let ctx = h.ext0(LC_PREPARE_CTX, p, 0, 0)?;
    if ctx[0] == 0 {
        return Ok(false);
    }
    let br = ctx[1];
    let n = h.slist_len(br)?;
    for i in 0..n {
        let ri = h.snode(h.slist_nth(br, i)?, SN_RESTRICTINFO)?;
        if ri[1] != 0 || run_compile_lc_pred(h, p, ri[0], true)?.is_none() {
            return Ok(false);
        }
    }
    let _ = h.ext0(LC_PREPARE_CTX, p, 0, 1)?;
    Ok(true)
}

/// Result of [`run_lc_agg`]: `(kind, attno, arg_typid, fclause)`.
pub(crate) type LcAggOut = (i32, i32, u32, i32);

/// Matches `sift_agg_scope_list_cube_agg` returning `(kind, attno, arg_typid, fclause)`.
pub fn run_lc_agg<H: ScopeHost>(h: &H, p: u64, a: u64) -> Result<Option<LcAggOut>, H::Error> {
    let flags = h.ext0(LC_VAR_COL, p, 0, 3)?[0];
    if flags == 0 {
        return Ok(None);
    }
    let af = h.snode(a, SN_AGGREF)?;
    let args = af[0];
    let aggfilter = af[1];
    // af[3] bit 0: aggdistinct != NIL, bit 1: aggorder != NIL, bit 2: aggstar
    if (af[3] & 3) != 0 {
        return Ok(None);
    }
    let mut fclause = 0i32;
    if aggfilter != 0 {
        let Some(fidx) = run_compile_lc_pred(h, p, aggfilter, false)? else {
            return Ok(None);
        };
        fclause = 1 + fidx;
    }
    if (af[3] & 4) != 0 {
        return Ok(Some((AGG_COUNT_STAR, -1, OID_INT8, fclause)));
    }
    if h.slist_len(args)? != 1 {
        return Ok(None);
    }
    let ak = h.ext0(LC_AGG_KIND, a, 0, 0)?;
    if ak[0] == 0 {
        return Ok(None);
    }
    let kind = ak[1] as i32;
    if kind != AGG_COUNT && kind != AGG_SUM && kind != AGG_AVG && kind != AGG_MIN && kind != AGG_MAX
    {
        return Ok(None);
    }
    let arg = h.snode(h.slist_nth(args, 0)?, SN_TLE)?[0];
    if kind == AGG_COUNT {
        let sr = h.ext0(LC_VAR_COL, p, arg, 0)?;
        if sr[0] != 0 {
            return Ok(Some((AGG_COUNT, 100 + sr[1] as i32, OID_TEXT, fclause)));
        }
    }
    let vr = h.ext0(LC_VAR_COL, p, arg, 1)?;
    if vr[0] != 0 {
        let arg_ty = h.sexpr_type(arg)?.0;
        return Ok(Some((kind, vr[1] as i32, arg_ty, fclause)));
    }
    Ok(None)
}

/// Dim-expr extension opcodes (`ext_cb`).
pub(crate) const DE_MATCH_DIM_REF: u32 = 200;
pub(crate) const DE_SUBPLAN_OK: u32 = 201;
pub const DE_WALK_EXPR_NODE: u32 = 202;
pub(crate) const DE_MAP_TEXT_CONST: u32 = 203;
pub(crate) const DE_EXTRACT_TEXTARRAY: u32 = 204;
pub(crate) const DE_DOC_CHAIN: u32 = 205;
pub(crate) const DE_LCONS_STR: u32 = 206;

#[derive(Debug, Clone, Copy)]
struct DimRefEntry {
    dim: i32,
    typid: u32,
    typmod: i32,
    collid: u32,
}

/// Stateful validator for `derived_dim_walk` (`src/agg/scope/dim_expr.c`).
#[derive(Debug, Default)]
pub struct DerivedDimState {
    refs: Vec<DimRefEntry>,
    pub dim_mask: u32,
    pub subparams: Vec<i32>,
    pub bad: bool,
}

impl DerivedDimState {
    /// Checks and records one matched scalar dim ref `(dim, typid, typmod, collid)`.
    pub fn record_ref(&mut self, dim: i32, typid: u32, typmod: i32, collid: u32) -> bool {
        if !(0..32).contains(&dim) {
            self.bad = true;
            return false;
        }
        for r in &self.refs {
            if r.dim == dim {
                if r.typid != typid || r.typmod != typmod || r.collid != collid {
                    self.bad = true;
                    return false;
                }
                return true;
            }
        }
        if self.refs.len() >= 32 {
            self.bad = true;
            return false;
        }
        self.refs.push(DimRefEntry {
            dim,
            typid,
            typmod,
            collid,
        });
        self.dim_mask |= 1u32 << dim;
        true
    }

    /// Returns `(first_dim, dim_mask)` if valid and non-empty.
    pub fn finish(&self) -> Option<(i32, u32)> {
        if self.bad || self.refs.is_empty() {
            None
        } else {
            Some((self.refs[0].dim, self.dim_mask))
        }
    }
}

/// Evaluates one AST node inside `derived_dim_walk`.
///
/// Returns `0` = stop (bad), `1` = stop (leaf ok / matched dim ref), `2` = recurse children,
/// `3` = push subplan params & recurse, `4` = walk alternative subplan chosen in `out_node`.
pub fn derived_dim_visit_node<H: ScopeHost>(
    h: &H,
    p: u64,
    root: u64,
    n: u64,
    st: &mut DerivedDimState,
) -> Result<(u8, u64), H::Error> {
    if n == 0 || st.bad {
        return Ok((u8::from(!st.bad), 0));
    }
    let _ = h.sexpr_u64(SE_CHECK_INTERRUPTS, 0, 0)?;
    let tag = h.stag(n)?;
    if tag == ST_INT_OID_XID_LIST {
        return Ok((1, 0));
    }
    if !h.sexpr_bool(SE_NODE_COLLS_DET, n, 0)? {
        st.bad = true;
        return Ok((0, 0));
    }
    if tag == ST_VAR || tag == ST_OPEXPR || tag == ST_FUNCEXPR {
        let mr = h.ext0(DE_MATCH_DIM_REF, p, n, 0)?;
        if mr[0] != 0 {
            let dim = mr[1] as i32;
            let typid = (mr[2] & 0xFFFF_FFFF) as u32;
            let typmod = (mr[2] >> 32) as i32;
            let collid = mr[3] as u32;
            if !h.sexpr_bool(SE_COLL_DET, u64::from(collid), 0)? {
                // match_dim_ref returned false; fall through
            } else {
                let ok = st.record_ref(dim, typid, typmod, collid);
                return Ok((u8::from(ok), 0));
            }
        }
    }
    match tag {
        ST_VAR | ST_AGGREF | ST_WINDOWFUNC | ST_GROUPINGFUNC | ST_PHV | ST_SUBLINK
        | ST_CURRENTOF | ST_NEXTVALUE | ST_QUERY => {
            st.bad = true;
            Ok((0, 0))
        }
        ST_PARAM => {
            let pi = h.snode(n, SN_PARAM)?;
            // PARAM_EXTERN == 0, PARAM_EXEC == 1
            if pi[0] == 0 {
                return Ok((1, 0));
            }
            if pi[0] != 1 || !st.subparams.contains(&(pi[1] as i32)) {
                st.bad = true;
                return Ok((0, 0));
            }
            Ok((1, 0))
        }
        ST_SUBPLAN | ST_ALT_SUBPLAN => {
            let is_alt = tag == ST_ALT_SUBPLAN;
            let r = h.ext0(DE_SUBPLAN_OK, root, n, i32::from(is_alt))?;
            if r[0] == 0 {
                st.bad = true;
                return Ok((0, 0));
            }
            Ok(if is_alt { (4, r[0]) } else { (3, r[1]) })
        }
        _ => Ok((2, 0)),
    }
}

/// Pre-check for `sift_agg_scope_derived_dim_match`.
pub fn run_derived_dim_precheck<H: ScopeHost>(h: &H, root: u64, g: u64) -> Result<bool, H::Error> {
    if g == 0 {
        return Ok(false);
    }
    Ok(!h.sexpr_bool(SE_RETURNS_SET, g, 0)?
        && !h.sexpr_bool(SE_CONTAIN_VOLATILE, g, 0)?
        && !h.sexpr_bool(SE_EXPR_MAY_RAISE, root, g)?)
}

/// Matches `sift_agg_scope_map_arg_chain` in `src/agg/scope/dim_expr.c`.
pub fn run_map_arg_chain<H: ScopeHost>(h: &H, mut e: u64) -> Result<(u64, u64), H::Error> {
    let mut path = 0u64;
    loop {
        let (tag, cur) = h.strip_relabel(e)?;
        e = cur;
        if e == 0 {
            break;
        }
        if tag == ST_OPEXPR || tag == ST_FUNCEXPR {
            let (fn_oid, args) = if tag == ST_OPEXPR {
                let op = h.snode(e, SN_OPEXPR)?;
                (h.sexpr_u64(SE_OPCODE, op[1], 0)? as u32, op[0])
            } else {
                let fe = h.snode(e, SN_FUNCEXPR)?;
                (fe[1] as u32, fe[0])
            };
            if h.slist_len(args)? != 2 {
                return Ok((0, 0));
            }
            let a1 = h.slist_nth(args, 1)?;
            if fn_oid == F_JSONB_OBJECT_FIELD {
                let ks = h.ext0(DE_MAP_TEXT_CONST, a1, 0, 0)?;
                if ks[0] == 0 {
                    return Ok((0, 0));
                }
                path = h.ext0(DE_LCONS_STR, ks[1], path, 0)?[0];
            } else if fn_oid == F_JSONB_EXTRACT_PATH {
                let (atag, a_in) = h.strip_relabel(a1)?;
                let mut seg = 0u64;
                if atag == ST_ARRAYEXPR {
                    let elems = h.snode(a_in, SN_ARRAYEXPR)?[0];
                    let ne = h.slist_len(elems)?;
                    for i in 0..ne {
                        let ks = h.ext0(DE_MAP_TEXT_CONST, h.slist_nth(elems, i)?, 1, 0)?;
                        if ks[0] == 0 {
                            return Ok((0, 0));
                        }
                        seg = h.ext0(DE_LCONS_STR, ks[1], seg, 1)?[0];
                    }
                } else if atag == ST_CONST {
                    let ci = h.sconst(a_in)?;
                    if ci[0] != 0 || ci[1] as u32 != OID_TEXTARRAY {
                        return Ok((0, 0));
                    }
                    let er = h.ext0(DE_EXTRACT_TEXTARRAY, a_in, 0, 0)?;
                    if er[0] == 0 {
                        return Ok((0, 0));
                    }
                    seg = er[1];
                } else {
                    return Ok((0, 0));
                }
                path = h.slist_concat(seg, path)?;
            } else {
                return Ok((0, 0));
            }
            e = h.slist_nth(args, 0)?;
            continue;
        }
        if tag == ST_SUBSCRIPTING {
            let dc = h.ext0(DE_DOC_CHAIN, e, 0, 0)?;
            if dc[0] == 0 {
                return Ok((0, 0));
            }
            let full = h.slist_concat(dc[1], path)?;
            return Ok((dc[0], full));
        }
        break;
    }
    if e == 0 || h.stag(e)? != ST_VAR || h.svar(e)?[2] != 0 {
        return Ok((0, 0));
    }
    Ok((e, path))
}
