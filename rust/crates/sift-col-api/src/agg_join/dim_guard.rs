//! Pure-Rust logic for `src/agg/join/dim_guard.c`:
//! guard-path selection, VALUES/CTE/function provably-non-empty analysis,
//! non-NULL expression proofs, and built-in equality checks.

use crate::agg_join::host::AggJoinOp;
use crate::agg_join::host::JoinHost;
use crate::agg_join::host::NTAG_CONST;
use crate::agg_join::host::NTAG_FUNCEXPR;
use crate::agg_join::host::NTAG_OPEXPR;
use crate::agg_join::host::NTAG_VAR;
use crate::agg_join::host::OID_RANGE_CONTAINS_ELEM_OP;
use crate::agg_join::host::OID_RANGE_ELEM_CONTAINED_OP;
use crate::agg_join::host::PTAG_HASH;
use crate::agg_join::host::PTAG_MERGE;
use crate::agg_join::host::PTAG_NEST;
use crate::agg_join::host::RelSet;
use crate::agg_join::host::finish_fractional_paths;
use crate::agg_join::host::scan_best_paths;
use crate::agg_join::host::star_period;
use sift_abi::pg::FIRST_NORMAL_OID;

// Module-local ext ops for dim_guard.c
pub(crate) const DG_EXT_GUARD_PATHS_META: u32 = 280;
pub(crate) const DG_EXT_FOLD_CONST: u32 = 281;
pub(crate) const DG_EXT_VALUES_META: u32 = 282;
pub(crate) const DG_EXT_EXPR_META: u32 = 283;
pub(crate) const DG_EXT_EQ_BUILTIN_META: u32 = 284;
pub(crate) const DG_EXT_NEST_META: u32 = 285;
pub(crate) const DG_EXT_STRICT_COVER_CALL: u32 = 286;
pub(crate) const DG_EXT_GUARD_TREE_META: u32 = 287;
pub(crate) const DG_EXT_EVAL_GUARDS: u32 = 288;

#[derive(Clone, Default)]
struct ValuesSrc {
    rti: u32,
    queries: Vec<u64>,
    values_lists: u64,
}

#[derive(Clone, Default)]
pub(crate) struct GuardDimInfo {
    pub rels: RelSet,
    pub rels_bms: u64,
    pub mode: u32,
    pub has_on: bool,
    pub nkeys: usize,
    pub keys: Vec<u64>,
    pub null_safe: u32,
}

pub(crate) fn guard_paths<H: JoinHost>(h: &H, root: u64, out: u64) -> Result<u64, H::Error> {
    let gm = h.ext(DG_EXT_GUARD_PATHS_META, root, out, 0, &[], &[], &mut [])?;
    let pathlist = gm[0];
    let has_limit = gm[1] != 0;
    let enable_sort = gm[2] != 0;

    let (total, startup, mut sorted) = scan_best_paths(h, pathlist, false, |host, a, b| {
        Ok(host.ext(DG_EXT_GUARD_PATHS_META, a, b, 1, &[], &[], &mut [])?[0] as i64)
    })?;
    if total == 0 {
        return Ok(0);
    }
    if !has_limit {
        if enable_sort && !sorted.is_empty() {
            let sort_cost_bits =
                h.ext(DG_EXT_GUARD_PATHS_META, root, total, 2, &[], &[], &mut [])?[0];
            let mut keep = Vec::new();
            for p in sorted {
                if h.ext(
                    DG_EXT_GUARD_PATHS_META,
                    p,
                    total,
                    3,
                    &[sort_cost_bits],
                    &[],
                    &mut [],
                )?[0]
                    != 0
                {
                    keep.push(p);
                }
            }
            sorted = keep;
        }
        let mut res = Vec::with_capacity(1 + sorted.len());
        res.push(total);
        res.extend(sorted);
        return h.list_make_ptrs(&res);
    }
    let frac_bits = h.ext(DG_EXT_GUARD_PATHS_META, root, total, 4, &[], &[], &mut [])?[0];
    finish_fractional_paths(h, pathlist, false, total, startup, sorted, |host, a, b| {
        Ok(host.ext(DG_EXT_GUARD_PATHS_META, a, b, 5, &[frac_bits], &[], &mut [])?[0] as i64)
    })
}

