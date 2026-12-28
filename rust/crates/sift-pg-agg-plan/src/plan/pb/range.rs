use super::PB_TAG_BOOLEXPR as TAG_BOOLEXPR;
use super::PB_TAG_RELABEL as TAG_RELABEL;
use super::backend;
use super::backend::query;
use super::cost::{card_leaf_rs, cte_root_rs};
use super::price::{clause_prune_rs, lead_heap_att_rs};
use super::{list_len, list_nth, node_tag, pg_lappend, pg_list_make1};
use crate::plan::consts::F_ELEM_CONTAINED_BY_RANGE_WORD as F_ELEM_CONTAINED_BY_RANGE;
use crate::plan::consts::F_RANGE_CONTAINS_ELEM_WORD as F_RANGE_CONTAINS_ELEM;
use crate::plan::consts::{OR_EXPR, RTE_CTE, RTE_VALUES, TAG_CONST, TAG_OPEXPR, TAG_VAR};
use crate::plan::cost::model::{
    SiftCardStatsView, SiftCardZone, SiftRsInterval, sift_rs_range_join_merge_intervals,
    sift_rs_range_join_sample_share,
};
use crate::plan::host::pg;
use crate::plan::star::push::sift_star_coalesce_ranges;
use core::{ptr, slice};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_base::guard::opt_slice;
pub fn range_join_strip_var(mut n: *const sift_abi::PgNode) -> *const sift_abi::PgNode {
    while !n.is_null() && node_tag(n.cast()) == TAG_RELABEL {
        let mi = query::node_fields::relabel_arg(n.cast_mut());
        n = mi;
    }
    if !n.is_null() && node_tag(n.cast()) == TAG_VAR {
        let vi = query::var_info(n.cast_mut().cast());
        if vi.levelsup == 0 {
            return n;
        }
    }
    ptr::null()
}
pub fn range_join_clause_vars(
    clause: *const sift_abi::PgNode,
    relid: u32,
) -> Option<(*const sift_abi::PgNode, *const sift_abi::PgNode)> {
    if node_tag(clause.cast()) != TAG_OPEXPR {
        return None;
    }
    let oi = query::tail::op_func_info(clause.cast_mut().cast());
    if list_len(oi.args) != 2
        || (oi.function != F_ELEM_CONTAINED_BY_RANGE && oi.function != F_RANGE_CONTAINS_ELEM)
    {
        return None;
    }
    let (a, b) = if oi.function == F_RANGE_CONTAINS_ELEM {
        (list_nth(oi.args, 1), list_nth(oi.args, 0))
    } else {
        (list_nth(oi.args, 0), list_nth(oi.args, 1))
    };
    let col = range_join_strip_var(a);
    let rng = range_join_strip_var(b);
    if col.is_null() || rng.is_null() {
        return None;
    }
    let cvi = query::var_info(col.cast_mut().cast());
    let rvi = query::var_info(rng.cast_mut().cast());
    if cvi.varno as u32 != relid || rvi.varno as u32 == relid || rvi.attno <= 0 {
        return None;
    }
    Some((col, rng))
}
pub fn range_join_list_vals(
    root: *mut sift_abi::HostPlannerInfo,
    mut rte: *mut sift_abi::PgNode,
    mut resno: i32,
    allow_null: bool,
) -> Result<Option<*mut sift_abi::PgNode>, SiftError> {
    let mut rti = query::rte_info(rte.cast());
    if rti.kind == RTE_CTE {
        let body = cte_root_rs(root, rte.cast());
        if body.is_null() {
            return Ok(None);
        }
        let bpi = query::planner_info(body.cast());
        let q = bpi.parse;
        let qi = query::query_info(q.cast());
        let ql = query::query_lists(q.cast());
        if (qi.flags & 7) != 0
            || !ql.set_operations.is_null()
            || !qi.limit_count.is_null()
            || ql.jointree.is_null()
        {
            return Ok(None);
        }
        let fi = query::node_fields::from_expr(ql.jointree);
        if !fi.quals.is_null() || list_len(fi.from.cast()) != 1 {
            return Ok(None);
        }
        let mut te: *mut sift_abi::PgNode = ptr::null_mut();
        for i in 0..list_len(ql.targets.cast()) {
            let t = list_nth(ql.targets.cast(), i);
            let ti = query::tail::tle_info(t.cast());
            if ti.resno as i32 == resno && ti.junk == 0 {
                te = t;
            }
        }
        if te.is_null() {
            return Ok(None);
        }
        let ti = query::tail::tle_info(te.cast());
        if node_tag(ti.expr) != TAG_VAR {
            return Ok(None);
        }
        let vi = query::var_info(ti.expr.cast());
        rte = (list_nth(qi.rtable.cast(), (vi.varno as i32) - 1)).cast();
        resno = vi.attno as i32;
        rti = query::rte_info(rte.cast());
    }
    if rti.kind != RTE_VALUES || rti.values.is_null() {
        return Ok(None);
    }
    let mut out: *mut sift_abi::PgNode = ptr::null_mut();
    for i in 0..list_len(rti.values.cast()) {
        let row = list_nth(rti.values.cast(), i);
        let e = list_nth(row.cast(), resno - 1);
        if node_tag(e.cast()) != TAG_CONST {
            return Ok(None);
        }
        let ci = query::const_info(e.cast());
        if ci.is_null != 0 {
            if !allow_null {
                return Ok(None);
            }
            continue;
        }
        out = pg_lappend(out, e)?;
    }
    Ok(Some(out))
}
pub fn range_join_dim_range_consts(
    root: *mut sift_abi::HostPlannerInfo,
    rng: *const sift_abi::PgNode,
) -> Result<Option<*mut sift_abi::PgNode>, SiftError> {
    let rvi = query::var_info(rng.cast_mut().cast());
    let varno = rvi.varno as u32;
    let varatt = rvi.attno as i16;
    let rta = query::planner_rt(root, varno as u64);
    if let Some(vals) = range_join_list_vals(root, rta.cast(), varatt as i32, true)? {
        return Ok(Some(vals));
    }
    let pi = query::planner_info(root);
    let dim = if (varno as i64) < pi.array_size {
        let pr = query::planner_rel(root, varno as i64);
        pr
    } else {
        ptr::null_mut()
    };
    if !dim.is_null() {
        let mut ra = backend::sift_range::range::RangeDimension {
            root: root.cast(),
            dimension: dim.cast(),
            variable: rng.cast_mut(),
            ..Default::default()
        };
        ra.execute()?;
        if ra.found != 0 {
            return Ok(Some(ra.root.cast()));
        }
    }
    let mut ec = backend::sift_range::range::RangeVar {
        root: root.cast(),
        variable: rng.cast_mut(),
        ..Default::default()
    };
    ec.execute()?;
    if ec.matches != 0 {
        return Ok(Some(ec.root.cast()));
    }
    Ok(None)
}
pub fn range_join_rows_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<(), SiftError> {
    let gf = query::guc_flags();
    if (gf.flags & 1) == 0 || (gf.flags & 2) != 0 {
        return Ok(());
    }
    let rli = query::rel_lists(rel.cast());
    let joininfo = rli.joins;
    for i in 0..list_len(joininfo.cast()) {
        backend::sift_range::range::tail::RangeClause {
            root: root.cast(),
            relation: rel.cast(),
            restriction: list_nth(joininfo.cast(), i),
        }
        .execute()?;
    }
    Ok(())
}
fn sample_intervals_share(
    view: *const SiftCardStatsView,
    leaf: u32,
    ivs: &[SiftRsInterval],
    granules: f64,
) -> Result<f64, SiftError> {
    unsafe {
        let sv = &*view;
        let ns = sv.n_sample as usize;
        let mut zs = Vec::with_capacity(ns);
        let mut nrows = Vec::with_capacity(ns);
        let samples = slice::from_raw_parts(sv.sample, ns);
        for (g, samp) in samples.iter().enumerate() {
            let mut za = backend::sift_range::range::tail::RangeStats::default();
            za.relation = view.cast_mut().cast();
            za.flags = leaf as u64;
            za.column = g as u64;
            za.execute()?;
            zs.push(SiftCardZone {
                min: za.min,
                max: za.max,
                nnull: za.nulls as u32,
                flags: za.flags as u32,
            });
            nrows.push(samp.nrows);
        }
        Ok(sift_rs_range_join_sample_share(
            opt_slice(zs.as_ptr(), (ns as u32) as usize),
            opt_slice(nrows.as_ptr(), (ns as u32) as usize),
            ns as u32,
            &ivs,
            ivs.len() as u32,
            granules,
        ))
    }
}
fn prune_ranges_share(
    root: *mut sift_abi::HostPlannerInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    view: *const SiftCardStatsView,
    granules: f64,
    col: *mut sift_abi::PgNode,
    ranges: *const sift_abi::PgList,
) -> Result<f64, SiftError> {
    unsafe {
        let cvi = query::var_info(col.cast());
        let ftype = cvi.typid as u32;
        let floor_share = 1.0 / granules.max(1.0);
        let nr_in = list_len(ranges.cast()) as usize;
        let mut raw: Vec<SiftRsInterval> = Vec::with_capacity(nr_in.max(1));
        for i in 0..nr_in {
            let mut iv = backend::sift_range::range::tail::RangeBound::default();
            iv.constant = list_nth(ranges.cast(), i as i32);
            iv.type_id = ftype as u64;
            iv.execute()?;
            if iv.valid == 0 {
                return Ok(1.0);
            }
            if iv.type_id == 0 {
                raw.push(SiftRsInterval {
                    lo: iv.low,
                    hi: iv.high,
                });
            }
        }
        if raw.is_empty() {
            return Ok(floor_share);
        }
        let nr = sift_rs_range_join_merge_intervals(raw.as_mut_ptr(), raw.len() as u32) as usize;
        raw.truncate(nr);
        let gf = query::guc_flags();
        let max_ranges =
            (((gf.work_mem.max(64) as u64) * 1024 / 2) / 16).clamp(1, 256) as core::ffi::c_int;
        let nr2 = sift_star_coalesce_ranges(
            raw.as_mut_ptr().cast(),
            raw.len() as core::ffi::c_int,
            max_ranges,
        ) as usize;
        raw.truncate(nr2);
        if !ix.is_null()
            && let Some(sv) = view.as_ref()
            && sv.n_sample > 0
        {
            let ca = backend::sift_range::index_column(ix.cast_mut(), cvi.attno, 0)?;
            if ca.column >= 0 {
                let leaf = card_leaf_rs(ix, ca.column as i32)?;
                if leaf >= 0 && (leaf as u32) < sv.ncols {
                    return sample_intervals_share(view, leaf as u32, &raw, granules);
                }
            }
        }
        let mut pr = backend::sift_range::range::tail::MergeClause::default();
        pr.root = root.cast();
        pr.clause = col.cast();
        pr.merge = raw.as_ptr().cast_mut().cast();
        pr.count = raw.len() as i64;
        pr.execute()?;
        if pr.root.is_null() {
            return Ok(1.0);
        }
        let lead = if !ix.is_null() {
            lead_heap_att_rs(ix)?
        } else {
            0
        };
        let share = clause_prune_rs(root, pr.root.cast(), lead)?;
        Ok(share.max(floor_share).min(1.0))
    }
}
fn const_range_qual(
    q: *const sift_abi::PgNode,
    relid: u32,
) -> Result<Option<(*mut sift_abi::PgNode, *mut sift_abi::PgNode)>, SiftError> {
    let tag = node_tag(q.cast());
    if tag == TAG_OPEXPR {
        let oi = query::tail::op_func_info(q.cast_mut().cast());
        if list_len(oi.args) != 2 {
            return Ok(None);
        }
        let (a, b) = if oi.function == F_RANGE_CONTAINS_ELEM {
            (list_nth(oi.args, 1), list_nth(oi.args, 0))
        } else if oi.function == F_ELEM_CONTAINED_BY_RANGE {
            (list_nth(oi.args, 0), list_nth(oi.args, 1))
        } else {
            return Ok(None);
        };
        let v = range_join_strip_var(a);
        if v.is_null() || node_tag(b.cast()) != TAG_CONST {
            return Ok(None);
        }
        let vi = query::var_info(v.cast_mut().cast());
        if vi.varno as u32 != relid || vi.attno <= 0 {
            return Ok(None);
        }
        let ci = query::const_info(b.cast());
        let rngs = if ci.is_null != 0 {
            ptr::null_mut()
        } else {
            pg_list_make1(b)?
        };
        return Ok(Some((v.cast_mut(), rngs)));
    }
    if tag == TAG_BOOLEXPR {
        let mi = query::node_fields::boolean_expr(q.cast_mut().cast());
        if mi.kind == OR_EXPR {
            let mut col: *mut sift_abi::PgNode = ptr::null_mut();
            let mut col_att = 0i16;
            let mut all: *mut sift_abi::PgNode = ptr::null_mut();
            for i in 0..list_len(mi.args) {
                let Some((ac, ar)) = const_range_qual(list_nth(mi.args, i).cast(), relid)? else {
                    return Ok(None);
                };
                let vi = query::var_info(ac.cast());
                let att = vi.attno as i16;
                if !col.is_null() && att != col_att {
                    return Ok(None);
                }
                col = ac;
                col_att = att;
                all = pg::concat(all, ar)?;
            }
            if !col.is_null() {
                return Ok(Some((col, all)));
            }
        }
    }
    Ok(None)
}
pub fn range_join_prune_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    spec: *const CSiftAggSpec,
    view: *const SiftCardStatsView,
    granules: f64,
) -> Result<f64, SiftError> {
    if root.is_null() || rel.is_null() || spec.is_null() {
        return Ok(1.0);
    }
    let ri = query::rel_info(rel.cast());
    let relid = ri.relid as u32;
    let rli = query::rel_lists(rel.cast());
    let baserestrict = rli.restrictions;
    let joininfo = rli.joins;
    let mut share = 1.0f64;
    let sp = unsafe { &*spec.cast::<CSiftAggSpec>() };
    let ext = if sp.ext.is_null() {
        None
    } else {
        Some(unsafe { &*sp.ext })
    };
    let ndims = ext.map_or(0, |e| e.ndims.max(0) as usize);
    for d in 0..ndims {
        let xd = &ext.unwrap().dim[d];
        if matches!(xd.mode, 6 | 7 | 10 | 11) {
            break; // sift_star_preserves_dim
        }
        if xd.mode == 1 || xd.mode == 3 {
            let mut eq = backend::sift_range::range::tail::RangeIndex::default();
            eq.root = root.cast();
            eq.relation = rel.cast();
            eq.metadata = ix.cast_mut();
            eq.details = (xd as *const sift_pg_agg_abi::agg::CSiftAggXDim)
                .cast_mut()
                .cast();
            eq.view = view.cast_mut().cast();
            eq.cost = granules;
            eq.execute()?;
            if eq.valid == 1 {
                let iv = SiftRsInterval {
                    lo: eq.index,
                    hi: eq.count,
                };
                share = share.min(sample_intervals_share(
                    view,
                    eq.flags as u32,
                    &[iv],
                    granules,
                )?);
            } else if eq.valid == 2 {
                share = share.min(eq.cost);
            }
            continue;
        }
        if (xd.mode != 5 && xd.mode != 8) || xd.fsrc[0] != 0 || xd.kx[0] != 0 || xd.fatt[0] <= 0 {
            continue;
        }
        let att: i16 = if !ix.is_null() {
            let ii = query::index_info(ix.cast_mut().cast());
            let ik = query::node_fields::index_keys(ix.cast_mut());
            if xd.fatt[0] <= ii.columns as i32 && !ik.is_null() {
                unsafe { *ik.cast::<i16>().add((xd.fatt[0] - 1) as usize) }
            } else {
                0
            }
        } else {
            xd.fatt[0] as i16
        };
        if att <= 0 {
            continue;
        }
        for j in 0..list_len(joininfo.cast()) {
            let rii = query::restrict_info(list_nth(joininfo.cast(), j).cast());
            if let Some((col, rng)) = range_join_clause_vars(rii.clause.cast_const().cast(), relid)
            {
                let cvi = query::var_info(col.cast_mut().cast());
                if cvi.attno as i16 != att {
                    continue;
                }
                if let Some(ranges) = range_join_dim_range_consts(root, rng)? {
                    share = share.min(prune_ranges_share(
                        root,
                        ix,
                        view,
                        granules,
                        col.cast_mut(),
                        ranges.cast(),
                    )?);
                }
            }
        }
    }
    for i in 0..list_len(baserestrict.cast()) {
        let rii = query::restrict_info(list_nth(baserestrict.cast(), i).cast());
        if let Some((col, ranges)) = const_range_qual(rii.clause.cast_const().cast(), relid)? {
            let indexed = if ix.is_null() {
                true
            } else {
                let cvi = query::var_info(col.cast());
                let ca = backend::sift_range::index_column(ix.cast_mut(), cvi.attno, 0)?;
                ca.column >= 0
            };
            if indexed {
                share = share.min(prune_ranges_share(
                    root,
                    ix,
                    view,
                    granules,
                    col,
                    ranges.cast(),
                )?);
            }
        }
    }
    Ok(share)
}
