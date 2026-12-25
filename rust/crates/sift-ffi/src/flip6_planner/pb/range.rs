//! Replaces `src/host_pg/plan_bridge_range.c`:
//! range-join selectivity (`col <@ range`), constant range extraction,
//! interval merging, and granule pruning backed by `sift-cost::range_join`.

use core::ffi::c_void;
use core::ptr;
use core::slice;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID};

use sift_host::SiftError;

use crate::agg_plan_ffi::cost::{
    SiftCardStatsView, SiftCardZone, SiftRsInterval, sift_rs_range_join_merge_intervals,
    sift_rs_range_join_sample_share,
};
use crate::agg2_planner_ffi::star_push::sift_star_coalesce_ranges;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;

use super::cost::{card_leaf_rs, cte_root_rs};
use super::price::{clause_prune_rs, lead_heap_att_rs};
use super::{
    PB_CALL_RANGE_JOIN_PRUNE, PBO_CAT_OID, PBO_EXPR_BUILD, PBO_EXPR_EXTRACT, PBO_LIST, PBO_PRED,
    PBO_RANGE_PG, PBO_SELECTIVITY, PBO_SIFT_PLAN_CALL, PBQ_CONST_INFO, PBQ_GUC_FLAGS,
    PBQ_INDEX_INFO, PBQ_MISC_NODE_INFO, PBQ_OP_FUNC_INFO, PBQ_PLANNER_INFO, PBQ_PLANNER_REL,
    PBQ_PLANNER_RT, PBQ_QUERY_INFO, PBQ_QUERY_LISTS, PBQ_REL_INFO, PBQ_REL_LISTS,
    PBQ_RESTRICT_INFO, PBQ_RTE_INFO, PBQ_TLE_INFO, PBQ_VAR_INFO, SiftPbLeafArgs, TAG_BOOLEXPR,
    TAG_CONST, TAG_LIST, TAG_OPEXPR, TAG_RELABEL, TAG_RINFO, TAG_SAOP, TAG_VAR, bms_next_member,
    list_len, list_nth, node_tag, pb_op, pb_q, pg_cat_oid, pg_lappend, pg_list_make1, pg_list_op,
    pg_pred,
};

const RTE_RELATION: u64 = 0;
const RTE_SUBQUERY: u64 = 1;
const RTE_VALUES: u64 = 5;
const RTE_CTE: u64 = 6;
const AND_EXPR: u64 = 0;
const OR_EXPR: u64 = 1;
const F_ELEM_CONTAINED_BY_RANGE: u64 = 3860;
const F_RANGE_CONTAINS_ELEM: u64 = 3858;
const F_RANGE_CONTAINS: u64 = 3859;
const F_RANGE_CONTAINED_BY: u64 = 3861;
const F_EQSEL: u64 = 101;
const SIFT_CSTAT_HAS_RANGE: u16 = 1 << 0;

pub(crate) fn range_join_strip_var(mut n: *const c_void) -> *const c_void {
    while !n.is_null() && node_tag(n) == TAG_RELABEL {
        let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, n.cast_mut(), 16);
        n = mi.p[0];
    }
    if !n.is_null() && node_tag(n) == TAG_VAR {
        let vi = super::pb_q1(PBQ_VAR_INFO, n.cast_mut());
        if vi.u[2] == 0 {
            return n;
        }
    }
    ptr::null()
}

pub(crate) fn range_join_clause_vars(
    clause: *const c_void,
    relid: u32,
) -> Option<(*const c_void, *const c_void)> {
    if node_tag(clause) != TAG_OPEXPR {
        return None;
    }
    let oi = super::pb_q1(PBQ_OP_FUNC_INFO, clause.cast_mut());
    if list_len(oi.p[0]) != 2
        || (oi.u[1] != F_ELEM_CONTAINED_BY_RANGE && oi.u[1] != F_RANGE_CONTAINS_ELEM)
    {
        return None;
    }
    let (a, b) = if oi.u[1] == F_RANGE_CONTAINS_ELEM {
        (list_nth(oi.p[0], 1), list_nth(oi.p[0], 0))
    } else {
        (list_nth(oi.p[0], 0), list_nth(oi.p[0], 1))
    };
    let col = range_join_strip_var(a);
    let rng = range_join_strip_var(b);
    if col.is_null() || rng.is_null() {
        return None;
    }
    let (mut cvi, mut rvi) = (SiftPbLeafArgs::default(), SiftPbLeafArgs::default());
    cvi.p[0] = col.cast_mut();
    rvi.p[0] = rng.cast_mut();
    pb_q(PBQ_VAR_INFO, &mut cvi);
    pb_q(PBQ_VAR_INFO, &mut rvi);
    if cvi.u[0] as u32 != relid || rvi.u[0] as u32 == relid || rvi.i[0] <= 0 {
        return None;
    }
    Some((col, rng))
}

