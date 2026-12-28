//! Safe-Rust row Top-N output binding and cost/planning engine for
//! `src/agg/plan/rows_out.c` and `src/agg/plan/topn_rows.c`.

use super::host::*;

/// Extension ops in `rows_out.c` / `topn_rows.c`.
pub(crate) const RT_EXT_OP: u32 = 1;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum RowsTopnOp {
    WindowAggref = 1,
    TotalOut = 2,
    ScoreOut = 3,
    DimOut = 4,
    StoreOut = 5,
    SortKeyOut = 6,
    IsScore = 7,
    RowsPlanMeta = 8,
    PushOut = 9,
    StripJsonCasts = 10,
    PlannedRaise = 11,
    OutputLate = 12,
    ReadsInOrder = 13,
    QuietMeta = 14,
}

// PG FrameOption bits (from nodes/parsenodes.h)
const PT_FRAME_RANGE: u64 = 0x00002;
const PT_FRAME_START_UNBOUNDED_PRECEDING: u64 = 0x00020;
const PT_FRAME_END_UNBOUNDED_FOLLOWING: u64 = 0x00100;
const PT_FRAME_END_CURRENT_ROW: u64 = 0x00400;
const PT_FRAME_EXCLUSION: u64 = 0x38000;

/// Pure-Rust check whether a `WindowClause` frames the entire result set.
#[inline]
pub const fn window_is_whole_set(
    has_partition: bool,
    has_order: bool,
    has_start_off: bool,
    has_end_off: bool,
    frame_options: u64,
) -> bool {
    let to_end = (frame_options & PT_FRAME_END_UNBOUNDED_FOLLOWING) != 0
        || ((frame_options & PT_FRAME_RANGE) != 0
            && (frame_options & PT_FRAME_END_CURRENT_ROW) != 0);
    !has_partition
        && !has_order
        && !has_start_off
        && !has_end_off
        && (frame_options & PT_FRAME_EXCLUSION) == 0
        && (frame_options & PT_FRAME_START_UNBOUNDED_PRECEDING) != 0
        && to_end
}

/// Pure-Rust row Top-N heap cost formula (`topn_rows.c:heap_cost`).
#[inline]
pub fn topn_heap_cost(worst_first: bool, cpu_operator_cost: f64, kept: f64, fed: f64) -> f64 {
    if worst_first {
        2.0 * cpu_operator_cost * fed * (2.0 * kept.max(1.0)).log2()
    } else {
        cpu_operator_cost * fed * (kept + 1.0).log2()
    }
}

/// Pure-Rust row Top-N kept/page/bound sizing (`topn_rows.c:rows_path`).
#[inline]
pub fn topn_rows_sizing(
    k: u32,
    offered: f64,
    offset_rows: f64,
    topk_ties: bool,
    est_groups: f64,
) -> (f64, f64, f64, f64) {
    let kf = f64::from(k);
    let bound = kf.min(offered);
    let (kept, tie_rows) = if !topk_ties {
        (bound, 0.0)
    } else {
        let tr = offered / est_groups.max(1.0);
        (offered.min(kf + tr), tr)
    };
    let page = (kf - offset_rows).max(1.0).min(offered);
    (bound, kept, page, tie_rows)
}

#[derive(Debug)]
pub struct TopnRowsPathPricesArgs {
    pub base_scan: f64,
    pub unnest_exists_cost: f64,
    pub key_share: f64,
    pub has_tests_no_dims: bool,
    pub order_cost: f64,
    pub sort_exprs_cost: f64,
    pub fetch_unit: f64,
    pub bound: f64,
    pub kept: f64,
    pub target_startup: f64,
    pub target_per_tuple: f64,
    pub cpu_tuple_cost: f64,
    pub winner_fetch_cost: f64,
    pub dims_startup: f64,
    pub dims_total: f64,
}
/// Pure-Rust row Top-N startup/total path pricing (`topn_rows.c:rows_path`).
#[inline]
pub fn topn_rows_path_prices(
    TopnRowsPathPricesArgs {
        base_scan,
        unnest_exists_cost,
        key_share,
        has_tests_no_dims,
        order_cost,
        sort_exprs_cost,
        fetch_unit,
        bound,
        kept,
        target_startup,
        target_per_tuple,
        cpu_tuple_cost,
        winner_fetch_cost,
        dims_startup,
        dims_total,
    }: TopnRowsPathPricesArgs,
) -> (f64, f64, f64) {
    let mut scan = base_scan;
    if has_tests_no_dims {
        scan += unnest_exists_cost * if key_share > 0.0 { key_share } else { 1.0 };
    }
    scan += order_cost + sort_exprs_cost + fetch_unit * (kept - bound) + target_startup;
    let startup = scan + dims_startup;
    let total = scan + (cpu_tuple_cost + target_per_tuple) * kept + winner_fetch_cost + dims_total;
    (scan, startup, total)
}

