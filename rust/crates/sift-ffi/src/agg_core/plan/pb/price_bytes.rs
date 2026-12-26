//! Replaces the byte-estimation & aggregate scan pricing section of
//! `src/host_pg/plan_bridge_price.c`:
//! `sift_agg_in_lists_cost`, `sift_agg_agg_price`, `sift_agg_price_cost`,
//! `sift_agg_agg_cost`, and `sift_agg_scan_price`.

use core::ffi::c_void;
use core::ptr;
use sift_abi::agg::{SAGG_C_I32, SAGG_C_I64};
use sift_abi::pg::NUMERICOID;

use sift_cost::{
    granule_new_share, image_bytes_exact, in_test_ops_exact, parts_open_cost_exact,
    pg_qual_rows_cost_exact, preagg_scale_exact, scan_inputs_exact,
};
use sift_host::SiftError;
use sift_plan_ir::PgCostParams;

use crate::agg_plan_ffi::cost::{SiftCardStatsView, SiftCostInputs};
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;

use super::card::const_array_len_rs;
use super::card_prune::card_undecided_rs;
use super::core_bridge::{sift_agg_choose_workers, snapshot_cost_params};
use super::cost::{card_leaf_rs, preagg_answered_rs};
use super::cost_scan::{open_cost_rs, range_prune_rs};
use super::cost_share::off_key_prune_rs;
use super::price::{f_prune, index_view, lead_heap_att_rs, stats_parts};
use super::range::range_join_prune_rs;
use super::{
    PB_CALL_AGG_COST, PB_CALL_AGG_PRICE, PB_CALL_IN_LISTS_COST, PB_CALL_SCAN_PRICE, PBO_BMS,
    PBO_EXPR_EXTRACT, PBO_SELECTIVITY, PBO_SIFT_PLAN_CALL, PBO_SYSCACHE, PBQ_GUC_COSTS,
    PBQ_INDEX_INFO, PBQ_OP_FUNC_INFO, PBQ_PLANNER_RT, PBQ_REL_INFO, PBQ_REL_LISTS,
    PBQ_RESTRICT_INFO, PBQ_RTE_INFO, PBQ_VAR_INFO, SiftPbLeafArgs, TAG_OPEXPR, TAG_RINFO, TAG_SAOP,
    TAG_VAR, bms_is_member, bms_next_member, list_len, list_nth, node_tag, pb_op, pb_q, pg_cat_oid,
    pg_copy_object, pg_expr_walk, pg_lappend,
};

const SIFT_WORD_BYTES: f64 = 8.0;
const SIFT_ITEM_PTR_BYTES: f64 = 6.0;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_ELEM_VATT;
use crate::agg_core::consts::FIRST_LOW_INVALID_HEAP_ATT;
use crate::agg_core::plan::consts::SIFT_OPEN_OPS;
const SIFT_RANGE_IMAGE_ROW_OPS: f64 = 6.0;
const SIFT_ARRAY_INTERN_OPS: f64 = 45.0;
const SIFT_ARRAY_IMAGE_ROW_OPS: f64 = 3.0;
const SIFT_PG_ARRAY_MATCH_OPS: f64 = 9.0;
const SIFT_PG_PATTERN_OPS: f64 = 12.0;
const F_ARRAYCONTSEL: u64 = 3817;
const F_LIKESEL: u64 = 1819;
const F_NLIKESEL: u64 = 1822;
const F_ICLIKESEL: u64 = 1814;
const F_ICNLIKESEL: u64 = 1815;
const F_REGEXEQSEL: u64 = 1818;
const F_REGEXNESEL: u64 = 1821;
const F_ICREGEXEQSEL: u64 = 1820;
const F_ICREGEXNESEL: u64 = 1823;

/// C-ABI mirror of `SiftAggAggPrice` (`src/agg/cost/card.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggAggPrice {
    pub inp: SiftCostInputs,
    pub selectivity: f64,
    pub open: f64,
    pub rows_in_units: f64,
    pub budget_rows: f64,
    pub granule_rows: f64,
    pub answered: f64,
    pub range_prune: f64,
}

