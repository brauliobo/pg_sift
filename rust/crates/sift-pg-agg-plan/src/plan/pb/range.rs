//! Replaces `src/host_pg/plan_bridge_range.c`:
//! range-join selectivity (`col <@ range`), constant range extraction,
//! interval merging, and granule pruning backed by `sift-cost::range_join`.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;
use crate::plan::pb::leaf_helpers::{pb_op2, pb_op3};
use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_host::SiftError;

use crate::plan::cost::model::{
    SiftCardStatsView, SiftCardZone, SiftRsInterval, sift_rs_range_join_merge_intervals,
    sift_rs_range_join_sample_share,
};
use crate::plan::star::push::sift_star_coalesce_ranges;
use sift_pg_agg_abi::agg::CSiftAggSpec;

use super::cost::{card_leaf_rs, cte_root_rs};
use super::price::{clause_prune_rs, lead_heap_att_rs};
use super::{
    PB_TAG_BOOLEXPR as TAG_BOOLEXPR, PB_TAG_RELABEL as TAG_RELABEL, SiftPbLeafArgs, list_len,
    list_nth, node_tag, pg_lappend, pg_list_make1,
};
use crate::plan::consts::{TAG_CONST, TAG_OPEXPR, TAG_VAR};

use crate::plan::consts::F_ELEM_CONTAINED_BY_RANGE_WORD as F_ELEM_CONTAINED_BY_RANGE;
use crate::plan::consts::F_RANGE_CONTAINS_ELEM_WORD as F_RANGE_CONTAINS_ELEM;
use crate::plan::consts::{OR_EXPR, RTE_CTE, RTE_VALUES};
pub fn range_join_strip_var(mut n: *const c_void) -> *const c_void {
    while !n.is_null() && node_tag(n) == TAG_RELABEL {
        let mi = query::node_fields::relabel_arg(n.cast_mut());
        n = mi;
    }
    if !n.is_null() && node_tag(n) == TAG_VAR {
        let vi = query::var_info(n.cast_mut());
        if vi.levelsup == 0 {
            return n;
        }
    }
    ptr::null()
}

pub fn range_join_clause_vars(
    clause: *const c_void,
    relid: u32,
) -> Option<(*const c_void, *const c_void)> {
    if node_tag(clause) != TAG_OPEXPR {
        return None;
    }
    let oi = query::tail::op_func_info(clause.cast_mut());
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
    let cvi = query::var_info(col.cast_mut());
    let rvi = query::var_info(rng.cast_mut());
    if cvi.varno as u32 != relid || rvi.varno as u32 == relid || rvi.attno <= 0 {
        return None;
    }
    Some((col, rng))
}