/// Pure-Rust incremental sort boundary-group floor adjustment (`topn_rows.c:rows_sorted`).
#[inline]
pub fn topn_incremental_sort_first_input(
    path_startup: f64,
    path_total: f64,
    path_rows: f64,
    tie_rows: f64,
) -> (f64, f64) {
    let first_rows = tie_rows.min(path_rows).max(1.0);
    let first_input = path_startup + (path_total - path_startup) * first_rows / path_rows.max(1.0);
    (first_rows, first_input)
}

fn collect_outs<H: PlanTailHost>(h: &H, n: u64, outs: &mut Vec<u64>) -> Result<(), H::Error> {
    if n == 0 {
        return Ok(());
    }
    match h.tag(n)? {
        PT_TAG_VAR | PT_TAG_WINFUNC | PT_TAG_PHV => {
            outs.push(n);
            Ok(())
        }
        _ => {
            if h.ext(RT_EXT_OP, n, 0, 0, RowsTopnOp::IsScore as i32, &[], &[])?[0] != 0 {
                outs.push(n);
                return Ok(());
            }
            for k in h.walk_children(n, 0, 0)? {
                collect_outs(h, k, outs)?;
            }
            Ok(())
        }
    }
}

/// Entrypoint for `sift_agg_rows_window_aggs`.
pub(crate) fn run_rows_window_aggs<H: PlanTailHost>(h: &H, n: u64) -> Result<u64, H::Error> {
    if n == 0 {
        return Ok(0);
    }
    if h.tag(n)? == PT_TAG_WINFUNC {
        return Ok(h.ext(
            RT_EXT_OP,
            n,
            0,
            0,
            RowsTopnOp::WindowAggref as i32,
            &[],
            &[],
        )?[0]);
    }
    let kids = h.walk_children(n, 1, 0)?;
    let mut out = Vec::with_capacity(kids.len());
    for k in kids {
        out.push(run_rows_window_aggs(h, k)?);
    }
    h.mutate_children(n, &out)
}