/// Direct C-ABI replacement for `sift_agg_price_cost` (non-throwing).
///
/// # Safety
/// `price`, `startup`, and `total` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_price_cost(
    price: *const CSiftAggAggPrice,
    groups: f64,
    startup: *mut f64,
    total: *mut f64,
) {
    // SAFETY: caller provides valid pointers.
    let pr = unsafe { &*price };
    let mut inp = pr.inp;
    inp.n_groups = groups.max(1.0);
    // SAFETY: local `inp` and caller out pointers are valid.
    unsafe {
        sift_agg_choose_workers(
            &raw const inp,
            pr.selectivity,
            false,
            false,
            pr.open,
            0,
            startup,
            total,
        );
    }
}

fn index_leaf(ix: *const c_void, col: i32) -> Result<i32, SiftError> {
    if col > 0 && col < SIFT_AGG_ELEM_VATT {
        card_leaf_rs(ix, col - 1)
    } else {
        Ok(-1)
    }
}

fn heap_leaf(ix: *const c_void, attno: i32) -> Result<i32, SiftError> {
    if ix.is_null() {
        return Ok(-1);
    }
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 26; // agg_index_col(ix, attno)
    ca.p[0] = ix.cast_mut();
    ca.i[0] = attno as i64;
    pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
    if ca.i[0] >= 0 {
        card_leaf_rs(ix, ca.i[0] as i32)
    } else {
        Ok(-1)
    }
}

fn leaf_stat_bytes(view: *const SiftCardStatsView, leaf: i32, stored: bool, unsized_b: f64) -> f64 {
    // SAFETY: `view` is null-checked.
    let Some(sv) = (unsafe { view.as_ref() }) else {
        return unsized_b;
    };
    if leaf < 0 || (leaf as u32) >= sv.ncols || sv.cols.is_null() {
        return unsized_b;
    }
    // SAFETY: `leaf < sv.ncols`.
    let c = unsafe { &*sv.cols.add(leaf as usize) };
    let b = if stored {
        c.avg_comp_bytes_row
    } else {
        c.avg_dec_bytes_row
    };
    if b > 0.0 { b } else { unsized_b }
}

#[allow(clippy::too_many_arguments)]
fn one_col_bytes(
    view: *const SiftCardStatsView,
    ix: *const c_void,
    index_cols: bool,
    rel: *const c_void,
    wide: *const c_void,
    stored: bool,
    unsized_b: f64,
    a_bit: i32,
) -> Result<(f64, i32), SiftError> {
    let col = a_bit + FIRST_LOW_INVALID_HEAP_ATT;
    let leaf = if index_cols {
        index_leaf(ix, col)?
    } else {
        heap_leaf(ix, col)?
    };
    let b = leaf_stat_bytes(view, leaf, stored, unsized_b);
    let icol = if index_cols {
        col - 1
    } else if !ix.is_null() {
        let mut ca = SiftPbLeafArgs::default();
        ca.u[0] = 26;
        ca.p[0] = ix.cast_mut();
        ca.i[0] = col as i64;
        pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
        ca.i[0] as i32
    } else {
        -1
    };
    let mut bytes = b;
    if !stored && bms_is_member(a_bit, wide) && !rel.is_null() && !ix.is_null() {
        let mut sw = SiftPbLeafArgs::default();
        sw.u[0] = 27; // string_width(rel, ix, icol)
        sw.p[0] = rel.cast_mut();
        sw.p[1] = ix.cast_mut();
        sw.i[0] = icol as i64;
        pb_q(super::PBQ_MISC_NODE_INFO, &mut sw);
        bytes = bytes.max(sw.d[0]);
    }
    if !stored
        && leaf >= 0
        && let Some(sv) = unsafe { view.as_ref() }
        && (leaf as u32) < sv.ncols
        && !ix.is_null()
    {
        let mut im = SiftPbLeafArgs::default();
        im.u[0] = 5; // STATRELATTINH for array image_bytes -> (ok, stadistinct, stawidth)
        im.p[0] = ix.cast_mut();
        im.i[0] = icol as i64;
        pb_op(PBO_SYSCACHE, &mut im)?;
        if im.u[0] != 0 {
            bytes += image_bytes_exact(
                im.d[0],
                im.d[1],
                sv.total_live_rows as f64,
                sv.total_granules as f64,
            );
        }
    }
    Ok((bytes, leaf))
}