pub(crate) fn range_join_list_vals(
    root: *mut c_void,
    mut rte: *mut c_void,
    mut resno: i32,
    allow_null: bool,
) -> Result<Option<*mut c_void>, SiftError> {
    let mut rti = super::pb_q1(PBQ_RTE_INFO, rte);
    if rti.u[0] == RTE_CTE {
        let body = cte_root_rs(root, rte);
        if body.is_null() {
            return Ok(None);
        }
        let bpi = super::pb_q1(PBQ_PLANNER_INFO, body);
        let q = bpi.p[0];
        let qi = super::pb_q1(PBQ_QUERY_INFO, q);
        let ql = super::pb_q1(PBQ_QUERY_LISTS, q);
        if (qi.u[1] & 7) != 0 || !ql.p[7].is_null() || !qi.p[1].is_null() || ql.p[6].is_null() {
            return Ok(None);
        }
        let fi = super::pb_q_sub(PBQ_MISC_NODE_INFO, ql.p[6], 20);
        if !fi.p[1].is_null() || list_len(fi.p[0]) != 1 {
            return Ok(None);
        }
        let mut te: *mut c_void = ptr::null_mut();
        for i in 0..list_len(ql.p[0]) {
            let t = list_nth(ql.p[0], i);
            let ti = super::pb_q1(PBQ_TLE_INFO, t);
            if ti.i[0] as i32 == resno && ti.u[1] == 0 {
                te = t;
            }
        }
        if te.is_null() {
            return Ok(None);
        }
        let ti = super::pb_q1(PBQ_TLE_INFO, te);
        if node_tag(ti.p[0]) != TAG_VAR {
            return Ok(None);
        }
        let vi = super::pb_q1(PBQ_VAR_INFO, ti.p[0]);
        rte = list_nth(qi.p[0], (vi.u[0] as i32) - 1);
        resno = vi.i[0] as i32;
        rti = super::pb_q1(PBQ_RTE_INFO, rte);
    }
    if rti.u[0] != RTE_VALUES || rti.p[4].is_null() {
        return Ok(None);
    }
    let mut out: *mut c_void = ptr::null_mut();
    for i in 0..list_len(rti.p[4]) {
        let row = list_nth(rti.p[4], i);
        let e = list_nth(row, resno - 1);
        if node_tag(e) != TAG_CONST {
            return Ok(None);
        }
        let ci = super::pb_q1(PBQ_CONST_INFO, e);
        if ci.u[1] != 0 {
            if !allow_null {
                return Ok(None);
            }
            continue;
        }
        out = pg_lappend(out, e)?;
    }
    Ok(Some(out))
}

pub(crate) fn range_join_dim_range_consts(
    root: *mut c_void,
    rng: *const c_void,
) -> Result<Option<*mut c_void>, SiftError> {
    let rvi = super::pb_q1(PBQ_VAR_INFO, rng.cast_mut());
    let varno = rvi.u[0] as u32;
    let varatt = rvi.i[0] as i16;

    let rta = super::pb_q_sub(PBQ_PLANNER_RT, root, varno as u64);
    if let Some(vals) = range_join_list_vals(root, rta.p[0], varatt as i32, true)? {
        return Ok(Some(vals));
    }
    let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
    let dim = if (varno as i64) < pi.i[0] {
        let pr = super::pb_q_i0(PBQ_PLANNER_REL, root, varno as i64);
        pr.p[0]
    } else {
        ptr::null_mut()
    };
    if !dim.is_null() {
        let ra = super::pb_op3(PBO_RANGE_PG, 0, root, dim, rng.cast_mut())?;
        if ra.u[0] != 0 {
            return Ok(Some(ra.p[0]));
        }
    }
    let ec = super::pb_op2(PBO_RANGE_PG, 1, root, rng.cast_mut())?;
    if ec.u[0] != 0 {
        return Ok(Some(ec.p[0]));
    }
    Ok(None)
}

