use super::backend::query;
use super::card::const_array_len_rs;
use super::card_prune::card_undecided_rs;
use super::cost::{card_leaf_rs, preagg_answered_rs};
use super::cost_scan::{open_cost_rs, range_prune_rs};
use super::cost_share::off_key_prune_rs;
use super::price::{f_prune, lead_heap_att_rs, stats_parts, with_index_view};
use super::range::range_join_prune_rs;
use super::{Expr, backend, opt_abi, pg_expr_walk, pg_lappend_ref, sys_ref};
use crate::pg::{PlanIndexOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::consts::{FIRST_LOW_INVALID_HEAP_ATT, SIFT_OPEN_OPS};
use crate::plan::cost::model::SiftCostInputs;
use crate::plan::host::pg;
use crate::plan::pb::core::{
    AggSpecExt, AggSpecRef, CardStatsExt, CardStatsView, sift_agg_choose_workers, snapshot_cost_params,
};
use sift_abi::agg::{SAGG_C_I32, SAGG_C_I64};
use sift_abi::pg::NUMERICOID;
use sift_cost::{
    granule_new_share, image_bytes_exact, in_test_ops_exact, parts_open_cost_exact, pg_qual_rows_cost_exact,
    preagg_scale_exact, scan_inputs_exact,
};
use sift_host::SiftError;
use sift_pg_base::pg::PgBox;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_sys::pg::{self as sys, Node, NodeTag};
use sift_plan_ir::PgCostParams;
const SIFT_WORD_BYTES: f64 = 8.0;
const SIFT_ITEM_PTR_BYTES: f64 = 6.0;
use crate::abi::consts::SIFT_AGG_ELEM_VATT;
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
pub use sift_pg_agg_exec::abi::cost::CSiftAggAggPrice;
pub extern "C" fn sift_agg_price_cost(
    price: Option<&CSiftAggAggPrice>,
    groups: f64,
    startup: Option<&mut f64>,
    total: Option<&mut f64>,
) {
    let (Some(pr), Some(startup), Some(total)) = (price, startup, total) else { return };
    let mut inp = pr.inp;
    inp.n_groups = groups.max(1.0);
    sift_agg_choose_workers(Some(&inp), pr.selectivity, false, false, pr.open, 0, Some(startup), Some(total));
}
fn index_leaf(ix: PlanIndexOpt<'_>, col: i32) -> Result<i32, SiftError> {
    if col > 0 && col < SIFT_AGG_ELEM_VATT { card_leaf_rs(ix, col - 1) } else { Ok(-1) }
}
fn heap_leaf(ix: PlanIndexOpt<'_>, attno: i32) -> Result<i32, SiftError> {
    if ix.is_none() {
        return Ok(-1);
    }
    let ca = backend::sift_range::index_column(ix, attno as i64, 0)?;
    if ca.column >= 0 { card_leaf_rs(ix, ca.column as i32) } else { Ok(-1) }
}
fn leaf_stat_bytes(view: Option<CardStatsView<'_>>, leaf: i32, stored: bool, unsized_b: f64) -> f64 {
    let Some(c) = view.and_then(|sv| sv.col(leaf)) else {
        return unsized_b;
    };
    let b = if stored { c.avg_comp_bytes_row } else { c.avg_dec_bytes_row };
    if b > 0.0 { b } else { unsized_b }
}
fn one_col_bytes(
    view: Option<CardStatsView<'_>>,
    ix: PlanIndexOpt<'_>,
    index_cols: bool,
    rel: PlanRelOpt<'_>,
    wide: PgSet<'_>,
    stored: bool,
    unsized_b: f64,
    a_bit: u32,
) -> Result<(f64, i32), SiftError> {
    let col = a_bit as i32 + FIRST_LOW_INVALID_HEAP_ATT;
    let leaf = if index_cols { index_leaf(ix, col)? } else { heap_leaf(ix, col)? };
    let b = leaf_stat_bytes(view, leaf, stored, unsized_b);
    let icol = if index_cols {
        col - 1
    } else if ix.is_some() {
        let ca = backend::sift_range::index_column(ix, col as i64, 0)?;
        ca.column as i32
    } else {
        -1
    };
    let mut bytes = b;
    if !stored && wide.contains(a_bit) && rel.is_some() && ix.is_some() {
        let sw = query::node_fields::string_width(rel, ix, icol as i64);
        bytes = bytes.max(sw);
    }
    if !stored
        && leaf >= 0
        && let Some(sv) = view
        && (leaf as u32) < sv.get().ncols
        && ix.is_some()
    {
        if let Some(stats) = backend::run::array_column_stats(ix, icol as i64)? {
            bytes += image_bytes_exact(
                stats.distinct_count,
                stats.width,
                sv.get().total_live_rows as f64,
                sv.get().total_granules as f64,
            );
        }
    }
    Ok((bytes, leaf))
}
fn cols_bytes(
    view: Option<CardStatsView<'_>>,
    cols: PgSet<'_>,
    ix: PlanIndexOpt<'_>,
    index_cols: bool,
    rel: PlanRelOpt<'_>,
    wide: PgSet<'_>,
    stored: bool,
    unsized_b: f64,
) -> Result<f64, SiftError> {
    let mut bytes = 0.0;
    for a in cols {
        bytes += one_col_bytes(view, ix, index_cols, rel, wide, stored, unsized_b, a)?.0;
    }
    Ok(bytes)
}
fn filter_bytes(
    view: Option<CardStatsView<'_>>,
    filter: PgSet<'_>,
    read: PgSet<'_>,
    ix: PlanIndexOpt<'_>,
    index_cols: bool,
    rel: PlanRelOpt<'_>,
    wide: PgSet<'_>,
    stored: bool,
    unsized_b: f64,
    keep: Option<&[f64]>,
) -> Result<f64, SiftError> {
    let mut bytes = 0.0;
    for a in filter {
        let (b, leaf) = one_col_bytes(view, ix, index_cols, rel, wide, stored, unsized_b, a)?;
        let scale = if let Some(kp) = keep
            && leaf >= 0
            && (leaf as usize) < kp.len()
            && !read.contains(a)
        {
            kp[leaf as usize]
        } else {
            1.0
        };
        bytes += b * scale;
    }
    Ok(bytes)
}
fn leaves_bytes(view: Option<CardStatsView<'_>>, leaves: PgSet<'_>, stored: bool, unsized_b: f64) -> f64 {
    let mut bytes = 0.0;
    for l in leaves {
        bytes += leaf_stat_bytes(view, l as i32, stored, unsized_b);
    }
    bytes
}
fn image_ops(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    cols: PgSet<'_>,
    index_cols: bool,
) -> Result<f64, SiftError> {
    let target = sys_ref(rel);
    let rte = sys_ref(root).zip(target).and_then(|(root, rel)| root.rte(rel.relid()));
    let reloid = rte.map_or(0, |rte| rte.relid()).into();
    let tuples = target.map_or(0.0, |rel| rel.tuples());
    let gc = query::guc_costs();
    let gran_rows = gc.granule_rows as f64;
    let mut ops = 0.0;
    for a in cols {
        let ia = backend::sift_range::index_paths::column_estimate(
            crate::pg::opt_abi(root),
            rel,
            ix,
            (a as i32 + FIRST_LOW_INVALID_HEAP_ATT) as i64,
            reloid,
            u64::from(index_cols),
        )?;
        if ia.kind == 1 {
            ops += SIFT_RANGE_IMAGE_ROW_OPS;
        } else if ia.kind == 2 {
            let nd = if ia.default_estimate != 0 { tuples } else { ia.distinct };
            ops += granule_new_share(nd, gran_rows) * ia.width / 64.0 * SIFT_ARRAY_INTERN_OPS;
        }
    }
    Ok(ops)
}
fn pg_qual_cost(root: PlanRootOpt<'_>, pg_vquals: PgListRef<'_, Node>) -> Result<f64, SiftError> {
    let gc = query::guc_costs();
    let cpu_op = gc.operator_cost;
    let mut per_row = 0.0;
    for clause in pg_vquals.iter().flatten() {
        let qc = pg::qual_cost(clause.as_ptr().cast(), root.as_ptr().cast(), 0)?;
        let ex = backend::run::array_column_count(opt_abi(Some(clause)))?;
        per_row += qc.per_tuple + (ex as f64) * SIFT_ARRAY_IMAGE_ROW_OPS * cpu_op;
    }
    Ok(per_row)
}
pub(super) fn in_lists_cost(
    view: Option<CardStatsView<'_>>,
    ix: PlanIndexOpt<'_>,
    index_cols: bool,
    clauses: PgListRef<'_, Node>,
) -> Result<f64, SiftError> {
    let mut ops = 0.0;
    let total_gran = view.map_or(1.0, |sv| sv.get().total_granules.max(1) as f64);
    for node in clauses.iter().flatten() {
        let clause = match node.cast::<sys::RestrictInfo>() {
            Some(restriction) => restriction.clause(),
            None => Some(node),
        };
        let Some(saop) = clause.and_then(PgRef::cast::<sys::ScalarArrayOpExpr>).filter(|saop| saop.use_or()) else {
            continue;
        };
        let (arg, array) = (saop.args().get(0), saop.args().get(1));
        let len = const_array_len_rs(array)? as f64;
        if len <= 1.0 {
            continue;
        }
        let ty = pg::expression_info(arg.as_ptr().cast())?.ty as u32;
        if ty == NUMERICOID {
            continue;
        }
        let ca = backend::sift_range::type_features(None, ty as u64)?;
        if ca.class as u32 != SAGG_C_I32 && ca.class as u32 != SAGG_C_I64 {
            continue;
        }
        let att = arg.and_then(PgRef::cast::<sys::Var>).map_or(0, |var| i32::from(var.varattno()));
        let leaf = if index_cols { index_leaf(ix, att)? } else { heap_leaf(ix, att)? };
        let col_opt = view.and_then(|sv| sv.col(leaf));
        ops += in_test_ops_exact(
            len,
            col_opt.is_some(),
            col_opt.map_or(0, |c| c.min_i64),
            col_opt.map_or(0, |c| c.max_i64),
            col_opt.map_or(0.0, |c| c.zone_overlap_ratio),
            total_gran,
        );
    }
    let gc = query::guc_costs();
    Ok(ops * gc.operator_cost)
}
fn match_walk(node: Expr<'_>, ops: &mut f64) -> Result<bool, SiftError> {
    let Some(expr) = node else {
        return Ok(false);
    };
    if let Some(op) = expr.cast::<sys::OpExpr>().filter(|op| op.tag() == NodeTag::T_OpExpr) {
        let rest = pg::operator_info(op.opno().into())?.restriction;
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
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    pg_vquals: PgListRef<'_, Node>,
    sel: f64,
) -> Result<f64, SiftError> {
    if pg_vquals.is_empty() {
        return Ok(0.0);
    }
    let relid = sys_ref(rel).map_or(0, |rel| rel.relid());
    let mut quals = PgListRef::NIL;
    let mut cols = PgSet::EMPTY;
    let mut ops = 0.0;
    for source in pg_vquals.iter().flatten() {
        let own = PgBox::copy_of(source)?;
        cols = backend::run::remap_columns(Some(own.view()), cols, relid.into())?;
        let own = Some(own.share());
        let _ = match_walk(own, &mut ops)?;
        quals = pg_lappend_ref(quals, own)?;
    }
    for a in cols.iter().map(|a| a as i32) {
        let ja = backend::sift_range::index_paths::json_leaf(None, (a + FIRST_LOW_INVALID_HEAP_ATT) as i64)?;
        ops += ja.weight;
    }
    let sa = pg::clauselist_selectivity(
        root.as_ptr().cast(),
        quals.as_ptr().cast(),
        relid.into(),
        0,
        core::ptr::null_mut(),
    )?;
    let gc = query::guc_costs();
    Ok(pg_qual_rows_cost_exact(sel, sa, ops, gc.operator_cost))
}
struct ScanBytes<'a> {
    view: Option<CardStatsView<'a>>,
    table_rows: f64,
    granules: f64,
    pages: f64,
    f_prune: f64,
    surv: f64,
    io_col_row: f64,
}
fn scan_bytes_init<'a>(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    lead: i16,
    view: Option<CardStatsView<'a>>,
) -> Result<ScanBytes<'a>, SiftError> {
    let target = sys_ref(rel);
    let (tuples, rows, rel_pages, restrictions) = target
        .map_or((0.0, 0.0, 0, PgListRef::NIL), |rel| (rel.tuples(), rel.rows(), rel.pages(), rel.baserestrictinfo()));
    let gc = query::guc_costs();
    let gran_rows = gc.granule_rows as f64;
    let (ix_pages, ix_ncols) = match sys_ref(ix) {
        Some(index) => (f64::from(index.pages()), index.ncolumns().max(1) as f64),
        None => (f64::from(rel_pages), 1.0),
    };
    let table_rows = view.map_or(tuples.max(1.0), |sv| sv.get().total_live_rows.max(1) as f64);
    let granules = view.map_or((table_rows / gran_rows).ceil().max(1.0), |sv| sv.get().total_granules.max(1) as f64);
    let io_col_row = view
        .map_or(SIFT_WORD_BYTES, |sv| ((sv.get().total_bytes as f64) / (ix_ncols * table_rows)).min(SIFT_WORD_BYTES));
    let pages = ix_pages.max(1.0);
    let surv = rows.max(1.0).min(table_rows);
    let fp = f_prune(root, rel, ix, view, granules, lead, restrictions)?;
    Ok(ScanBytes { view, table_rows, granules, pages, f_prune: fp, surv, io_col_row })
}
fn fill_scan_price_inputs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    b: &ScanBytes<'_>,
    filter: PgSet<'_>,
    filter_leaves: PgSet<'_>,
    read: PgSet<'_>,
    measure: PgSet<'_>,
    measure_leaves: PgSet<'_>,
    filter_wide: PgSet<'_>,
    measure_wide: PgSet<'_>,
    index_cols: bool,
    keep: Option<&[f64]>,
    pg_vquals: PgListRef<'_, Node>,
    in_clauses: PgListRef<'_, Node>,
) -> Result<SiftCostInputs, SiftError> {
    let p = PgCostParams::from(snapshot_cost_params());
    let addr = match sys_ref(ix) {
        Some(index) => backend::sift_range::index_paths::address_fraction(index.indexoid().into())?,
        None => 0.0,
    };
    let filter_row =
        filter_bytes(b.view, filter, read, ix, index_cols, rel, filter_wide, false, SIFT_WORD_BYTES, keep)?
            + leaves_bytes(b.view, filter_leaves, false, SIFT_WORD_BYTES)
            + addr * SIFT_ITEM_PTR_BYTES;
    let measure_row = cols_bytes(b.view, measure, ix, index_cols, rel, measure_wide, false, SIFT_WORD_BYTES)?
        + leaves_bytes(b.view, measure_leaves, false, SIFT_WORD_BYTES);
    let filter_io_row =
        filter_bytes(b.view, filter, read, ix, index_cols, None, PgSet::EMPTY, true, b.io_col_row, keep)?
            + leaves_bytes(b.view, filter_leaves, true, b.io_col_row)
            + addr * b.io_col_row;
    let measure_io_row = cols_bytes(b.view, measure, ix, index_cols, None, PgSet::EMPTY, true, b.io_col_row)?
        + leaves_bytes(b.view, measure_leaves, true, b.io_col_row);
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
    let touched = super::cost_scan::bms_union(filter, measure)?;
    let gc = query::guc_costs();
    let qual_row = pg_qual_cost(root, pg_vquals)?
        + in_lists_cost(b.view, ix, index_cols, in_clauses)?
        + image_ops(root, rel, ix, touched, index_cols)? * gc.operator_cost;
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
pub(super) fn agg_price_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    spec: AggSpecRef<'_>,
) -> Result<CSiftAggAggPrice, SiftError> {
    unsafe {
        let sp = spec.get();
        let columns = super::cost_scan::spec_cols_keys_derive_rs(root, ix, spec)?;
        let (filter, filter_leaves, read, keys) = (columns.filter, columns.filter_leaves, columns.read, columns.keys);
        let (vqual, indexqual) = (sp.vqual, sp.indexqual);
        // SAFETY: the spec holds its clause lists while it is priced.
        let (vquals, indexquals) = (PgListRef::from_raw(vqual.cast()), PgListRef::from_raw(indexqual.cast()));
        let pg_vquals = backend::sift_range::index_paths::base_clauses(ix, vquals)?;
        let key_share = sp.key_share;
        let nparts = i64::from(sp.parts.count());
        let key_runs = sp.key_runs as i64;
        let mut n_datum_keys = 0i64;
        for &kc in &*sp.keys {
            let is_datum = kc.scale == -1 || kc.typid == 3802; // SIFT_AGG_SCALE_DATUM || JSONBOID
            if is_datum {
                n_datum_keys += 1;
            }
        }
        let has_route = !sp.route.is_null();
        let bare_scan = indexqual.is_null() && sp.jsonqual.is_null() && sp.ext.is_null();
        let lead = lead_heap_att_rs(ix)?;
        with_index_view(ix, |view| {
            let mut b = scan_bytes_init(root, rel, ix, lead, view)?;
            let ix_oid = sys_ref(ix).map_or(0, |index| index.indexoid());
            let base = open_cost_rs(root, rel, sp, ix_oid, false)?;
            let range_share = if nparts == 0 { range_prune_rs(ix_oid, vquals)? } else { 1.0 };
            let join_range_share = range_join_prune_rs(root, rel, ix, sp, b.view, b.granules)?;
            b.f_prune = b.f_prune.min(range_share.min(join_range_share));
            let range_prune = b.f_prune;
            let mut open_prune = b.f_prune;
            let keep = card_undecided_rs(root, rel, ix, b.view)?;
            let target = sys_ref(rel);
            let restrictions = target.map_or(PgListRef::NIL, |rel| rel.baserestrictinfo());
            if nparts > 0 {
                let (tuples, rows, relid) = target.map_or((0.0, 0.0, 0), |rel| (rel.tuples(), rel.rows(), rel.relid()));
                let sel = if tuples > 0.0 {
                    rows / tuples
                } else {
                    pg::clauselist_selectivity(
                        root.as_ptr().cast(),
                        restrictions.as_ptr().cast(),
                        relid.into(),
                        0,
                        core::ptr::null_mut(),
                    )?
                };
                b.surv = (sel * b.table_rows).max(1.0).min(b.table_rows);
            }
            if join_range_share < 1.0 {
                b.surv = b.surv.min((b.f_prune * b.table_rows).max(1.0));
            }
            if key_runs > 0 {
                let (okp, sel) = off_key_prune_rs(root, rel, ix, join_range_share)?;
                b.f_prune = b.f_prune.min((key_share * okp + (key_runs as f64) / b.granules).min(1.0));
                b.surv = b.surv.min((key_share * sel * b.table_rows).max(1.0));
                if has_route {
                    open_prune = b.f_prune;
                }
            }
            let budget_rows = (b.f_prune * b.table_rows).max(b.surv);
            let answered = preagg_answered_rs(root, rel, ix, sp)?;
            if answered > 0.0 {
                let g_rows = b.table_rows / b.granules;
                let gc_a = (crate::hooks::sift_agg_preagg_granule_cells(
                    b.view.map(|v| &*v.as_ptr().cast()),
                    ix.as_ptr().as_ref(),
                    &*spec.as_ptr().cast(),
                    g_rows,
                ))?;
                let scale = preagg_scale_exact(answered, gc_a, g_rows);
                b.f_prune *= scale;
                b.surv = (b.surv * scale).max(1.0);
            }
            let rows_in_units = (b.f_prune * b.table_rows).max(b.surv);
            let md = pg::bms_difference(read.as_ptr().cast(), filter.as_ptr().cast())?;
            let ml = pg::bms_del_members(columns.measure_leaves.as_ptr().cast(), filter_leaves.as_ptr().cast())?;
            // SAFETY: these sets and this list stay in the planner context while the price is made.
            let (measure, measure_leaves, pg_vquals_l) =
                (PgSet::from_raw(md.cast()), PgSet::from_raw(ml.cast()), pg_vquals);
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
                pg_vquals_l,
                indexquals,
            )?;
            let gc = query::guc_costs();
            let gran_rows = gc.granule_rows as f64;
            let cpu_op = gc.operator_cost;
            let selectivity = (b.surv / (inp.g_eff * gran_rows)).min(1.0);
            inp.qual_row += columns.derive_row * selectivity
                + pg_qual_rows_cost(root, rel, pg_vquals_l, selectivity)?
                + (n_datum_keys as f64) * 3.0 * cpu_op * selectivity;
            let extra_parts = open_prune * (stats_parts(b.view) - f64::from(restrictions.is_empty() && bare_scan));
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
        })
    }
}
pub fn agg_cost_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    spec: Option<AggSpecRef<'_>>,
    groups: f64,
) -> Result<(f64, f64), SiftError> {
    let Some(spec) = spec else {
        return Ok((0.0, 0.0));
    };
    let price = agg_price_rs(root, rel, ix, spec)?;
    let (mut st, mut tot) = (0.0, 0.0);
    sift_agg_price_cost(Some(&price), groups, Some(&mut st), Some(&mut tot));
    Ok((st, tot))
}
pub(crate) fn scan_price_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    key: i16,
    vqual: Expr<'_>,
) -> Result<(f64, f64), SiftError> {
    let restrictions = sys_ref(rel).map_or(PgListRef::NIL, |rel| rel.baserestrictinfo());
    let sa = backend::sift_range::index_paths::read_columns(rel, ix, vqual, key as i64)?;
    let (filter, measure, read, pg_vquals) = (sa.filter, sa.measure, sa.combined, sa.clauses);
    let lead = lead_heap_att_rs(ix)?;
    with_index_view(ix, |view| {
        let b = scan_bytes_init(root, rel, ix, lead, view)?;
        // SAFETY: these sets and this list were just made in the planner context.
        let (filter_s, read_s, measure_s, pg_vquals_l) = unsafe {
            (
                PgSet::from_raw(filter.cast()),
                PgSet::from_raw(read.cast()),
                PgSet::from_raw(measure.cast()),
                PgListRef::from_raw(pg_vquals.cast()),
            )
        };
        let keep = card_undecided_rs(root, rel, ix, b.view)?;
        let inp = fill_scan_price_inputs(
            root,
            rel,
            ix,
            &b,
            filter_s,
            PgSet::EMPTY,
            read_s,
            measure_s,
            PgSet::EMPTY,
            filter_s,
            measure_s,
            false,
            keep.as_deref(),
            pg_vquals_l,
            restrictions,
        )?;
        let gc = query::guc_costs();
        let (gran_rows, cpu_op) = (gc.granule_rows as f64, gc.operator_cost);
        let open =
            parts_open_cost_exact(SIFT_OPEN_OPS * cpu_op, stats_parts(b.view) - 1.0, b.table_rows, gran_rows, cpu_op);
        let (mut startup, mut total) = (0.0, 0.0);
        sift_agg_choose_workers(
            Some(&inp),
            (b.surv / (inp.g_eff * gran_rows)).min(1.0),
            false,
            false,
            open,
            0,
            Some(&mut startup),
            Some(&mut total),
        );
        Ok((open, total))
    })
}
pub(crate) fn export_in_lists_cost(ix: PlanIndexOpt<'_>, cl: PgListRef<'_, Node>) -> Result<f64, SiftError> {
    with_index_view(ix, |view| in_lists_cost(view, ix, false, cl))
}