#[allow(clippy::too_many_arguments)]
fn cols_bytes(
    view: *const SiftCardStatsView,
    cols: *const c_void,
    ix: *const c_void,
    index_cols: bool,
    rel: *const c_void,
    wide: *const c_void,
    stored: bool,
    unsized_b: f64,
) -> Result<f64, SiftError> {
    let mut bytes = 0.0;
    let mut a = -1;
    loop {
        a = bms_next_member(cols, a);
        if a < 0 {
            break;
        }
        bytes += one_col_bytes(view, ix, index_cols, rel, wide, stored, unsized_b, a)?.0;
    }
    Ok(bytes)
}

#[allow(clippy::too_many_arguments)]
fn filter_bytes(
    view: *const SiftCardStatsView,
    filter: *const c_void,
    read: *const c_void,
    ix: *const c_void,
    index_cols: bool,
    rel: *const c_void,
    wide: *const c_void,
    stored: bool,
    unsized_b: f64,
    keep: Option<&[f64]>,
) -> Result<f64, SiftError> {
    let mut bytes = 0.0;
    let mut a = -1;
    loop {
        a = bms_next_member(filter, a);
        if a < 0 {
            break;
        }
        let (b, leaf) = one_col_bytes(view, ix, index_cols, rel, wide, stored, unsized_b, a)?;
        let scale = if let Some(kp) = keep
            && leaf >= 0
            && (leaf as usize) < kp.len()
            && !bms_is_member(a, read)
        {
            kp[leaf as usize]
        } else {
            1.0
        };
        bytes += b * scale;
    }
    Ok(bytes)
}

fn leaves_bytes(
    view: *const SiftCardStatsView,
    leaves: *const c_void,
    stored: bool,
    unsized_b: f64,
) -> f64 {
    let mut bytes = 0.0;
    let mut l = -1;
    loop {
        l = bms_next_member(leaves, l);
        if l < 0 {
            break;
        }
        bytes += leaf_stat_bytes(view, l, stored, unsized_b);
    }
    bytes
}

fn image_ops(
    root: *mut c_void,
    rel: *const c_void,
    ix: *const c_void,
    cols: *const c_void,
    index_cols: bool,
) -> Result<f64, SiftError> {
    let ri = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
    let rta = super::pb_q_sub(PBQ_PLANNER_RT, root, ri.u[1]);
    let rti = super::pb_q1(PBQ_RTE_INFO, rta.p[0]);
    let reloid = rti.u[3];
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    let gran_rows = gc.u[0] as f64;

    let mut ops = 0.0;
    let mut a = -1;
    loop {
        a = bms_next_member(cols, a);
        if a < 0 {
            break;
        }
        let mut ia = SiftPbLeafArgs::default();
        ia.u[0] = 59; // resolve att, type, is_range, is_array, nd/isdefault/avgwidth
        ia.p[0] = root;
        ia.p[1] = rel.cast_mut();
        ia.p[2] = ix.cast_mut();
        ia.u[1] = reloid;
        ia.u[2] = u64::from(index_cols);
        ia.i[0] = (a + FIRST_LOW_INVALID_HEAP_ATT) as i64;
        pb_op(PBO_SIFT_PLAN_CALL, &mut ia)?;
        if ia.u[0] == 1 {
            ops += SIFT_RANGE_IMAGE_ROW_OPS;
        } else if ia.u[0] == 2 {
            let nd = if ia.u[1] != 0 { ri.d[0] } else { ia.d[0] };
            ops += granule_new_share(nd, gran_rows) * ia.d[1] / 64.0 * SIFT_ARRAY_INTERN_OPS;
        }
    }
    Ok(ops)
}

