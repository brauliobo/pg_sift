use super::PB_TAG_SAOP as TAG_SAOP;
use super::backend;
use super::backend::query;
use super::card::const_array_len_rs;
use super::card_prune::card_undecided_rs;
use super::cost::{card_leaf_rs, preagg_answered_rs};
use super::cost_scan::{open_cost_rs, range_prune_rs};
use super::cost_share::off_key_prune_rs;
use super::price::{f_prune, index_view, lead_heap_att_rs, stats_parts};
use super::range::range_join_prune_rs;
use super::{
    TAG_RINFO, bms_is_member, bms_next_member, list_len, list_nth, node_tag, pg_copy_object,
    pg_expr_walk, pg_lappend,
};
use crate::plan::consts::{TAG_OPEXPR, TAG_VAR};
use crate::plan::cost::model::{SiftCardStatsView, SiftCostInputs};
use crate::plan::host::pg;
use crate::plan::pb::core::{sift_agg_choose_workers, snapshot_cost_params};
use core::ptr;
use sift_abi::agg::{SAGG_C_I32, SAGG_C_I64};
use sift_abi::pg::NUMERICOID;
use sift_cost::{
    ScanInputsExactArgs, granule_new_share, image_bytes_exact, in_test_ops_exact,
    parts_open_cost_exact, pg_qual_rows_cost_exact, preagg_scale_exact, scan_inputs_exact,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_plan_ir::PgCostParams;
const SIFT_WORD_BYTES: f64 = 8.0;
const SIFT_ITEM_PTR_BYTES: f64 = 6.0;
use crate::abi::consts::SIFT_AGG_ELEM_VATT;
use crate::plan::consts::{FIRST_LOW_INVALID_HEAP_ATT, SIFT_OPEN_OPS};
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
pub unsafe extern "C" fn sift_agg_price_cost(
    price: *const CSiftAggAggPrice,
    groups: f64,
    startup: *mut f64,
    total: *mut f64,
) {
    unsafe {
        let pr = &*price;
        let mut inp = pr.inp;
        inp.n_groups = groups.max(1.0);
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
fn index_leaf(ix: *const sift_abi::HostIndexOptInfo, col: i32) -> Result<i32, SiftError> {
    if col > 0 && col < SIFT_AGG_ELEM_VATT {
        card_leaf_rs(ix, col - 1)
    } else {
        Ok(-1)
    }
}
fn heap_leaf(ix: *const sift_abi::HostIndexOptInfo, attno: i32) -> Result<i32, SiftError> {
    if ix.is_null() {
        return Ok(-1);
    }
    let ca = backend::sift_range::index_column(ix.cast_mut(), attno as i64, 0)?;
    if ca.column >= 0 {
        card_leaf_rs(ix, ca.column as i32)
    } else {
        Ok(-1)
    }
}
fn leaf_stat_bytes(view: *const SiftCardStatsView, leaf: i32, stored: bool, unsized_b: f64) -> f64 {
    unsafe {
        let Some(sv) = view.as_ref() else {
            return unsized_b;
        };
        if leaf < 0 || (leaf as u32) >= sv.ncols || sv.cols.is_null() {
            return unsized_b;
        }
        let c = &*sv.cols.add(leaf as usize);
        let b = if stored {
            c.avg_comp_bytes_row
        } else {
            c.avg_dec_bytes_row
        };
        if b > 0.0 { b } else { unsized_b }
    }
}
struct OneColBytesArgs {
    view: *const SiftCardStatsView,
    ix: *const sift_abi::HostIndexOptInfo,
    index_cols: bool,
    rel: *const sift_abi::HostRelOptInfo,
    wide: *const sift_abi::PgBitmapset,
    stored: bool,
    unsized_b: f64,
    a_bit: i32,
}
fn one_col_bytes(
    OneColBytesArgs {
        view,
        ix,
        index_cols,
        rel,
        wide,
        stored,
        unsized_b,
        a_bit,
    }: OneColBytesArgs,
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
        let ca = backend::sift_range::index_column(ix.cast_mut(), col as i64, 0)?;
        ca.column as i32
    } else {
        -1
    };
    let mut bytes = b;
    if !stored && bms_is_member(a_bit, wide) && !rel.is_null() && !ix.is_null() {
        let sw = query::node_fields::string_width(rel.cast_mut(), ix.cast_mut(), icol as i64);
        bytes = bytes.max(sw);
    }
    if !stored
        && leaf >= 0
        && let Some(sv) = unsafe { view.as_ref() }
        && (leaf as u32) < sv.ncols
        && !ix.is_null()
    {
        if let Some(stats) = backend::run::tail::array_column_stats(ix.cast_mut(), icol as i64)? {
            bytes += image_bytes_exact(
                stats.distinct_count,
                stats.width,
                sv.total_live_rows as f64,
                sv.total_granules as f64,
            );
        }
    }
    Ok((bytes, leaf))
}
struct ColsBytesArgs {
    view: *const SiftCardStatsView,
    cols: *const sift_abi::PgBitmapset,
    ix: *const sift_abi::HostIndexOptInfo,
    index_cols: bool,
    rel: *const sift_abi::HostRelOptInfo,
    wide: *const sift_abi::PgBitmapset,
    stored: bool,
    unsized_b: f64,
}
fn cols_bytes(
    ColsBytesArgs {
        view,
        cols,
        ix,
        index_cols,
        rel,
        wide,
        stored,
        unsized_b,
    }: ColsBytesArgs,
) -> Result<f64, SiftError> {
    let (mut bytes, mut a) = (0.0, -1);
    loop {
        a = bms_next_member(cols, a);
        if a < 0 {
            break;
        }
        bytes += one_col_bytes(OneColBytesArgs {
            view,
            ix,
            index_cols,
            rel,
            wide,
            stored,
            unsized_b,
            a_bit: a,
        })?
        .0;
    }
    Ok(bytes)
}
struct FilterBytesArgs<'a0> {
    view: *const SiftCardStatsView,
    filter: *const sift_abi::PgBitmapset,
    read: *const sift_abi::PgBitmapset,
    ix: *const sift_abi::HostIndexOptInfo,
    index_cols: bool,
    rel: *const sift_abi::HostRelOptInfo,
    wide: *const sift_abi::PgBitmapset,
    stored: bool,
    unsized_b: f64,
    keep: Option<&'a0 [f64]>,
}
fn filter_bytes(
    FilterBytesArgs {
        view,
        filter,
        read,
        ix,
        index_cols,
        rel,
        wide,
        stored,
        unsized_b,
        keep,
    }: FilterBytesArgs<'_>,
) -> Result<f64, SiftError> {
    let (mut bytes, mut a) = (0.0, -1);
    loop {
        a = bms_next_member(filter, a);
        if a < 0 {
            break;
        }
        let (b, leaf) = one_col_bytes(OneColBytesArgs {
            view,
            ix,
            index_cols,
            rel,
            wide,
            stored,
            unsized_b,
            a_bit: a,
        })?;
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
    leaves: *const sift_abi::PgBitmapset,
    stored: bool,
    unsized_b: f64,
) -> f64 {
    let (mut bytes, mut l) = (0.0, -1);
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
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    cols: *const sift_abi::PgBitmapset,
    index_cols: bool,
) -> Result<f64, SiftError> {
    let ri = query::rel_info(rel.cast_mut().cast());
    let rta = query::planner_rt(root, ri.relid);
    let rti = query::rte_info(rta.cast());
    let reloid = rti.relid;
    let gc = query::guc_costs();
    let gran_rows = gc.granule_rows as f64;
    let (mut ops, mut a) = (0.0, -1);
    loop {
        a = bms_next_member(cols, a);
        if a < 0 {
            break;
        }
        let ia = backend::sift_range::index_paths::column_estimate(
            root.cast(),
            rel.cast_mut(),
            ix.cast_mut(),
            (a + FIRST_LOW_INVALID_HEAP_ATT) as i64,
            reloid,
            u64::from(index_cols),
        )?;
        if ia.kind == 1 {
            ops += SIFT_RANGE_IMAGE_ROW_OPS;
        } else if ia.kind == 2 {
            let nd = if ia.default_estimate != 0 {
                ri.tuples
            } else {
                ia.distinct
            };
            ops += granule_new_share(nd, gran_rows) * ia.width / 64.0 * SIFT_ARRAY_INTERN_OPS;
        }
    }
    Ok(ops)
}
fn pg_qual_cost(
    root: *mut sift_abi::HostPlannerInfo,
    pg_vquals: *const sift_abi::PgList,
) -> Result<f64, SiftError> {
    let gc = query::guc_costs();
    let cpu_op = gc.operator_cost;
    let mut per_row = 0.0;
    for i in 0..list_len(pg_vquals.cast()) {
        let clause = list_nth(pg_vquals.cast(), i);
        let qc = pg::qual_cost(clause, root.cast(), 0)?;
        let ex = backend::run::array_column_count(clause.cast())?;
        per_row += qc.per_tuple + (ex as f64) * SIFT_ARRAY_IMAGE_ROW_OPS * cpu_op;
    }
    Ok(per_row)
}
pub fn in_lists_cost(
    view: *const SiftCardStatsView,
    ix: *const sift_abi::HostIndexOptInfo,
    index_cols: bool,
    clauses: *const sift_abi::PgList,
) -> Result<f64, SiftError> {
    let mut ops = 0.0;
    let sv_opt = unsafe { view.as_ref() };
    let total_gran = sv_opt.map_or(1.0, |sv| sv.total_granules.max(1) as f64);
    for i in 0..list_len(clauses.cast()) {
        let n = list_nth(clauses.cast(), i);
        let cl = if node_tag(n.cast()) == TAG_RINFO {
            let rii = query::restrict_info(n.cast());
            rii.clause
        } else {
            n.cast()
        };
        if node_tag(cl.cast()) != TAG_SAOP {
            continue;
        }
        let oi = query::tail::op_func_info(cl.cast());
        if oi.use_or == 0 {
            continue;
        }
        let arg = list_nth(oi.args, 0);
        let len = const_array_len_rs(list_nth(oi.args, 1))? as f64;
        if len <= 1.0 {
            continue;
        }
        let et = pg::expression_info(arg)?.ty;
        let ty = et as u32;
        if ty == NUMERICOID {
            continue;
        }
        let ca = backend::sift_range::type_features(None, ty as u64)?;
        if ca.class as u32 != SAGG_C_I32 && ca.class as u32 != SAGG_C_I64 {
            continue;
        }
        let att = if node_tag(arg.cast()) == TAG_VAR {
            let vi = query::var_info(arg.cast());
            vi.attno as i32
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
    let gc = query::guc_costs();
    Ok(ops * gc.operator_cost)
}
fn match_walk(node: *mut sift_abi::PgNode, ops: &mut f64) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    if node_tag(node.cast_const().cast()) == TAG_OPEXPR {
        let oi = query::tail::op_func_info(node.cast());
        let rest = pg::operator_info(oi.op_or_result_type)?.restriction;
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
    pg_expr_walk(node.cast(), &mut |child| match_walk(child.cast(), ops))
}
fn pg_qual_rows_cost(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
    pg_vquals: *const sift_abi::PgList,
    sel: f64,
) -> Result<f64, SiftError> {
    if pg_vquals.is_null() {
        return Ok(0.0);
    }
    let ri = query::rel_info(rel.cast_mut().cast());
    let relid = ri.relid as u32;
    let mut pg: *mut sift_abi::PgNode = ptr::null_mut();
    let mut cols: *mut sift_abi::PgBitmapset = ptr::null_mut();
    let mut ops = 0.0;
    for i in 0..list_len(pg_vquals.cast()) {
        let own = pg_copy_object(list_nth(pg_vquals.cast(), i).cast())?;
        let ex = backend::run::remap_columns(own.cast(), cols, relid as u64)?;
        cols = ex.cast();
        let _ = match_walk(own.cast(), &mut ops)?;
        pg = pg_lappend(pg, own)?;
    }
    let mut a = -1;
    loop {
        a = bms_next_member(cols, a);
        if a < 0 {
            break;
        }
        let ja = backend::sift_range::index_paths::json_leaf(
            core::ptr::null_mut(),
            (a + FIRST_LOW_INVALID_HEAP_ATT) as i64,
        )?;
        ops += ja.weight;
    }
    let sa = pg::clauselist_selectivity(root.cast(), pg, relid as i64, 0, core::ptr::null_mut())?;
    let gc = query::guc_costs();
    Ok(pg_qual_rows_cost_exact(sel, sa, ops, gc.operator_cost))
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
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    lead: i16,
) -> Result<ScanBytes, SiftError> {
    let view = index_view(ix)?;
    let ri = query::rel_info(rel.cast());
    let rli = query::rel_lists(rel.cast());
    let gc = query::guc_costs();
    let gran_rows = gc.granule_rows as f64;
    let (ix_pages, ix_ncols) = if !ix.is_null() {
        let ii = query::index_info(ix.cast_mut().cast());
        (ii.pages as f64, (ii.columns as i32).max(1) as f64)
    } else {
        (ri.pages as f64, 1.0)
    };
    let sv_opt = unsafe { view.as_ref() };
    let table_rows = sv_opt.map_or(ri.tuples.max(1.0), |sv| sv.total_live_rows.max(1) as f64);
    let granules = sv_opt.map_or((table_rows / gran_rows).ceil().max(1.0), |sv| {
        sv.total_granules.max(1) as f64
    });
    let io_col_row = sv_opt.map_or(SIFT_WORD_BYTES, |sv| {
        ((sv.total_bytes as f64) / (ix_ncols * table_rows)).min(SIFT_WORD_BYTES)
    });
    let pages = ix_pages.max(1.0);
    let surv = ri.rows.max(1.0).min(table_rows);
    let fp = f_prune(root, rel, ix, view, granules, lead, rli.restrictions)?;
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
struct FillScanPriceInputsArgs<'a0, 'a1> {
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    b: &'a0 ScanBytes,
    filter: *const sift_abi::PgBitmapset,
    filter_leaves: *const sift_abi::PgBitmapset,
    read: *const sift_abi::PgBitmapset,
    measure: *const sift_abi::PgBitmapset,
    measure_leaves: *const sift_abi::PgBitmapset,
    filter_wide: *const sift_abi::PgBitmapset,
    measure_wide: *const sift_abi::PgBitmapset,
    index_cols: bool,
    keep: Option<&'a1 [f64]>,
    pg_vquals: *const sift_abi::PgList,
    in_clauses: *const sift_abi::PgList,
}
fn fill_scan_price_inputs(
    FillScanPriceInputsArgs {
        root,
        rel,
        ix,
        b,
        filter,
        filter_leaves,
        read,
        measure,
        measure_leaves,
        filter_wide,
        measure_wide,
        index_cols,
        keep,
        pg_vquals,
        in_clauses,
    }: FillScanPriceInputsArgs<'_, '_>,
) -> Result<SiftCostInputs, SiftError> {
    let p = PgCostParams::from(snapshot_cost_params());
    let addr = if !ix.is_null() {
        let ii = query::index_info(ix.cast_mut().cast());
        let ca = backend::sift_range::index_paths::address_fraction(ii.oid)?;
        ca
    } else {
        0.0
    };
    let filter_row = filter_bytes(FilterBytesArgs {
        view: b.view,
        filter,
        read,
        ix,
        index_cols,
        rel,
        wide: filter_wide,
        stored: false,
        unsized_b: SIFT_WORD_BYTES,
        keep,
    })? + leaves_bytes(b.view, filter_leaves, false, SIFT_WORD_BYTES)
        + addr * SIFT_ITEM_PTR_BYTES;
    let measure_row = cols_bytes(ColsBytesArgs {
        view: b.view,
        cols: measure,
        ix,
        index_cols,
        rel,
        wide: measure_wide,
        stored: false,
        unsized_b: SIFT_WORD_BYTES,
    })? + leaves_bytes(b.view, measure_leaves, false, SIFT_WORD_BYTES);
    let filter_io_row = filter_bytes(FilterBytesArgs {
        view: b.view,
        filter,
        read,
        ix,
        index_cols,
        rel: ptr::null(),
        wide: ptr::null(),
        stored: true,
        unsized_b: b.io_col_row,
        keep,
    })? + leaves_bytes(b.view, filter_leaves, true, b.io_col_row)
        + addr * b.io_col_row;
    let measure_io_row = cols_bytes(ColsBytesArgs {
        view: b.view,
        cols: measure,
        ix,
        index_cols,
        rel: ptr::null(),
        wide: ptr::null(),
        stored: true,
        unsized_b: b.io_col_row,
    })? + leaves_bytes(b.view, measure_leaves, true, b.io_col_row);
    let ci = scan_inputs_exact(ScanInputsExactArgs {
        table_rows: b.table_rows,
        f_prune: b.f_prune,
        surv: b.surv,
        filter_row,
        measure_row,
        filter_io_row,
        measure_io_row,
        pages: b.pages,
        params: &p,
    });
    let bu = pg::bms_union(filter.cast_mut().cast(), measure.cast_mut().cast())?;
    let gc = query::guc_costs();
    let qual_row = pg_qual_cost(root, pg_vquals)?
        + in_lists_cost(b.view, ix, index_cols, in_clauses.cast())?
        + image_ops(root, rel, ix, bu.cast(), index_cols)? * gc.operator_cost;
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
pub fn agg_price_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    spec: *const CSiftAggSpec,
) -> Result<CSiftAggAggPrice, SiftError> {
    let sp = unsafe { &*spec };
    let (filter, filter_leaves, read, measure_leaves_all, keys, derive_row) =
        super::cost_scan::spec_cols_keys_derive_rs(root, ix, spec)?;
    let (vqual, indexqual) = (sp.vqual, sp.indexqual);
    let bq = backend::sift_range::index_paths::base_clauses(ix.cast_mut(), vqual.cast())?;
    let pg_vquals = bq;
    let key_share = sp.key_share;
    let nparts = sp.nparts as i64;
    let key_runs = sp.key_runs as i64;
    let mut n_datum_keys = 0i64;
    for &kc in unsafe { sift_pg_base::guard::opt_slice(sp.key, sp.nkeys.max(0) as usize) } {
        let is_datum = kc.scale == -1 || kc.typid == 3802; // SIFT_AGG_SCALE_DATUM || JSONBOID
        if is_datum {
            n_datum_keys += 1;
        }
    }
    let has_route = !sp.route.is_null();
    let bare_scan = indexqual.is_null() && sp.jsonqual.is_null() && sp.ext.is_null();
    let lead = lead_heap_att_rs(ix)?;
    let mut b = scan_bytes_init(root, rel, ix, lead)?;
    let ii = query::index_info(ix.cast_mut().cast());
    let ix_oid = ii.oid as u32;
    let base = open_cost_rs(root, rel, spec.cast(), ix_oid, false)?;
    let range_share = if nparts == 0 {
        range_prune_rs(ix_oid, vqual.cast())?
    } else {
        1.0
    };
    let join_range_share = range_join_prune_rs(root, rel, ix, spec, b.view, b.granules)?;
    b.f_prune = b.f_prune.min(range_share.min(join_range_share));
    let range_prune = b.f_prune;
    let mut open_prune = b.f_prune;
    let keep = card_undecided_rs(root, rel, ix, b.view)?;
    let ri = query::rel_info(rel.cast());
    let rli = query::rel_lists(rel.cast());
    if nparts > 0 {
        let sel = if ri.tuples > 0.0 {
            ri.rows / ri.tuples
        } else {
            let sa = pg::clauselist_selectivity(
                root.cast(),
                rli.restrictions.cast(),
                ri.relid as i64,
                0,
                core::ptr::null_mut(),
            )?;
            sa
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
    let answered = preagg_answered_rs(root, rel, ix, spec.cast())?;
    if answered > 0.0 {
        let g_rows = b.table_rows / b.granules;
        let gc_a = backend::sift_range::index_paths::granule_cells(
            b.view.cast_mut().cast(),
            ix.cast_mut(),
            spec.cast_mut().cast(),
            g_rows,
        )?;
        let scale = preagg_scale_exact(answered, gc_a, g_rows);
        b.f_prune *= scale;
        b.surv = (b.surv * scale).max(1.0);
    }
    let rows_in_units = (b.f_prune * b.table_rows).max(b.surv);
    let md = pg::bms_difference(read.cast(), filter.cast())?;
    let measure = md;
    let ml = pg::bms_del_members(measure_leaves_all.cast(), filter_leaves.cast())?;
    let measure_leaves = ml;
    let mut inp = fill_scan_price_inputs(FillScanPriceInputsArgs {
        root,
        rel,
        ix,
        b: &b,
        filter,
        filter_leaves,
        read,
        measure: measure.cast(),
        measure_leaves: measure_leaves.cast(),
        filter_wide: keys,
        measure_wide: keys,
        index_cols: true,
        keep: keep.as_deref(),
        pg_vquals: pg_vquals.cast(),
        in_clauses: indexqual.cast(),
    })?;
    let gc = query::guc_costs();
    let gran_rows = gc.granule_rows as f64;
    let cpu_op = gc.operator_cost;
    let selectivity = (b.surv / (inp.g_eff * gran_rows)).min(1.0);
    inp.qual_row += derive_row * selectivity
        + pg_qual_rows_cost(root, rel, pg_vquals.cast(), selectivity)?
        + (n_datum_keys as f64) * 3.0 * cpu_op * selectivity;
    let extra_parts =
        open_prune * (stats_parts(b.view) - f64::from(rli.restrictions.is_null() && bare_scan));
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
pub fn agg_cost_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    spec: *const sift_abi::handles::SiftAggSpec,
    groups: f64,
) -> Result<(f64, f64), SiftError> {
    let price = agg_price_rs(root, rel, ix, spec.cast())?;
    let (mut st, mut tot) = (0.0, 0.0);
    unsafe { sift_agg_price_cost(&raw const price, groups, &raw mut st, &raw mut tot) };
    Ok((st, tot))
}
pub(super) fn scan_price_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    key: i16,
    vqual: *const sift_abi::PgNode,
) -> Result<(f64, f64), SiftError> {
    let _ri = query::rel_info(rel.cast());
    let rli = query::rel_lists(rel.cast());
    let sa = backend::sift_range::index_paths::read_columns(
        rel,
        ix.cast_mut(),
        vqual.cast_mut().cast(),
        key as i64,
    )?;
    let (filter, measure, read, pg_vquals) = (sa.filter, sa.measure, sa.combined, sa.clauses);
    let lead = lead_heap_att_rs(ix)?;
    let b = scan_bytes_init(root, rel, ix, lead)?;
    let keep = card_undecided_rs(root, rel, ix, b.view)?;
    let inp = fill_scan_price_inputs(FillScanPriceInputsArgs {
        root,
        rel,
        ix,
        b: &b,
        filter,
        filter_leaves: ptr::null(),
        read,
        measure,
        measure_leaves: ptr::null(),
        filter_wide: filter,
        measure_wide: measure,
        index_cols: false,
        keep: keep.as_deref(),
        pg_vquals,
        in_clauses: rli.restrictions.cast(),
    })?;
    let gc = query::guc_costs();
    let (gran_rows, cpu_op) = (gc.granule_rows as f64, gc.operator_cost);
    let open = parts_open_cost_exact(
        SIFT_OPEN_OPS * cpu_op,
        stats_parts(b.view) - 1.0,
        b.table_rows,
        gran_rows,
        cpu_op,
    );
    let (mut startup, mut total) = (0.0, 0.0);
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
pub(super) fn export_in_lists_cost(
    ix: *mut sift_abi::HostIndexOptInfo,
    cl: *mut sift_abi::PgNode,
) -> Result<f64, SiftError> {
    Ok(in_lists_cost(index_view(ix)?, ix, false, cl.cast())?)
}