pub fn range_join_list_vals(
    root: *mut c_void,
    mut rte: *mut c_void,
    mut resno: i32,
    allow_null: bool,
) -> Result<Option<*mut c_void>, SiftError> {
    let mut rti = query::rte_info(rte);
    if rti.kind == RTE_CTE {
        let body = cte_root_rs(root, rte);
        if body.is_null() {
            return Ok(None);
        }
        let bpi = query::planner_info(body);
        let q = bpi.parse;
        let qi = query::query_info(q);
        let ql = query::query_lists(q);
        if (qi.flags & 7) != 0
            || !ql.set_operations.is_null()
            || !qi.limit_count.is_null()
            || ql.jointree.is_null()
        {
            return Ok(None);
        }
        let fi = query::node_fields::from_expr(ql.jointree);
        if !fi.quals.is_null() || list_len(fi.from) != 1 {
            return Ok(None);
        }
        let mut te: *mut c_void = ptr::null_mut();
        for i in 0..list_len(ql.targets) {
            let t = list_nth(ql.targets, i);
            let ti = query::tail::tle_info(t);
            if ti.resno as i32 == resno && ti.junk == 0 {
                te = t;
            }
        }
        if te.is_null() {
            return Ok(None);
        }
        let ti = query::tail::tle_info(te);
        if node_tag(ti.expr) != TAG_VAR {
            return Ok(None);
        }
        let vi = query::var_info(ti.expr);
        rte = list_nth(qi.rtable, (vi.varno as i32) - 1);
        resno = vi.attno as i32;
        rti = query::rte_info(rte);
    }
    if rti.kind != RTE_VALUES || rti.values.is_null() {
        return Ok(None);
    }
    let mut out: *mut c_void = ptr::null_mut();
    for i in 0..list_len(rti.values) {
        let row = list_nth(rti.values, i);
        let e = list_nth(row, resno - 1);
        if node_tag(e) != TAG_CONST {
            return Ok(None);
        }
        let ci = query::const_info(e);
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
    root: *mut c_void,
    rng: *const c_void,
) -> Result<Option<*mut c_void>, SiftError> {
    let rvi = query::var_info(rng.cast_mut());
    let varno = rvi.varno as u32;
    let varatt = rvi.attno as i16;

    let rta = query::planner_rt(root, varno as u64);
    if let Some(vals) = range_join_list_vals(root, rta, varatt as i32, true)? {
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
        let ra = pb_op3(
            backend::sift_range::range::op_range,
            0,
            root,
            dim,
            rng.cast_mut(),
        )?;
        if ra.u[0] != 0 {
            return Ok(Some(ra.p[0]));
        }
    }
    let ec = pb_op2(
        backend::sift_range::range::op_range,
        1,
        root,
        rng.cast_mut(),
    )?;
    if ec.u[0] != 0 {
        return Ok(Some(ec.p[0]));
    }
    Ok(None)
}

pub fn range_join_rows_rs(root: *mut c_void, rel: *mut c_void) -> Result<(), SiftError> {
    let gf = query::guc_flags();
    if (gf.flags & 1) == 0 || (gf.flags & 2) != 0 {
        return Ok(());
    }
    let rli = query::rel_lists(rel);
    let joininfo = rli.joins;
    for i in 0..list_len(joininfo) {
        let _ra = pb_op3(
            backend::sift_range::range::op_range,
            2,
            root,
            rel,
            list_nth(joininfo, i),
        )?;
    }
    Ok(())
}

fn sample_intervals_share(
    view: *const SiftCardStatsView,
    leaf: u32,
    ivs: &[SiftRsInterval],
    granules: f64,
) -> Result<f64, SiftError> {
    // SAFETY: caller guarantees `view` is non-null.
    let sv = unsafe { &*view };
    let ns = sv.n_sample as usize;
    let mut zs = Vec::with_capacity(ns);
    let mut nrows = Vec::with_capacity(ns);
    // SAFETY: `sv.sample` holds `ns` readable entries.
    let samples = unsafe { slice::from_raw_parts(sv.sample, ns) };
    for (g, samp) in samples.iter().enumerate() {
        let mut za = SiftPbLeafArgs::default();
        za.u[0] = 3; // sift_card_zone(view, leaf, g)
        za.p[0] = view.cast_mut().cast();
        za.u[1] = leaf as u64;
        za.u[2] = g as u64;
        backend::sift_range::range::op_range(&mut za)?;
        zs.push(SiftCardZone {
            min: za.i[0],
            max: za.i[1],
            nnull: za.u[0] as u32,
            flags: za.u[1] as u32,
        });
        nrows.push(samp.nrows);
    }
    // SAFETY: `zs`, `nrows`, `ivs` are valid slices.
    Ok(unsafe {
        sift_rs_range_join_sample_share(
            zs.as_ptr(),
            nrows.as_ptr(),
            ns as u32,
            ivs.as_ptr(),
            ivs.len() as u32,
            granules,
        )
    })
}

fn prune_ranges_share(
    root: *mut c_void,
    ix: *const c_void,
    view: *const SiftCardStatsView,
    granules: f64,
    col: *mut c_void,
    ranges: *const c_void,
) -> Result<f64, SiftError> {
    let cvi = query::var_info(col);
    let ftype = cvi.typid as u32;
    let floor_share = 1.0 / granules.max(1.0);

    let nr_in = list_len(ranges) as usize;
    let mut raw: Vec<SiftRsInterval> = Vec::with_capacity(nr_in.max(1));
    for i in 0..nr_in {
        let mut iv = SiftPbLeafArgs::default();
        iv.u[0] = 4; // interval_from_const(r, ftype) -> (ok, empty, lo, hi)
        iv.p[0] = list_nth(ranges, i as i32);
        iv.u[1] = ftype as u64;
        backend::sift_range::range::op_range(&mut iv)?;
        if iv.u[0] == 0 {
            return Ok(1.0);
        }
        if iv.u[1] == 0 {
            raw.push(SiftRsInterval {
                lo: iv.i[0],
                hi: iv.i[1],
            });
        }
    }
    if raw.is_empty() {
        return Ok(floor_share);
    }
    // SAFETY: `raw` is non-empty valid writable slice; `SiftRsInterval` matches `SiftStarRange`.
    let nr =
        unsafe { sift_rs_range_join_merge_intervals(raw.as_mut_ptr(), raw.len() as u32) } as usize;
    raw.truncate(nr);
    let gf = query::guc_flags();
    let max_ranges =
        (((gf.work_mem.max(64) as u64) * 1024 / 2) / 16).clamp(1, 256) as core::ffi::c_int;
    let nr2 = unsafe {
        sift_star_coalesce_ranges(
            raw.as_mut_ptr().cast(),
            raw.len() as core::ffi::c_int,
            max_ranges,
        )
    } as usize;
    raw.truncate(nr2);

    if !ix.is_null()
        && let Some(sv) = unsafe { view.as_ref() }
        && sv.n_sample > 0
    {
        let mut ca = SiftPbLeafArgs::default();
        ca.u[0] = 26; // agg_index_col(ix, col->varattno)
        ca.p[0] = ix.cast_mut();
        ca.i[0] = cvi.attno;
        backend::sift_range::op_sift_call(&mut ca)?;
        if ca.i[0] >= 0 {
            let leaf = card_leaf_rs(ix, ca.i[0] as i32)?;
            if leaf >= 0 && (leaf as u32) < sv.ncols {
                return sample_intervals_share(view, leaf as u32, &raw, granules);
            }
        }
    }
    let mut pr = SiftPbLeafArgs::default();
    pr.u[0] = 6; // build union rinfos from merged intervals -> rinfos list
    pr.p[0] = root;
    pr.p[1] = col;
    pr.p[2] = raw.as_ptr().cast_mut().cast();
    pr.i[0] = raw.len() as i64;
    backend::sift_range::range::op_range(&mut pr)?;
    if pr.p[0].is_null() {
        return Ok(1.0);
    }
    let lead = if !ix.is_null() {
        lead_heap_att_rs(ix)?
    } else {
        0
    };
    let share = clause_prune_rs(root, pr.p[0], lead)?;
    Ok(share.max(floor_share).min(1.0))
}

fn const_range_qual(
    q: *const c_void,
    relid: u32,
) -> Result<Option<(*mut c_void, *mut c_void)>, SiftError> {
    let tag = node_tag(q);
    if tag == TAG_OPEXPR {
        let oi = query::tail::op_func_info(q.cast_mut());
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
        if v.is_null() || node_tag(b) != TAG_CONST {
            return Ok(None);
        }
        let vi = query::var_info(v.cast_mut());
        if vi.varno as u32 != relid || vi.attno <= 0 {
            return Ok(None);
        }
        let ci = query::const_info(b);
        let rngs = if ci.is_null != 0 {
            ptr::null_mut()
        } else {
            pg_list_make1(b)?
        };
        return Ok(Some((v.cast_mut(), rngs)));
    }
    if tag == TAG_BOOLEXPR {
        let mi = query::node_fields::boolean_expr(q.cast_mut());
        if mi.kind == OR_EXPR {
            let mut col: *mut c_void = ptr::null_mut();
            let mut col_att = 0i16;
            let mut all: *mut c_void = ptr::null_mut();
            for i in 0..list_len(mi.args) {
                let Some((ac, ar)) = const_range_qual(list_nth(mi.args, i), relid)? else {
                    return Ok(None);
                };
                let vi = query::var_info(ac);
                let att = vi.attno as i16;
                if !col.is_null() && att != col_att {
                    return Ok(None);
                }
                col = ac;
                col_att = att;
                all = pg_leaf::concat(all, ar)?;
            }
            if !col.is_null() {
                return Ok(Some((col, all)));
            }
        }
    }
    Ok(None)
}

pub fn range_join_prune_rs(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    spec: *const c_void,
    view: *const SiftCardStatsView,
    granules: f64,
) -> Result<f64, SiftError> {
    if root.is_null() || rel.is_null() || spec.is_null() {
        return Ok(1.0);
    }
    let ri = query::rel_info(rel);
    let relid = ri.relid as u32;
    let rli = query::rel_lists(rel);
    let baserestrict = rli.restrictions;
    let joininfo = rli.joins;

    let mut share = 1.0f64;
    // SAFETY: caller provides a valid `SiftAggSpec *`.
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
            // SAGG_J_INNER_EQUI / SAGG_J_SEMI_EQUI -> equi_lead_prune_share
            let mut eq = SiftPbLeafArgs::default();
            eq.u[0] = 9;
            eq.p[0] = root;
            eq.p[1] = rel;
            eq.p[2] = ix.cast_mut();
            eq.p[3] = (xd as *const sift_pg_agg_abi::agg::CSiftAggXDim)
                .cast_mut()
                .cast();
            eq.p[4] = view.cast_mut().cast();
            eq.d[0] = granules;
            backend::sift_range::range::op_range(&mut eq)?;
            if eq.u[0] == 1 {
                let iv = SiftRsInterval {
                    lo: eq.i[0],
                    hi: eq.i[1],
                };
                share = share.min(sample_intervals_share(
                    view,
                    eq.u[1] as u32,
                    &[iv],
                    granules,
                )?);
            } else if eq.u[0] == 2 {
                share = share.min(eq.d[0]);
            }
            continue;
        }
        if (xd.mode != 5 && xd.mode != 8) || xd.fsrc[0] != 0 || xd.kx[0] != 0 || xd.fatt[0] <= 0 {
            continue;
        }
        let att: i16 = if !ix.is_null() {
            let ii = query::index_info(ix.cast_mut());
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
        for j in 0..list_len(joininfo) {
            let rii = query::restrict_info(list_nth(joininfo, j));
            if let Some((col, rng)) = range_join_clause_vars(rii.clause, relid) {
                let cvi = query::var_info(col.cast_mut());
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
                        ranges,
                    )?);
                }
            }
        }
    }

    for i in 0..list_len(baserestrict) {
        let rii = query::restrict_info(list_nth(baserestrict, i));
        if let Some((col, ranges)) = const_range_qual(rii.clause, relid)? {
            let indexed = if ix.is_null() {
                true
            } else {
                let cvi = query::var_info(col);
                let mut ca = SiftPbLeafArgs::default();
                ca.u[0] = 26;
                ca.p[0] = ix.cast_mut();
                ca.i[0] = cvi.attno;
                backend::sift_range::op_sift_call(&mut ca)?;
                ca.i[0] >= 0
            };
            if indexed {
                share = share.min(prune_ranges_share(root, ix, view, granules, col, ranges)?);
            }
        }
    }
    Ok(share)
}

pub(super) fn range_join_prune(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    a.d[0] = range_join_prune_rs(a.p[0], a.p[1], a.p[2], a.p[3], a.p[4].cast(), a.d[0])?;
    Ok(())
}
pub(super) fn range_list_values(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match range_join_list_vals(a.p[0], a.p[1], a.i[0] as i32, a.u[0] != 0)? {
        Some(ls) => {
            // SAFETY: caller provides writable `List **out` in `a.p[2]`.
            unsafe { *a.p[2].cast::<*mut c_void>() = ls };
            a.u[0] = 1;
        }
        None => {
            unsafe { *a.p[2].cast::<*mut c_void>() = ptr::null_mut() };
            a.u[0] = 0;
        }
    }
    Ok(())
}