fn pg_qual_cost(root: *mut c_void, pg_vquals: *const c_void) -> Result<f64, SiftError> {
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    let cpu_op = gc.d[0];
    let mut per_row = 0.0;
    for i in 0..list_len(pg_vquals) {
        let clause = list_nth(pg_vquals, i);
        let qc = super::pb_op2(PBO_SELECTIVITY, 3, clause, root)?;
        let ex = super::pb_op1(PBO_EXPR_EXTRACT, 6, clause)?;
        per_row += qc.d[1] + (ex.u[0] as f64) * SIFT_ARRAY_IMAGE_ROW_OPS * cpu_op;
    }
    Ok(per_row)
}

pub(crate) fn in_lists_cost(
    view: *const SiftCardStatsView,
    ix: *const c_void,
    index_cols: bool,
    clauses: *const c_void,
) -> Result<f64, SiftError> {
    let mut ops = 0.0;
    // SAFETY: `view` is null-checked.
    let sv_opt = unsafe { view.as_ref() };
    let total_gran = sv_opt.map_or(1.0, |sv| sv.total_granules.max(1) as f64);
    for i in 0..list_len(clauses) {
        let n = list_nth(clauses, i);
        let cl = if node_tag(n) == TAG_RINFO {
            let rii = super::pb_q1(PBQ_RESTRICT_INFO, n);
            rii.p[0]
        } else {
            n
        };
        if node_tag(cl) != TAG_SAOP {
            continue;
        }
        let oi = super::pb_q1(PBQ_OP_FUNC_INFO, cl);
        if oi.u[3] == 0 {
            continue;
        }
        let arg = list_nth(oi.p[0], 0);
        let len = const_array_len_rs(list_nth(oi.p[0], 1))? as f64;
        if len <= 1.0 {
            continue;
        }
        let et = super::pb_op1(PBO_EXPR_EXTRACT, 19, arg)?;
        let ty = et.u[0] as u32;
        if ty == NUMERICOID {
            continue;
        }
        let mut ca = SiftPbLeafArgs::default();
        ca.u[0] = 21;
        ca.u[1] = ty as u64;
        pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
        if ca.u[0] as u32 != SAGG_C_I32 && ca.u[0] as u32 != SAGG_C_I64 {
            continue;
        }
        let att = if node_tag(arg) == TAG_VAR {
            let vi = super::pb_q1(PBQ_VAR_INFO, arg);
            vi.i[0] as i32
        } else {
            0
        };
        let leaf = if index_cols {
            index_leaf(ix, att)?
        } else {
            heap_leaf(ix, att)?
        };
        let col_opt = sv_opt.and_then(|sv| {
            if leaf >= 0 && (leaf as u32) < sv.ncols && !sv.cols.is_null() {
                // SAFETY: `leaf < sv.ncols`.
                Some(unsafe { &*sv.cols.add(leaf as usize) })
            } else {
                None
            }
        });
        ops += in_test_ops_exact(
            len,
            col_opt.is_some(),
            col_opt.map_or(0, |c| c.min_i64),
            col_opt.map_or(0, |c| c.max_i64),
            col_opt.map_or(0.0, |c| c.zone_overlap_ratio),
            total_gran,
        );
    }
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    Ok(ops * gc.d[0])
}

fn match_walk(node: *mut c_void, ops: &mut f64) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    if node_tag(node) == TAG_OPEXPR {
        let oi = super::pb_q1(PBQ_OP_FUNC_INFO, node);
        let rest = pg_cat_oid(1, oi.u[0], 0, 0, 0)?;
        if rest == F_ARRAYCONTSEL {
            *ops += SIFT_PG_ARRAY_MATCH_OPS;
        } else if matches!(
            rest,
            F_LIKESEL
                | F_NLIKESEL
                | F_ICLIKESEL
                | F_ICNLIKESEL
                | F_REGEXEQSEL
                | F_REGEXNESEL
                | F_ICREGEXEQSEL
                | F_ICREGEXNESEL
        ) {
            *ops += SIFT_PG_PATTERN_OPS;
        }
    }
    pg_expr_walk(node, &mut |child| match_walk(child, ops))
}