/// Entrypoint for `sift_agg_rows_outputs`.
pub(crate) fn run_rows_outputs<H: PlanTailHost>(h: &H) -> Result<bool, H::Error> {
    let meta = h.ext(
        RT_EXT_OP,
        0,
        0,
        0,
        RowsTopnOp::RowsPlanMeta as i32,
        &[],
        &[],
    )?;
    let (exprs, relid, rows_from_store, q) = (meta[0], meta[1] as u32, meta[2] != 0, meta[3]);
    let mut vars = Vec::new();
    collect_outs(h, exprs, &mut vars)?;
    let _ = h.ext(
        RT_EXT_OP,
        vars.len() as u64,
        0,
        0,
        RowsTopnOp::PushOut as i32,
        &[],
        &[0],
    )?;
    let wcs = h.list_collect(h.read_dependencies(q)?[1])?;
    let mut scan_tlist = 0u64;
    for n in vars {
        let entry = run_rows_window_aggs(h, n)?;
        if h.expr_tlist_member(entry, scan_tlist)? != 0 {
            continue;
        }
        let ok = match h.tag(n)? {
            PT_TAG_WINFUNC => {
                let wf = h.read_winfunc(n)?;
                let winref = wf[1] & 0xFFFF_FFFF;
                let mut whole = false;
                for &wc in &wcs {
                    let wi = h.read_window_clause(wc)?;
                    if (wi[0] & 0xFFFF_FFFF) == winref {
                        whole = window_is_whole_set(
                            wi[1] != 0,
                            wi[2] != 0,
                            (wi[3] & 1) != 0,
                            (wi[3] & 2) != 0,
                            wi[0] >> 32,
                        );
                        break;
                    }
                }
                h.ext(
                    RT_EXT_OP,
                    n,
                    u64::from(whole),
                    entry,
                    RowsTopnOp::TotalOut as i32,
                    &[],
                    &[],
                )?[0]
                    != 0
            }
            _ => {
                if h.ext(
                    RT_EXT_OP,
                    n,
                    entry,
                    0,
                    RowsTopnOp::ScoreOut as i32,
                    &[],
                    &[],
                )?[0]
                    != 0
                {
                    true
                } else if h.tag(n)? != PT_TAG_VAR {
                    false
                } else {
                    let v = h.var_info(n)?;
                    if v.varlevelsup != 0 {
                        false
                    } else if v.varno != relid {
                        h.ext(RT_EXT_OP, n, entry, 0, RowsTopnOp::DimOut as i32, &[], &[])?[0] != 0
                    } else if v.varattno <= 0 || v.has_nulling {
                        false
                    } else if rows_from_store {
                        h.ext(
                            RT_EXT_OP,
                            n,
                            entry,
                            0,
                            RowsTopnOp::StoreOut as i32,
                            &[],
                            &[],
                        )?[0]
                            != 0
                    } else if h.ext(
                        RT_EXT_OP,
                        n,
                        entry,
                        0,
                        RowsTopnOp::SortKeyOut as i32,
                        &[],
                        &[],
                    )?[0]
                        != 0
                    {
                        true
                    } else {
                        h.ext(
                            RT_EXT_OP,
                            entry,
                            0,
                            0,
                            RowsTopnOp::PushOut as i32,
                            &[],
                            &[1],
                        )?[0]
                            != 0
                    }
                }
            }
        };
        if !ok {
            return Ok(false);
        }
        scan_tlist = h.ext(RT_EXT_OP, 0, 0, 0, RowsTopnOp::PushOut as i32, &[], &[2])?[0];
    }
    Ok(scan_tlist != 0)
}

fn strip_score_null<H: PlanTailHost>(
    h: &H,
    n: u64,
    relid: u32,
    scored: bool,
) -> Result<Option<u64>, H::Error> {
    if scored
        && h.ext(
            RT_EXT_OP,
            n,
            relid as u64,
            1,
            RowsTopnOp::IsScore as i32,
            &[],
            &[],
        )?[0]
            != 0
    {
        return Ok(Some(h.build_const_null(
            PT_OID_FLOAT4 | (u64::from((-1i32) as u32) << 32),
            PT_OID_INVALID,
        )?));
    }
    Ok(None)
}

fn no_windows<H: PlanTailHost>(h: &H, n: u64, relid: u32, scored: bool) -> Result<u64, H::Error> {
    if n == 0 {
        return Ok(0);
    }
    if h.tag(n)? == PT_TAG_WINFUNC {
        return h.make_null_like(n);
    }
    if let Some(null) = strip_score_null(h, n, relid, scored)? {
        return Ok(null);
    }
    mutate_kids(h, n, 0, |k| no_windows(h, k, relid, scored))
}

fn row_part<H: PlanTailHost>(h: &H, n: u64, relid: u32, scored: bool) -> Result<u64, H::Error> {
    if n == 0 {
        return Ok(0);
    }
    let tag = h.tag(n)?;
    if tag == PT_TAG_SORT_GROUP {
        return h.copy_obj(n);
    }
    let branchy = match tag {
        PT_TAG_CASE | PT_TAG_COALESCE | PT_TAG_ROWCMP | PT_TAG_JSONEXPR => true,
        PT_TAG_BOOL => h.read_bool(n)?[0] != PT_BOOL_NOT,
        _ => false,
    };
    if branchy {
        return no_windows(h, n, relid, scored);
    }
    if tag == PT_TAG_SUBPLAN && h.read_subplan(n)?[3] != 0 {
        let te = h.read_subplan_test(n)?[0];
        return row_part(h, te, relid, scored);
    }
    if let Some(null) = strip_score_null(h, n, relid, scored)? {
        return Ok(null);
    }
    if tag == PT_TAG_WINFUNC
        || (!matches!(tag, PT_TAG_LIST | PT_TAG_TLE | PT_TAG_CONST)
            && h.expr_misc_contains(n)?[2] == 0)
    {
        return h.make_null_like(n);
    }
    mutate_kids(h, n, 0, |k| row_part(h, k, relid, scored))
}