fn const_non_null<H: JoinHost>(h: &H, n: u64) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(false);
    }
    if h.node_tag(n)? == NTAG_CONST {
        return Ok(h.ext(DG_EXT_FOLD_CONST, n, 0, 0, &[], &[], &mut [])?[0] != 0);
    }
    if h.pg(AggJoinOp::ContainVar as u32, n, 0, 0)?[0] != 0
        || h.pg(AggJoinOp::ContainVolatile as u32, n, 0, 0)?[0] != 0
    {
        return Ok(false);
    }
    Ok(h.ext(DG_EXT_FOLD_CONST, n, 1, 0, &[], &[], &mut [])?[0] != 0)
}

fn row_non_null<H: JoinHost>(h: &H, row: u64) -> Result<bool, H::Error> {
    let cells = h.list_ptrs(row)?;
    if cells.is_empty() {
        return Ok(false);
    }
    for cell in cells {
        if !const_non_null(h, cell)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn values_rows_ok<H: JoinHost>(h: &H, vlist: u64, need_any_row: bool) -> Result<bool, H::Error> {
    if vlist == 0 {
        return Ok(false);
    }
    if need_any_row {
        return Ok(true);
    }
    for row in h.list_ptrs(vlist)? {
        if row_non_null(h, row)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn query_values_src<H: JoinHost>(
    h: &H,
    q: u64,
    need_any_row: bool,
    src: &mut ValuesSrc,
) -> Result<bool, H::Error> {
    let qm = h.ext(
        DG_EXT_VALUES_META,
        q,
        0,
        src.queries.len() as i32,
        &[],
        &[],
        &mut [],
    )?;
    if qm[0] == 0 {
        return Ok(false);
    }
    let tlist = qm[1];
    let vrte_kind = (qm[2] & 0xff) as u32;
    let vrte_bad = ((qm[2] >> 8) & 1) != 0;
    let vrte_payload = qm[3];
    if !need_any_row {
        for expr in h.list_ptrs(tlist)? {
            if h.node_tag(expr)? != NTAG_VAR && !const_non_null(h, expr)? {
                return Ok(false);
            }
        }
    }
    src.queries.push(q);
    if vrte_bad {
        return Ok(false);
    }
    if vrte_kind == crate::agg_join::host::RTE_KIND_SUBQUERY {
        return query_values_src(h, vrte_payload, need_any_row, src);
    }
    if vrte_kind != crate::agg_join::host::RTE_KIND_VALUES || vrte_payload == 0 {
        return Ok(false);
    }
    src.values_lists = vrte_payload;
    values_rows_ok(h, vrte_payload, need_any_row)
}

fn values_src_of<H: JoinHost>(
    h: &H,
    root: u64,
    rels: &RelSet,
    need_any_row: bool,
    src: &mut ValuesSrc,
) -> Result<bool, H::Error> {
    let Some(rti) = rels.singleton_member() else {
        return Ok(false);
    };
    let rm = h.ext(
        DG_EXT_VALUES_META,
        root,
        0,
        -(rti as i32) - 1,
        &[],
        &[],
        &mut [],
    )?;
    let kind = rm[0] as u32;
    let payload = rm[1];
    *src = ValuesSrc {
        rti,
        queries: Vec::new(),
        values_lists: 0,
    };
    match kind {
        1 => {
            src.values_lists = payload;
            values_rows_ok(h, payload, need_any_row)
        }
        2 => query_values_src(h, payload, need_any_row, src),
        _ => Ok(false),
    }
}

pub(crate) fn dim_provably_non_empty<H: JoinHost>(
    h: &H,
    root: u64,
    rels_bms: u64,
    need_any_row: bool,
) -> Result<bool, H::Error> {
    let rels = h.bms_read(rels_bms)?;
    let mut src = ValuesSrc::default();
    let mut ok = values_src_of(h, root, &rels, need_any_row, &mut src)?;
    if !ok && !need_any_row && src.queries.is_empty() {
        let _ = values_src_of(h, root, &rels, true, &mut src)?;
    }
    if !ok && let Some(&last_q) = src.queries.last() {
        let sm = h.ext(DG_EXT_VALUES_META, last_q, 1, 0, &[], &[], &mut [])?;
        let series_ok = sm[0] != 0;
        let expr = sm[1];
        ok = series_ok
            && (need_any_row
                || (expr != 0 && (h.node_tag(expr)? == NTAG_VAR || const_non_null(h, expr)?)));
    }
    if !ok && let Some(rti) = rels.singleton_member() {
        ok = h.ext(DG_EXT_VALUES_META, root, 2, rti as i32, &[], &[], &mut [])?[0] != 0;
    }
    Ok(ok)
}

pub(crate) fn dim_expr_non_null<H: JoinHost>(
    h: &H,
    _root: u64,
    expr: u64,
    dim_rels: &RelSet,
) -> Result<bool, H::Error> {
    let s = h.pg(AggJoinOp::StripRelabel as u32, expr, 0, 0)?[0];
    if s == 0 {
        return Ok(false);
    }
    match h.node_tag(s)? {
        NTAG_CONST => Ok(h.ext(DG_EXT_FOLD_CONST, s, 0, 0, &[], &[], &mut [])?[0] != 0),
        NTAG_VAR => {
            let vi = h.pg(AggJoinOp::VarInfo as u32, s, 0, 0)?;
            let varno = (vi[0] & 0xffff_ffff) as u32;
            let attno = (vi[0] >> 32) as i32;
            let lvl = (vi[1] >> 32) as u32;
            let has_nulling = h.pg(AggJoinOp::VarInfo as u32, s, 1, 0)?[0] != 0;
            Ok(lvl == 0 && attno > 0 && !has_nulling && dim_rels.contains(varno))
        }
        NTAG_FUNCEXPR => {
            let fm = h.ext(DG_EXT_EXPR_META, s, 0, 0, &[], &[], &mut [])?;
            let kind = fm[0] as u8;
            if kind == 2 {
                dim_expr_non_null(h, _root, fm[1], dim_rels)
            } else {
                Ok(kind == 1)
            }
        }
        _ => Ok(h.ext(DG_EXT_EXPR_META, s, 1, 0, &[], &[], &mut [])?[0] != 0),
    }
}

pub(crate) fn eq_builtin_nonraising<H: JoinHost>(
    h: &H,
    root: u64,
    ri: u64,
    op: u64,
) -> Result<bool, H::Error> {
    let m = h.ext(DG_EXT_EQ_BUILTIN_META, root, ri, 0, &[op], &[], &mut [])?;
    if m[0] == 0 {
        return Ok(false);
    }
    let mlist = m[1];
    let lt = m[2];
    let rt = m[3];
    for opf in h.list_oids(mlist)? {
        if opf >= FIRST_NORMAL_OID
            || h.ext(
                DG_EXT_EQ_BUILTIN_META,
                opf as u64,
                lt,
                1,
                &[rt],
                &[],
                &mut [],
            )?[0]
                != 0
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn split_dim_op_args<H: JoinHost>(
    h: &H,
    root: u64,
    ri: u64,
    o_rels: &RelSet,
) -> Result<Option<(u64, u64)>, H::Error> {
    let cl = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[0];
    if h.node_tag(cl)? != NTAG_OPEXPR {
        return Ok(None);
    }
    let oi = h.pg(AggJoinOp::OpexprInfo as u32, cl, 0, 0)?;
    if (oi[1] & 0xffff_ffff) != 2 {
        return Ok(None);
    }
    let lv = h.pull_varnos(root, oi[2])?;
    let rv = h.pull_varnos(root, oi[3])?;
    if !lv.is_empty() && lv.is_subset(o_rels) && !rv.overlaps(o_rels) {
        Ok(Some((oi[2], oi[3])))
    } else if !rv.is_empty() && rv.is_subset(o_rels) && !lv.overlaps(o_rels) {
        Ok(Some((oi[3], oi[2])))
    } else {
        Ok(None)
    }
}

fn bare_dim_var<H: JoinHost>(h: &H, n: u64, o_rels: &RelSet) -> Result<bool, H::Error> {
    let s = h.pg(AggJoinOp::StripRelabel as u32, n, 0, 0)?[0];
    if s == 0 || h.node_tag(s)? != NTAG_VAR {
        return Ok(false);
    }
    let vi = h.pg(AggJoinOp::VarInfo as u32, s, 0, 0)?;
    Ok((vi[1] >> 32) == 0 && o_rels.contains((vi[0] & 0xffff_ffff) as u32))
}

fn nest_dim_provably_non_empty<H: JoinHost>(
    h: &H,
    root: u64,
    jri_list: u64,
    src: &ValuesSrc,
    o_rels: &RelSet,
) -> Result<bool, H::Error> {
    let mut range_exprs = Vec::new();
    let mut fact_args = Vec::new();
    let mut dim_args = Vec::new();
    let mut fg: Vec<u32> = Vec::new();
    let mut eoids: Vec<u32> = Vec::new();
    let mut bfl: Vec<u8> = Vec::new();

    for ri in h.list_ptrs(jri_list)? {
        let cl_rels = h.bms_read(h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[2])?;
        if !cl_rels.overlaps(o_rels) {
            continue;
        }
        let Some((dim_arg, fact_arg)) = split_dim_op_args(h, root, ri, o_rels)? else {
            return Ok(false);
        };
        let cl = h.pg(AggJoinOp::RinfoInfo as u32, ri, 0, 0)?[0];
        let oi = h.pg(AggJoinOp::OpexprInfo as u32, cl, 0, 0)?;
        let opno = oi[0] as u32;
        if opno == OID_RANGE_ELEM_CONTAINED_OP || opno == OID_RANGE_CONTAINS_ELEM_OP {
            if !bare_dim_var(h, dim_arg, o_rels)? {
                return Ok(false);
            }
            range_exprs.push(dim_arg);
            continue;
        }
        let ftype = h.pg(AggJoinOp::ExprType as u32, fact_arg, 0, 0)?[0] as u32;
        let dtype = h.pg(AggJoinOp::ExprType as u32, dim_arg, 0, 0)?[0] as u32;
        let bf = h.ext(
            DG_EXT_NEST_META,
            opno as u64,
            ftype as u64,
            i32::from(dim_arg == oi[2]),
            &[dtype as u64],
            &[],
            &mut [],
        )?[0] as i64;
        if bf >= 0 {
            if dim_args.len() >= 8
                || h.pg(AggJoinOp::ContainVolatile as u32, dim_arg, 0, 0)?[0] != 0
            {
                return Ok(false);
            }
            let mut grp = dim_args.len() as u32;
            for (k, &fa) in fact_args.iter().enumerate() {
                if h.pg_equal(fa, fact_arg)? {
                    grp = fg[k];
                    break;
                }
            }
            fact_args.push(fact_arg);
            dim_args.push(dim_arg);
            fg.push(grp);
            eoids.push(ftype);
            bfl.push(bf as u8);
        } else if !bare_dim_var(h, dim_arg, o_rels)? {
            return Ok(false);
        }
    }
    if range_exprs.is_empty() && dim_args.is_empty() {
        return Ok(true);
    }
    for row in h.list_ptrs(src.values_lists)? {
        if !row_non_null(h, row)? {
            continue;
        }
        let mut row_ok = true;
        for &re in &range_exprs {
            if h.ext(
                DG_EXT_NEST_META,
                row,
                re,
                10,
                &src.queries,
                &[src.rti as i32],
                &mut [],
            )?[0]
                == 0
            {
                row_ok = false;
                break;
            }
        }
        if !row_ok {
            continue;
        }
        if dim_args.is_empty() {
            return Ok(true);
        }
        let mut vals = Vec::with_capacity(dim_args.len());
        for (&da, &eo) in dim_args.iter().zip(eoids.iter()) {
            let fv = h.ext(
                DG_EXT_NEST_META,
                row,
                da,
                11,
                &src.queries,
                &[src.rti as i32, eo as i32],
                &mut [],
            )?;
            if fv[0] == 0 {
                row_ok = false;
                break;
            }
            vals.push(fv[1]);
        }
        if !row_ok {
            continue;
        }
        let mut meta_i32 = Vec::with_capacity(dim_args.len() * 2);
        for (&g, &eo) in fg.iter().zip(eoids.iter()) {
            meta_i32.push(g as i32);
            meta_i32.push(eo as i32);
        }
        let mut bfl_io = bfl.clone();
        if h.ext(
            DG_EXT_NEST_META,
            dim_args.len() as u64,
            0,
            12,
            &vals,
            &meta_i32,
            &mut bfl_io,
        )?[0]
            != 0
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn join_dim_provably_non_empty<H: JoinHost>(
    h: &H,
    root: u64,
    jp: u64,
    o_rels_bms: u64,
) -> Result<bool, H::Error> {
    let o_rels = h.bms_read(o_rels_bms)?;
    let mut src = ValuesSrc::default();
    if !values_src_of(h, root, &o_rels, false, &mut src)? {
        return Ok(false);
    }
    let pi = h.path_info(jp)?;
    if pi.tag == PTAG_HASH || pi.tag == PTAG_MERGE {
        let cl_list = h.ext(
            DG_EXT_GUARD_TREE_META,
            jp,
            0,
            if pi.tag == PTAG_HASH { 1 } else { 2 },
            &[],
            &[],
            &mut [],
        )?[0];
        let clauses = h.list_ptrs(cl_list)?;
        if clauses.is_empty() {
            return Ok(false);
        }
        for ri in clauses {
            let Some((da, _)) = split_dim_op_args(h, root, ri, &o_rels)? else {
                return Ok(false);
            };
            if !bare_dim_var(h, da, &o_rels)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if pi.tag != PTAG_NEST {
        return Ok(false);
    }
    let jri = h.pg(AggJoinOp::PathJoinInfo as u32, jp, 0, 0)?[1];
    nest_dim_provably_non_empty(h, root, jri, &src, &o_rels)
}

pub(crate) fn load_join_dim_info<H: JoinHost>(
    h: &H,
    jd_ptr: u64,
) -> Result<GuardDimInfo, H::Error> {
    let gm = h.ext(DG_EXT_GUARD_TREE_META, jd_ptr, 0, 300, &[], &[], &mut [])?;
    let rels_bms = gm[0];
    let nkeys = ((gm[1] >> 16) & 0xff) as usize;
    let mut keys = Vec::with_capacity(nkeys);
    for k in 0..nkeys {
        keys.push(
            h.ext(
                DG_EXT_GUARD_TREE_META,
                jd_ptr,
                k as u64,
                301,
                &[],
                &[],
                &mut [],
            )?[0],
        );
    }
    Ok(GuardDimInfo {
        rels: h.bms_read(rels_bms)?,
        rels_bms,
        mode: (gm[1] & 0xff) as u32,
        has_on: ((gm[1] >> 8) & 1) != 0,
        nkeys,
        keys,
        null_safe: (gm[1] >> 32) as u32,
    })
}

pub(crate) fn shape_dim_provably_non_empty<H: JoinHost>(
    h: &H,
    root: u64,
    jd_ptr: u64,
) -> Result<bool, H::Error> {
    let gd = load_join_dim_info(h, jd_ptr)?;
    let mut src = ValuesSrc::default();
    if !values_src_of(h, root, &gd.rels, false, &mut src)? {
        return Ok(false);
    }
    if !star_period(gd.mode) {
        for (k, &key) in gd.keys.iter().enumerate() {
            if ((gd.null_safe >> k) & 1) == 0 && key == 0 {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let expr = gd.keys.first().copied().unwrap_or(0);
    if expr == 0 {
        return Ok(false);
    }
    for row in h.list_ptrs(src.values_lists)? {
        if row_non_null(h, row)?
            && h.ext(
                DG_EXT_NEST_META,
                row,
                expr,
                10,
                &src.queries,
                &[src.rti as i32],
                &mut [],
            )?[0]
                != 0
        {
            return Ok(true);
        }
    }
    Ok(false)
}