fn pg_qual_rows_cost(
    root: *mut c_void,
    rel: *const c_void,
    pg_vquals: *const c_void,
    sel: f64,
) -> Result<f64, SiftError> {
    if pg_vquals.is_null() {
        return Ok(0.0);
    }
    let ri = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
    let relid = ri.u[1] as u32;
    let mut pg: *mut c_void = ptr::null_mut();
    let mut cols: *mut c_void = ptr::null_mut();
    let mut ops = 0.0;
    for i in 0..list_len(pg_vquals) {
        let own = pg_copy_object(list_nth(pg_vquals, i))?;
        let mut ex = SiftPbLeafArgs::default();
        ex.u[0] = 7; // pull_varattnos(own, SIFT_AGG_BQ_RELID, &cols) + ChangeVarNodes(own, BQ, relid)
        ex.p[0] = own;
        ex.p[1] = cols;
        ex.u[1] = relid as u64;
        pb_op(PBO_EXPR_EXTRACT, &mut ex)?;
        cols = ex.p[0];
        let _ = match_walk(own, &mut ops)?;
        pg = pg_lappend(pg, own)?;
    }
    let mut a = -1;
    loop {
        a = bms_next_member(cols, a);
        if a < 0 {
            break;
        }
        let mut ja = SiftPbLeafArgs::default();
        ja.u[0] = 60; // vatt_json_ops(attno) -> 0.0 / 1.0 / 2.0
        ja.i[0] = (a + FIRST_LOW_INVALID_HEAP_ATT) as i64;
        pb_op(PBO_SIFT_PLAN_CALL, &mut ja)?;
        ops += ja.d[0];
    }
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = 1; // clauselist_selectivity(root, pg, relid, JOIN_INNER, NULL)
    sa.p[0] = root;
    sa.p[1] = pg;
    sa.i[0] = relid as i64;
    pb_op(PBO_SELECTIVITY, &mut sa)?;
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    Ok(pg_qual_rows_cost_exact(sel, sa.d[0], ops, gc.d[0]))
}

struct ScanBytes {
    view: *const SiftCardStatsView,
    table_rows: f64,
    granules: f64,
    pages: f64,
    f_prune: f64,
    surv: f64,
    io_col_row: f64,
}

fn scan_bytes_init(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    lead: i16,
) -> Result<ScanBytes, SiftError> {
    let view = index_view(ix)?;
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let rli = super::pb_q1(PBQ_REL_LISTS, rel);
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    let gran_rows = gc.u[0] as f64;
    let (ix_pages, ix_ncols) = if !ix.is_null() {
        let ii = super::pb_q1(PBQ_INDEX_INFO, ix.cast_mut());
        (ii.u[2] as f64, (ii.i[0] as i32).max(1) as f64)
    } else {
        (ri.u[3] as f64, 1.0)
    };
    // SAFETY: `view` is null-checked.
    let sv_opt = unsafe { view.as_ref() };
    let table_rows = sv_opt.map_or(ri.d[0].max(1.0), |sv| sv.total_live_rows.max(1) as f64);
    let granules = sv_opt.map_or((table_rows / gran_rows).ceil().max(1.0), |sv| {
        sv.total_granules.max(1) as f64
    });
    let io_col_row = sv_opt.map_or(SIFT_WORD_BYTES, |sv| {
        ((sv.total_bytes as f64) / (ix_ncols * table_rows)).min(SIFT_WORD_BYTES)
    });
    let pages = ix_pages.max(1.0);
    let surv = ri.d[1].max(1.0).min(table_rows);
    let fp = f_prune(root, rel, ix, view, granules, lead, rli.p[0])?;
    Ok(ScanBytes {
        view,
        table_rows,
        granules,
        pages,
        f_prune: fp,
        surv,
        io_col_row,
    })
}