fn row_raises<H: PlanTailHost>(
    h: &H,
    n: u64,
    relid: u32,
    scored: bool,
    has_offset: bool,
) -> Result<bool, H::Error> {
    let e = if has_offset {
        no_windows(h, n, relid, scored)?
    } else {
        row_part(h, n, relid, scored)?
    };
    let stripped = h.ext(
        RT_EXT_OP,
        e,
        0,
        0,
        RowsTopnOp::StripJsonCasts as i32,
        &[],
        &[],
    )?[0];
    Ok(h.ext(
        RT_EXT_OP,
        stripped,
        0,
        0,
        RowsTopnOp::PlannedRaise as i32,
        &[],
        &[],
    )?[0]
        != 0)
}

/// Entrypoint for `topn_rows.c:rows_quiet`.
pub(crate) fn run_rows_quiet<H: PlanTailHost>(h: &H) -> Result<(bool, bool), H::Error> {
    let m = h.ext(RT_EXT_OP, 0, 0, 0, RowsTopnOp::QuietMeta as i32, &[], &[])?;
    let (q, rinfos, flags, sorted_exprs) = (m[0], m[1], m[2], m[3]);
    let relid = (flags & 0xFFFF_FFFF) as u32;
    let scored = ((flags >> 32) & 1) != 0;
    let lead_simple = ((flags >> 33) & 1) != 0;
    let jexpr_row = ((flags >> 34) & 1) != 0;
    let ntopk = ((flags >> 40) & 0xFFFF) as usize;
    let qi = h.query_info(q)?;
    let has_offset = (qi.flags & PT_QF_HAS_OFFSET) != 0;
    let with_ties = (qi.flags & PT_QF_LIMIT_TIES) != 0;
    let mut clauses = 0u64;
    for ri in h.list_collect(rinfos)? {
        let info = h.read_rinfo(ri)?;
        if info[1] == 0 {
            let s = h.ext(
                RT_EXT_OP,
                info[0],
                0,
                0,
                RowsTopnOp::StripJsonCasts as i32,
                &[],
                &[],
            )?[0];
            clauses = h.lappend(clauses, s)?;
        }
    }
    let rinfos_raise = clauses != 0
        && h.ext(
            RT_EXT_OP,
            clauses,
            1,
            0,
            RowsTopnOp::PlannedRaise as i32,
            &[],
            &[],
        )?[0]
            != 0;
    let unbounded = rinfos_raise || row_raises(h, sorted_exprs, relid, scored, has_offset)?;
    let bounded = !unbounded && lead_simple;
    let sort_clause = h.read_ordering(q)?[1];
    let tied = h.list_copy_tail(sort_clause, ntopk)?;
    let mut raises = (unbounded
        && h.ext(
            RT_EXT_OP,
            0,
            0,
            0,
            RowsTopnOp::ReadsInOrder as i32,
            &[],
            &[],
        )?[0]
            != 0)
        || jexpr_row;
    let sc_list = h.list_collect(sort_clause)?;
    for te in h.list_collect(qi.target_list)? {
        let ti = h.tle_info(te)?;
        let mut key_sgc = 0u64;
        if ti.ressortgroupref != 0 {
            for &sgc in &sc_list {
                if h.read_sgc(sgc)?[0] as u32 == ti.ressortgroupref {
                    key_sgc = sgc;
                    break;
                }
            }
        }
        if unbounded && h.expr_has_winfunc(ti.expr)? != 0 {
            let s = h.ext(
                RT_EXT_OP,
                ti.expr,
                0,
                0,
                RowsTopnOp::StripJsonCasts as i32,
                &[],
                &[],
            )?[0];
            if h.ext(
                RT_EXT_OP,
                s,
                0,
                0,
                RowsTopnOp::PlannedRaise as i32,
                &[],
                &[],
            )?[0]
                != 0
            {
                raises = true;
            }
        }
        let check_row = if key_sgc != 0 {
            bounded || h.list_member_ptr(tied, key_sgc)?
        } else {
            has_offset
                || with_ties
                || h.ext(
                    RT_EXT_OP,
                    ti.expr,
                    0,
                    0,
                    RowsTopnOp::OutputLate as i32,
                    &[],
                    &[],
                )?[0]
                    == 0
        };
        if check_row && row_raises(h, ti.expr, relid, scored, has_offset)? {
            raises = true;
        }
    }
    Ok((!raises, unbounded))
}