pub(crate) fn range_join_rows_rs(root: *mut c_void, rel: *mut c_void) -> Result<(), SiftError> {
    let gf = super::pb_q0(PBQ_GUC_FLAGS);
    if (gf.u[0] & 1) == 0 || (gf.u[0] & 2) != 0 {
        return Ok(());
    }
    let rli = super::pb_q1(PBQ_REL_LISTS, rel);
    let joininfo = rli.p[1];
    for i in 0..list_len(joininfo) {
        let ra = super::pb_op3(PBO_RANGE_PG, 2, root, rel, list_nth(joininfo, i))?;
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
        pb_op(PBO_RANGE_PG, &mut za)?;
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
    let cvi = super::pb_q1(PBQ_VAR_INFO, col);
    let ftype = cvi.u[1] as u32;
    let floor_share = 1.0 / granules.max(1.0);

    let nr_in = list_len(ranges) as usize;
    let mut raw: Vec<SiftRsInterval> = Vec::with_capacity(nr_in.max(1));
    for i in 0..nr_in {
        let mut iv = SiftPbLeafArgs::default();
        iv.u[0] = 4; // interval_from_const(r, ftype) -> (ok, empty, lo, hi)
        iv.p[0] = list_nth(ranges, i as i32);
        iv.u[1] = ftype as u64;
        pb_op(PBO_RANGE_PG, &mut iv)?;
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
    let gf = super::pb_q0(PBQ_GUC_FLAGS);
    let max_ranges = (((gf.i[1].max(64) as u64) * 1024 / 2) / 16).clamp(1, 256) as core::ffi::c_int;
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
        ca.i[0] = cvi.i[0];
        pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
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
    pb_op(PBO_RANGE_PG, &mut pr)?;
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
        let oi = super::pb_q1(PBQ_OP_FUNC_INFO, q.cast_mut());
        if list_len(oi.p[0]) != 2 {
            return Ok(None);
        }
        let (a, b) = if oi.u[1] == F_RANGE_CONTAINS_ELEM {
            (list_nth(oi.p[0], 1), list_nth(oi.p[0], 0))
        } else if oi.u[1] == F_ELEM_CONTAINED_BY_RANGE {
            (list_nth(oi.p[0], 0), list_nth(oi.p[0], 1))
        } else {
            return Ok(None);
        };
        let v = range_join_strip_var(a);
        if v.is_null() || node_tag(b) != TAG_CONST {
            return Ok(None);
        }
        let vi = super::pb_q1(PBQ_VAR_INFO, v.cast_mut());
        if vi.u[0] as u32 != relid || vi.i[0] <= 0 {
            return Ok(None);
        }
        let ci = super::pb_q1(PBQ_CONST_INFO, b);
        let rngs = if ci.u[1] != 0 {
            ptr::null_mut()
        } else {
            pg_list_make1(b)?
        };
        return Ok(Some((v.cast_mut(), rngs)));
    }
    if tag == TAG_BOOLEXPR {
        let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, q.cast_mut(), 12);
        if mi.u[0] == OR_EXPR {
            let mut col: *mut c_void = ptr::null_mut();
            let mut col_att = 0i16;
            let mut all: *mut c_void = ptr::null_mut();
            for i in 0..list_len(mi.p[0]) {
                let Some((ac, ar)) = const_range_qual(list_nth(mi.p[0], i), relid)? else {
                    return Ok(None);
                };
                let vi = super::pb_q1(PBQ_VAR_INFO, ac);
                let att = vi.i[0] as i16;
                if !col.is_null() && att != col_att {
                    return Ok(None);
                }
                col = ac;
                col_att = att;
                all = pg_list_op(4, all, ar)?;
            }
            if !col.is_null() {
                return Ok(Some((col, all)));
            }
        }
    }
    Ok(None)
}

pub(crate) fn range_join_prune_rs(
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
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let relid = ri.u[1] as u32;
    let rli = super::pb_q1(PBQ_REL_LISTS, rel);
    let baserestrict = rli.p[0];
    let joininfo = rli.p[1];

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
            eq.p[3] = (xd as *const crate::r3_aex_ffi::agg_abi::CSiftAggXDim)
                .cast_mut()
                .cast();
            eq.p[4] = view.cast_mut().cast();
            eq.d[0] = granules;
            pb_op(PBO_RANGE_PG, &mut eq)?;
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
            let ii = super::pb_q1(PBQ_INDEX_INFO, ix.cast_mut());
            let ik = super::pb_q_sub(PBQ_MISC_NODE_INFO, ix.cast_mut(), 26);
            if xd.fatt[0] <= ii.i[0] as i32 && !ik.p[0].is_null() {
                unsafe { *ik.p[0].cast::<i16>().add((xd.fatt[0] - 1) as usize) }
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
            let rii = super::pb_q1(PBQ_RESTRICT_INFO, list_nth(joininfo, j));
            if let Some((col, rng)) = range_join_clause_vars(rii.p[0], relid) {
                let cvi = super::pb_q1(PBQ_VAR_INFO, col.cast_mut());
                if cvi.i[0] as i16 != att {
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
        let rii = super::pb_q1(PBQ_RESTRICT_INFO, list_nth(baserestrict, i));
        if let Some((col, ranges)) = const_range_qual(rii.p[0], relid)? {
            let indexed = if ix.is_null() {
                true
            } else {
                let cvi = super::pb_q1(PBQ_VAR_INFO, col);
                let mut ca = SiftPbLeafArgs::default();
                ca.u[0] = 26;
                ca.p[0] = ix.cast_mut();
                ca.i[0] = cvi.i[0];
                pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
                ca.i[0] >= 0
            };
            if indexed {
                share = share.min(prune_ranges_share(root, ix, view, granules, col, ranges)?);
            }
        }
    }
    Ok(share)
}

pub(crate) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        PB_CALL_RANGE_JOIN_PRUNE => {
            a.d[0] = range_join_prune_rs(a.p[0], a.p[1], a.p[2], a.p[3], a.p[4].cast(), a.d[0])?;
            Ok(())
        }
        1301 => {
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
        _ => Err(SiftError::InvalidParam {
            msg: format!("unknown range op {op}"),
        }),
    }
}