#[allow(clippy::too_many_arguments)]
fn fill_scan_price_inputs(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    b: &ScanBytes,
    filter: *const c_void,
    filter_leaves: *const c_void,
    read: *const c_void,
    measure: *const c_void,
    measure_leaves: *const c_void,
    filter_wide: *const c_void,
    measure_wide: *const c_void,
    index_cols: bool,
    keep: Option<&[f64]>,
    pg_vquals: *const c_void,
    in_clauses: *const c_void,
) -> Result<SiftCostInputs, SiftError> {
    let p = PgCostParams::from(snapshot_cost_params());
    let addr = if !ix.is_null() {
        let ii = super::pb_q1(PBQ_INDEX_INFO, ix.cast_mut());
        let mut ca = SiftPbLeafArgs::default();
        ca.u[0] = 61; // sift_agg_index_addr_frac(ix->indexoid)
        ca.u[1] = ii.u[0];
        pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
        ca.d[0]
    } else {
        0.0
    };
    let filter_row = filter_bytes(
        b.view,
        filter,
        read,
        ix,
        index_cols,
        rel,
        filter_wide,
        false,
        SIFT_WORD_BYTES,
        keep,
    )? + leaves_bytes(b.view, filter_leaves, false, SIFT_WORD_BYTES)
        + addr * SIFT_ITEM_PTR_BYTES;
    let measure_row = cols_bytes(
        b.view,
        measure,
        ix,
        index_cols,
        rel,
        measure_wide,
        false,
        SIFT_WORD_BYTES,
    )? + leaves_bytes(b.view, measure_leaves, false, SIFT_WORD_BYTES);
    let filter_io_row = filter_bytes(
        b.view,
        filter,
        read,
        ix,
        index_cols,
        ptr::null(),
        ptr::null(),
        true,
        b.io_col_row,
        keep,
    )? + leaves_bytes(b.view, filter_leaves, true, b.io_col_row)
        + addr * b.io_col_row;
    let measure_io_row = cols_bytes(
        b.view,
        measure,
        ix,
        index_cols,
        ptr::null(),
        ptr::null(),
        true,
        b.io_col_row,
    )? + leaves_bytes(b.view, measure_leaves, true, b.io_col_row);
    let ci = scan_inputs_exact(
        b.table_rows,
        b.f_prune,
        b.surv,
        filter_row,
        measure_row,
        filter_io_row,
        measure_io_row,
        b.pages,
        &p,
    );
    let bu = super::pb_op2(PBO_BMS, 3, filter.cast_mut(), measure.cast_mut())?;
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    let qual_row = pg_qual_cost(root, pg_vquals)?
        + in_lists_cost(b.view, ix, index_cols, in_clauses)?
        + image_ops(root, rel, ix, bu.p[0], index_cols)? * gc.d[0];
    Ok(SiftCostInputs {
        g_eff: ci.g_eff,
        b_dec: ci.b_dec,
        b_io: ci.b_io,
        n_groups: ci.n_groups,
        f_join: ci.f_join,
        r_bw_cpu: ci.r_bw_cpu,
        f_cold: ci.f_cold,
        n_ship: ci.n_ship,
        qual_row,
    })
}

pub(crate) fn agg_price_rs(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    spec: *const c_void,
) -> Result<CSiftAggAggPrice, SiftError> {
    // SAFETY: caller provides a valid `SiftAggSpec *`.
    let sp = unsafe { &*spec.cast::<CSiftAggSpec>() };
    let (filter, filter_leaves, read, measure_leaves_all, keys, derive_row) =
        super::cost_scan::spec_cols_keys_derive_rs(root, ix, spec)?;
    let (vqual, indexqual) = (sp.vqual, sp.indexqual);
    let bq = super::pb_op2(PBO_SIFT_PLAN_CALL, 67, ix.cast_mut(), vqual)?;
    let pg_vquals = bq.p[0];
    let key_share = sp.key_share;
    let nparts = sp.nparts as i64;
    let key_runs = sp.key_runs as i64;
    let mut n_datum_keys = 0i64;
    for i in 0..(sp.nkeys.max(0) as usize) {
        let kc = unsafe { *sp.key.add(i) };
        let is_datum = kc.scale == -1 || kc.typid == 3802; // SIFT_AGG_SCALE_DATUM || JSONBOID
        if is_datum {
            n_datum_keys += 1;
        }
    }
    let has_route = !sp.route.is_null();
    let bare_scan = indexqual.is_null() && sp.jsonqual.is_null() && sp.ext.is_null();

    let lead = lead_heap_att_rs(ix)?;
    let mut b = scan_bytes_init(root, rel, ix, lead)?;
    let ii = super::pb_q1(PBQ_INDEX_INFO, ix.cast_mut());
    let ix_oid = ii.u[0] as u32;
    let base = open_cost_rs(root, rel, spec, ix_oid, false)?;
    let range_share = if nparts == 0 {
        range_prune_rs(ix_oid, vqual)?
    } else {
        1.0
    };
    let join_range_share = range_join_prune_rs(root, rel, ix, spec, b.view, b.granules)?;
    b.f_prune = b.f_prune.min(range_share.min(join_range_share));
    let range_prune = b.f_prune;
    let mut open_prune = b.f_prune;
    let keep = card_undecided_rs(root, rel, ix, b.view)?;

    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let rli = super::pb_q1(PBQ_REL_LISTS, rel);
    if nparts > 0 {
        let sel = if ri.d[0] > 0.0 {
            ri.d[1] / ri.d[0]
        } else {
            let mut sa = SiftPbLeafArgs::default();
            sa.u[0] = 1;
            sa.p[0] = root;
            sa.p[1] = rli.p[0];
            sa.i[0] = ri.u[1] as i64;
            pb_op(PBO_SELECTIVITY, &mut sa)?;
            sa.d[0]
        };
        b.surv = (sel * b.table_rows).max(1.0).min(b.table_rows);
    }
    if join_range_share < 1.0 {
        b.surv = b.surv.min((b.f_prune * b.table_rows).max(1.0));
    }
    if key_runs > 0 {
        let (okp, sel) = off_key_prune_rs(root, rel, ix, join_range_share)?;
        b.f_prune = b
            .f_prune
            .min((key_share * okp + (key_runs as f64) / b.granules).min(1.0));
        b.surv = b.surv.min((key_share * sel * b.table_rows).max(1.0));
        if has_route {
            open_prune = b.f_prune;
        }
    }
    let budget_rows = (b.f_prune * b.table_rows).max(b.surv);
    let answered = preagg_answered_rs(root, rel, ix, spec)?;
    if answered > 0.0 {
        let g_rows = b.table_rows / b.granules;
        let mut gc_a = SiftPbLeafArgs::default();
        gc_a.u[0] = 63; // sift_agg_preagg_granule_cells(b.view, ix, spec, g_rows)
        gc_a.p[0] = b.view.cast_mut().cast();
        gc_a.p[1] = ix.cast_mut();
        gc_a.p[2] = spec.cast_mut();
        gc_a.d[0] = g_rows;
        pb_op(PBO_SIFT_PLAN_CALL, &mut gc_a)?;
        let scale = preagg_scale_exact(answered, gc_a.d[0], g_rows);
        b.f_prune *= scale;
        b.surv = (b.surv * scale).max(1.0);
    }
    let rows_in_units = (b.f_prune * b.table_rows).max(b.surv);
    let md = super::pb_op2(PBO_BMS, 5, read, filter)?;
    let measure = md.p[0];
    let ml = super::pb_op2(PBO_BMS, 2, measure_leaves_all, filter_leaves)?;
    let measure_leaves = ml.p[0];

    let mut inp = fill_scan_price_inputs(
        root,
        rel,
        ix,
        &b,
        filter,
        filter_leaves,
        read,
        measure,
        measure_leaves,
        keys,
        keys,
        true,
        keep.as_deref(),
        pg_vquals,
        indexqual,
    )?;
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    let gran_rows = gc.u[0] as f64;
    let cpu_op = gc.d[0];
    let selectivity = (b.surv / (inp.g_eff * gran_rows)).min(1.0);
    inp.qual_row += derive_row * selectivity
        + pg_qual_rows_cost(root, rel, pg_vquals, selectivity)?
        + (n_datum_keys as f64) * 3.0 * cpu_op * selectivity;
    let extra_parts =
        open_prune * (stats_parts(b.view) - f64::from(rli.p[0].is_null() && bare_scan));
    let open = parts_open_cost_exact(base, extra_parts, b.table_rows, gran_rows, cpu_op);
    Ok(CSiftAggAggPrice {
        inp,
        selectivity,
        open,
        rows_in_units,
        budget_rows,
        granule_rows: b.table_rows / b.granules,
        answered,
        range_prune,
    })
}

pub(crate) fn agg_cost_rs(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    spec: *const c_void,
    groups: f64,
) -> Result<(f64, f64), SiftError> {
    let price = agg_price_rs(root, rel, ix, spec)?;
    let (mut st, mut tot) = (0.0, 0.0);
    // SAFETY: local stack pointers are valid.
    unsafe { sift_agg_price_cost(&raw const price, groups, &raw mut st, &raw mut tot) };
    Ok((st, tot))
}

fn scan_price_rs(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    key: i16,
    vqual: *const c_void,
) -> Result<(f64, f64), SiftError> {
    let _ri = super::pb_q1(PBQ_REL_INFO, rel);
    let rli = super::pb_q1(PBQ_REL_LISTS, rel);
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = 64; // build scan_price filter/measure/read BMS + sift_agg_bq_pg_clauses(ix, vqual)
    sa.p[0] = rel;
    sa.p[1] = ix.cast_mut();
    sa.p[2] = vqual.cast_mut();
    sa.i[0] = key as i64;
    pb_op(PBO_SIFT_PLAN_CALL, &mut sa)?;
    let (filter, measure, read, pg_vquals) = (sa.p[0], sa.p[1], sa.p[2], sa.p[3]);

    let lead = lead_heap_att_rs(ix)?;
    let b = scan_bytes_init(root, rel, ix, lead)?;
    let keep = card_undecided_rs(root, rel, ix, b.view)?;
    let inp = fill_scan_price_inputs(
        root,
        rel,
        ix,
        &b,
        filter,
        ptr::null(),
        read,
        measure,
        ptr::null(),
        filter,
        measure,
        false,
        keep.as_deref(),
        pg_vquals,
        rli.p[0],
    )?;
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    let gran_rows = gc.u[0] as f64;
    let cpu_op = gc.d[0];
    let open = parts_open_cost_exact(
        SIFT_OPEN_OPS * cpu_op,
        stats_parts(b.view) - 1.0,
        b.table_rows,
        gran_rows,
        cpu_op,
    );
    let (mut startup, mut total) = (0.0, 0.0);
    // SAFETY: local stack pointers are valid.
    unsafe {
        sift_agg_choose_workers(
            &raw const inp,
            (b.surv / (inp.g_eff * gran_rows)).min(1.0),
            false,
            false,
            open,
            0,
            &raw mut startup,
            &raw mut total,
        );
    }
    Ok((open, total))
}

pub(crate) fn dispatch_bytes(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        PB_CALL_IN_LISTS_COST => {
            a.d[0] = in_lists_cost(index_view(a.p[0])?, a.p[0], false, a.p[1])?;
            Ok(())
        }
        PB_CALL_AGG_PRICE => {
            let pr = agg_price_rs(a.p[0], a.p[1], a.p[2], a.p[3])?;
            // SAFETY: `a.p[4]` points to caller's writable `SiftAggAggPrice`.
            unsafe { *a.p[4].cast::<CSiftAggAggPrice>() = pr };
            Ok(())
        }
        PB_CALL_AGG_COST => {
            let (st, tot) = agg_cost_rs(a.p[0], a.p[1], a.p[2], a.p[3], a.d[0])?;
            a.d[0] = st;
            a.d[1] = tot;
            Ok(())
        }
        PB_CALL_SCAN_PRICE => {
            let (open, total) = scan_price_rs(a.p[0], a.p[1], a.p[2], a.i[0] as i16, a.p[3])?;
            a.d[0] = open;
            a.d[1] = total;
            Ok(())
        }
        _ => Err(SiftError::InvalidParam {
            msg: format!("unknown price op {op}"),
        }),
    }
}
