//! Replaces `src/host_pg/plan_bridge_price.c` (sections 1-2):
//! correlation/clustering, ordering ops, key skew & top excess, grouping-sets
//! group count estimation, clause/table/index/TID pruning, and open costs.

use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::{BPCHAROID, TEXTOID, VARCHAROID};

use crate::flip6_planner::cost_ffi::{sift_rs_f6_key_skew, sift_rs_f6_key_top_excess};
use sift_cost::{
    block_share_exact, clause_share_exact, parts_open_cost_exact, tid_share_exact, var_clustered,
};
use sift_host::SiftError;

use crate::agg_plan_ffi::cost::SiftCardStatsView;

use super::card_prune::{card_prune_rs, card_shape_prune_rs};
use super::cost::card_group_estimate_rs;
use super::price_bytes::{agg_cost_rs, agg_price_rs, dispatch_bytes};
use super::rules::tid_bounds_rs;
use super::{
    PB_CALL_CLAUSE_PRUNE, PB_CALL_INDEX_PARTS, PB_CALL_INDEX_PRUNE, PB_CALL_KEY_SKEW,
    PB_CALL_KEY_TOP_EXCESS, PB_CALL_LEAD_HEAP_ATT, PB_CALL_PARTS_OPEN_COST,
    PB_CALL_REPORTED_GROUPS, PB_CALL_SETS_GROUPS, PB_CALL_TABLE_PRUNE, PB_CALL_VAR_CLUSTERED,
    PBO_CAT_OID, PBO_EXPR_EXTRACT, PBO_LIST, PBO_REL_OPEN_CLOSE, PBO_SELECTIVITY,
    PBO_SIFT_PLAN_CALL, PBO_STATS, PBQ_AGGPLAN_INFO, PBQ_GUC_COSTS, PBQ_GUC_FLAGS, PBQ_INDEX_INFO,
    PBQ_MISC_NODE_INFO, PBQ_OP_FUNC_INFO, PBQ_PLANNER_REL, PBQ_PLANNER_RT, PBQ_REL_INFO,
    PBQ_RESTRICT_INFO, PBQ_RTE_INFO, PBQ_SPEC_INFO, PBQ_VAR_INFO, SiftPbLeafArgs, TAG_BOOLEXPR,
    TAG_CONST, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_SAOP, TAG_VAR, bms_next_member, list_len,
    list_nth, node_tag, pb_op, pb_q, pg_cat_oid, pg_lappend, pg_list_free,
};

const F_EQSEL: u64 = 101;
const F_SCALARLTSEL: u64 = 103;
const F_SCALARLESEL: u64 = 336;
const F_SCALARGTSEL: u64 = 104;
const F_SCALARGESEL: u64 = 337;
const OR_EXPR: u64 = 1;
const AND_EXPR: u64 = 0;
const FIRST_LOW_INVALID_HEAP_ATT: i32 = -7;
const SELF_ITEM_POINTER_ATTNO: i16 = -1;
const SIFT_AGG_LIFT_GROUPS: f64 = 1000.0;

pub(crate) fn index_view(ix: *const c_void) -> Result<*const SiftCardStatsView, SiftError> {
    if ix.is_null() {
        return Ok(ptr::null());
    }
    let ii = super::pb_q1(PBQ_INDEX_INFO, ix.cast_mut());
    if (ii.u[3] & 1) != 0 {
        return Ok(ptr::null());
    }
    let mut va = SiftPbLeafArgs::default();
    va.u[0] = 34; // sift_agg_rel_card_view(ix->indexoid, false)
    va.u[1] = ii.u[0];
    va.u[2] = 0;
    pb_op(PBO_SIFT_PLAN_CALL, &mut va)?;
    Ok(va.p[0].cast())
}

fn var_correlation(
    root: *mut c_void,
    var: *mut c_void,
    lead_att: i16,
    strict_lead: bool,
) -> Result<f64, SiftError> {
    if lead_att > 0 && node_tag(var) == TAG_VAR {
        let vi = super::pb_q1(PBQ_VAR_INFO, var);
        if vi.i[0] as i16 == lead_att {
            return Ok(1.0);
        }
    }
    if lead_att < 0 || (strict_lead && lead_att > 0) {
        return Ok(0.0);
    }
    let sa = super::pb_op2(PBO_STATS, 5, root, var)?;
    Ok(sa.d[0])
}

pub(crate) fn ordering_op_rs(opno: u32) -> Result<bool, SiftError> {
    let rest = pg_cat_oid(1, opno as u64, 0, 0, 0)?; // get_oprrest
    Ok(matches!(
        rest,
        F_EQSEL | F_SCALARLTSEL | F_SCALARLESEL | F_SCALARGTSEL | F_SCALARGESEL
    ))
}

fn zone_answers(clause: *const c_void) -> Result<bool, SiftError> {
    match node_tag(clause) {
        TAG_BOOLEXPR => {
            let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, clause.cast_mut(), 12);
            if mi.u[0] != OR_EXPR && mi.u[0] != AND_EXPR {
                return Ok(false);
            }
            for i in 0..list_len(mi.p[0]) {
                if !zone_answers(list_nth(mi.p[0], i))? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        TAG_NULLTEST => Ok(true),
        TAG_OPEXPR | TAG_SAOP => {
            let oi = super::pb_q1(PBQ_OP_FUNC_INFO, clause.cast_mut());
            ordering_op_rs(oi.u[0] as u32)
        }
        _ => Ok(false),
    }
}

fn clause_share(
    root: *mut c_void,
    rel: *const c_void,
    ri: *mut c_void,
    lead_att: i16,
    strict_lead: bool,
) -> Result<f64, SiftError> {
    let rii = super::pb_q1(PBQ_RESTRICT_INFO, ri);
    let cl = rii.p[0];
    if !zone_answers(cl)? {
        return Ok(1.0);
    }
    let mut only_var: *mut c_void = ptr::null_mut();
    if node_tag(cl) == TAG_OPEXPR {
        let oi = super::pb_q1(PBQ_OP_FUNC_INFO, cl);
        if list_len(oi.p[0]) == 2 {
            let a0 = list_nth(oi.p[0], 0);
            let a1 = list_nth(oi.p[0], 1);
            let t0 = node_tag(a0);
            let t1 = node_tag(a1);
            if t0 == TAG_VAR && (t1 == TAG_CONST || t1 == TAG_PARAM) {
                only_var = a0;
            } else if t1 == TAG_VAR && (t0 == TAG_CONST || t0 == TAG_PARAM) {
                only_var = a1;
            }
        }
    }
    let c = if !only_var.is_null() {
        var_correlation(root, only_var, lead_att, strict_lead)?
    } else {
        let ex = super::pb_op1(PBO_EXPR_EXTRACT, 5, cl)?;
        if list_len(ex.p[0]) == 1 {
            var_correlation(root, list_nth(ex.p[0], 0), lead_att, strict_lead)?
        } else {
            0.0
        }
    };
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    let gran_rows = gc.u[0] as f64;
    if rii.d[0] < 0.0 && c <= 0.7 && !rel.is_null() {
        let reli = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
        if reli.d[0] > 0.0 && reli.d[1] > 1.0 {
            let min_sel = (reli.d[1] / reli.d[0]).min(1.0);
            if clause_share_exact(min_sel, 0.0, gran_rows) >= 0.999999 {
                return Ok(1.0);
            }
        }
    }
    let sa = super::pb_op2(PBO_SELECTIVITY, 4, root, ri)?;
    Ok(clause_share_exact(sa.d[0], c, gran_rows))
}

fn key_skew_or_excess(
    root: *mut c_void,
    rel: *mut c_void,
    att: i16,
    excess_args: Option<(f64, f64)>,
) -> Result<f64, SiftError> {
    if let Some((keys, _)) = excess_args
        && keys <= 0.0
    {
        return Ok(0.0);
    }
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = 6; // key_mcv(root, rel, att) -> (got, nd, null_frac, numbers_ptr, nnumbers, slot_handle)
    sa.p[0] = root;
    sa.p[1] = rel;
    sa.i[0] = att as i64;
    pb_op(PBO_STATS, &mut sa)?;
    if sa.u[0] == 0 {
        return Ok(if excess_args.is_some() { 0.0 } else { 1.0 });
    }
    let nd = sa.d[0];
    let null_frac = sa.d[1];
    let n = sa.i[0] as usize;
    let freqs = if n > 0 && !sa.p[0].is_null() {
        // SAFETY: `sa.p[0]` holds `n` readable `f32` frequencies until freed below.
        unsafe { core::slice::from_raw_parts(sa.p[0].cast::<f32>(), n) }
    } else {
        &[]
    };
    let res = match excess_args {
        Some((keys, share)) => unsafe {
            sift_rs_f6_key_top_excess(
                nd,
                null_frac,
                freqs.as_ptr(),
                freqs.len() as u32,
                keys,
                share,
            )
        },
        None => unsafe { sift_rs_f6_key_skew(nd, null_frac, freqs.as_ptr(), freqs.len() as u32) },
    };
    let fr = super::pb_op1(PBO_STATS, 7, sa.p[1])?;
    Ok(res)
}

pub(crate) fn sets_groups_rs(
    p: *const c_void,
    group_exprs: *mut c_void,
    rows: f64,
    use_card: bool,
) -> Result<f64, SiftError> {
    let api = super::pb_q1(PBQ_AGGPLAN_INFO, p.cast_mut());
    let root = api.p[0];
    let rel = api.p[1];
    let spec = api.p[2];
    let ix_a = super::pb_op1(PBO_SIFT_PLAN_CALL, 54, p.cast_mut())?;
    let ix = ix_a.p[0];
    let lock_k = ix_a.i[0];

    let sp = super::pb_q1(PBQ_SPEC_INFO, spec);
    let nkeys = sp.i[0];
    let nsets = sp.i[2] as usize;
    let mut total = 0.0f64;

    let est_one = |exprs: *mut c_void| -> Result<f64, SiftError> {
        if use_card {
            card_group_estimate_rs(root, rel, ix, exprs, rows)
        } else {
            let mut eg = SiftPbLeafArgs::default();
            eg.u[0] = 5;
            eg.p[0] = root;
            eg.p[1] = exprs;
            eg.d[0] = rows;
            pb_op(PBO_SELECTIVITY, &mut eg)?;
            Ok(eg.d[0])
        }
    };

    if nsets == 0 {
        total = if nkeys == 0 {
            1.0
        } else {
            est_one(group_exprs)?
        };
    } else {
        // SAFETY: `sp.p[0]` holds `nsets` readable `u32` masks.
        let masks = unsafe { core::slice::from_raw_parts(sp.p[0].cast::<u32>(), nsets) };
        let nge = list_len(group_exprs);
        for &mask in masks {
            if mask == 0 {
                total += 1.0;
                continue;
            }
            let mut set_exprs: *mut c_void = ptr::null_mut();
            for j in 0..nge {
                if (mask & (1u32 << j)) != 0 {
                    set_exprs = pg_lappend(set_exprs, list_nth(group_exprs, j))?;
                }
            }
            if set_exprs.is_null() {
                total += 1.0;
            } else {
                let g = est_one(set_exprs);
                let _ = pg_list_free(set_exprs);
                total += g?;
            }
        }
    }
    Ok(if lock_k > 0 {
        total.min(lock_k as f64)
    } else {
        total
    })
}

fn reported_groups_rs(
    p: *const c_void,
    group_exprs: *mut c_void,
    groups: f64,
) -> Result<f64, SiftError> {
    let api = super::pb_q1(PBQ_AGGPLAN_INFO, p.cast_mut());
    let sp = super::pb_q1(PBQ_SPEC_INFO, api.p[2]);
    let ix_a = super::pb_op1(PBO_SIFT_PLAN_CALL, 54, p.cast_mut())?;
    let lift_rows = ix_a.d[0];
    if lift_rows <= 0.0 || sp.i[0] == 0 {
        return Ok(groups);
    }
    let lifted = sets_groups_rs(p, group_exprs, lift_rows, true)?;
    Ok(groups.max(lifted.min(groups + SIFT_AGG_LIFT_GROUPS)))
}

fn clauses_prune(
    root: *mut c_void,
    rel: *const c_void,
    clauses: *const c_void,
    lead_att: i16,
    strict_lead: bool,
) -> Result<f64, SiftError> {
    let mut share = 1.0f64;
    for i in 0..list_len(clauses) {
        share *= clause_share(root, rel, list_nth(clauses, i), lead_att, strict_lead)?;
    }
    Ok(share)
}

pub(crate) fn clause_prune_rs(
    root: *mut c_void,
    clauses: *const c_void,
    lead_att: i16,
) -> Result<f64, SiftError> {
    clauses_prune(root, ptr::null(), clauses, lead_att, true)
}

fn tid_share(view: *const SiftCardStatsView, lo: u64, hi: u64) -> f64 {
    // SAFETY: `view` is null-checked.
    let Some(sv) = (unsafe { view.as_ref() }) else {
        return -1.0;
    };
    if sv.n_sample == 0 {
        return -1.0;
    }
    let ns = sv.n_sample as usize;
    // SAFETY: `sv.sample` holds `ns` readable `SiftSampleGranule`.
    let samples = unsafe { core::slice::from_raw_parts(sv.sample, ns) };
    let mins: Vec<u64> = samples.iter().map(|s| s.tid_min).collect();
    let maxs: Vec<u64> = samples.iter().map(|s| s.tid_max).collect();
    tid_share_exact(&mins, &maxs, lo, hi)
}

fn block_share(reloid: u32, lo: u64, hi: u64, lead_att: i16) -> Result<f64, SiftError> {
    let mut ba = SiftPbLeafArgs::default();
    ba.u[0] = 55; // table_open(NoLock) + sift_vis_nblocks + table_close(NoLock)
    ba.u[1] = reloid as u64;
    pb_op(PBO_SIFT_PLAN_CALL, &mut ba)?;
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    Ok(block_share_exact(
        ba.d[0],
        lo,
        hi,
        lead_att != 0,
        gc.u[0] as f64,
    ))
}

#[derive(Copy, Clone, Default)]
struct TblPruneMemo {
    root: usize,
    plan_epoch: u64,
    relid: u32,
    clauses: usize,
    nclauses: i32,
    lead_att: i16,
    share: f64,
}

thread_local! {
    static TBL_PRUNE_MEMO: RefCell<([TblPruneMemo; 8], usize)> =
        RefCell::new(([TblPruneMemo::default(); 8], 0));
}

fn table_prune_rs(
    root: *mut c_void,
    relid: u32,
    clauses: *const c_void,
    lead_att: i16,
) -> Result<f64, SiftError> {
    let gf = super::pb_q0(PBQ_GUC_FLAGS);
    let plan_epoch = gf.u[2];
    let nclauses = list_len(clauses);
    if plan_epoch != 0 {
        let hit = TBL_PRUNE_MEMO.with(|m| {
            let (arr, _) = *m.borrow();
            arr.iter()
                .find(|e| {
                    e.plan_epoch == plan_epoch
                        && e.root == root as usize
                        && e.relid == relid
                        && e.clauses == clauses as usize
                        && e.nclauses == nclauses
                        && e.lead_att == lead_att
                })
                .map(|e| e.share)
        });
        if let Some(sh) = hit {
            return Ok(sh);
        }
    }
    let rta = super::pb_q_sub(PBQ_PLANNER_RT, root, relid as u64);
    let rti = super::pb_q1(PBQ_RTE_INFO, rta.p[0]);
    let reloid = rti.u[3] as u32;

    let pi = super::pb_q1(super::PBQ_PLANNER_INFO, root);
    let rel = if relid > 0 && (relid as i64) < pi.i[0] {
        let pr = super::pb_q_i0(PBQ_PLANNER_REL, root, relid as i64);
        pr.p[0]
    } else {
        ptr::null_mut()
    };

    let (bounded, lo, hi, rest) = tid_bounds_rs(relid, clauses)?;
    let share = if !bounded {
        clauses_prune(root, rel, clauses, lead_att, false)?
    } else {
        let mut va = SiftPbLeafArgs::default();
        va.u[0] = 34; // sift_agg_rel_card_view(reloid, true)
        va.u[1] = reloid as u64;
        va.u[2] = 1;
        pb_op(PBO_SIFT_PLAN_CALL, &mut va)?;
        let ts = tid_share(va.p[0].cast(), lo, hi);
        let base_sh = if ts >= 0.0 {
            ts
        } else {
            block_share(reloid, lo, hi, lead_att)?
        };
        base_sh * clauses_prune(root, rel, rest, lead_att, false)?
    };
    if plan_epoch != 0 {
        TBL_PRUNE_MEMO.with(|m| {
            let mut bm = m.borrow_mut();
            let idx = bm.1;
            bm.0[idx] = TblPruneMemo {
                root: root as usize,
                plan_epoch,
                relid,
                clauses: clauses as usize,
                nclauses,
                lead_att,
                share,
            };
            bm.1 = (idx + 1) & 7;
        });
    }
    Ok(share)
}

pub(crate) fn lead_heap_att_rs(ix: *const c_void) -> Result<i16, SiftError> {
    if ix.is_null() {
        return Ok(0);
    }
    let ca = super::pb_op1(PBO_SIFT_PLAN_CALL, 56, ix.cast_mut())?;
    Ok(ca.i[0] as i16)
}

fn clause_indexed(
    relid: u32,
    ix: *const c_void,
    tid_ok: bool,
    ri: *const c_void,
) -> Result<bool, SiftError> {
    let rii = super::pb_q1(PBQ_RESTRICT_INFO, ri.cast_mut());
    let mut ex = SiftPbLeafArgs::default();
    ex.u[0] = 1; // pull_varattnos(clause, relid, &attrs)
    ex.p[0] = rii.p[0];
    ex.u[1] = relid as u64;
    pb_op(PBO_EXPR_EXTRACT, &mut ex)?;
    let attrs = ex.p[0];
    let mut a = -1;
    loop {
        a = bms_next_member(attrs, a);
        if a < 0 {
            break;
        }
        let att = (a + FIRST_LOW_INVALID_HEAP_ATT) as i16;
        if tid_ok && att == SELF_ITEM_POINTER_ATTNO {
            continue;
        }
        let mut ca = SiftPbLeafArgs::default();
        ca.u[0] = 26;
        ca.p[0] = ix.cast_mut();
        ca.i[0] = att as i64;
        pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
        if ca.i[0] < 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

fn param_zone_clause(ri: *const c_void) -> Result<bool, SiftError> {
    let rii = super::pb_q1(PBQ_RESTRICT_INFO, ri.cast_mut());
    let cl = rii.p[0];
    let ex = super::pb_op1(PBO_EXPR_EXTRACT, 0, cl)?;
    let t = if list_len(ex.p[0]) == 1 {
        let et = super::pb_op1(PBO_EXPR_EXTRACT, 19, list_nth(ex.p[0], 0))?;
        et.u[0] as u32
    } else {
        0
    };
    if t == 0 || t == TEXTOID || t == VARCHAROID || t == BPCHAROID {
        return Ok(false);
    }
    let ca = super::pb_op1(PBO_SIFT_PLAN_CALL, 57, cl)?;
    Ok(ca.u[0] != 0)
}

pub(crate) fn f_prune(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    view: *const SiftCardStatsView,
    granules: f64,
    lead: i16,
    clauses: *mut c_void,
) -> Result<f64, SiftError> {
    let ri_info = super::pb_q1(PBQ_REL_INFO, rel);
    let relid = ri_info.u[1] as u32;

    let mut ixc: *mut c_void = ptr::null_mut();
    for i in 0..list_len(clauses) {
        let ri = list_nth(clauses, i);
        if clause_indexed(relid, ix, !view.is_null(), ri)? {
            ixc = pg_lappend(ixc, ri)?;
        }
    }
    let (zones, mut rest) = card_prune_rs(root, rel, ix, view, ixc)?;
    let (tbounded, lo, hi, others) = tid_bounds_rs(relid, rest)?;
    let tids = if tbounded {
        tid_share(view, lo, hi)
    } else {
        -1.0
    };
    if tids >= 0.0 {
        rest = others;
    }
    let (shape_sh, rest2) = card_shape_prune_rs(root, rel, ix, view, rest)?;
    let mut share =
        shape_sh * (if zones < 0.0 { 1.0 } else { zones }) * (if tids < 0.0 { 1.0 } else { tids });
    for i in 0..list_len(rest2) {
        let ri = list_nth(rest2, i);
        let eff_lead = if lead > 0 || (!view.is_null() && param_zone_clause(ri)?) {
            lead
        } else {
            -1
        };
        share *= clause_share(root, rel, ri, eff_lead, true)?;
    }
    Ok(share.max(1.0 / granules).min(1.0))
}

pub(crate) fn index_prune_rs(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    clauses: *mut c_void,
) -> Result<f64, SiftError> {
    let view = index_view(ix)?;
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    let granules = if let Some(sv) = unsafe { view.as_ref() } {
        (sv.total_granules.max(1)) as f64
    } else {
        (ri.d[0].max(1.0) / (gc.u[0] as f64)).ceil().max(1.0)
    };
    let lead = lead_heap_att_rs(ix)?;
    f_prune(root, rel, ix, view, granules, lead, clauses)
}

pub(crate) fn stats_parts(view: *const SiftCardStatsView) -> f64 {
    // SAFETY: `view` is null-checked.
    unsafe { view.as_ref() }.map_or(1.0, |sv| (sv.nfiles as f64).max(1.0))
}

fn parts_open_cost_rs(
    base: f64,
    rel: *const c_void,
    ix: *const c_void,
    parts: f64,
) -> Result<f64, SiftError> {
    let v = index_view(ix)?;
    let ri = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
    let rows = if let Some(sv) = unsafe { v.as_ref() } {
        (sv.total_live_rows.max(1)) as f64
    } else {
        ri.d[0].max(1.0)
    };
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    Ok(parts_open_cost_exact(
        base,
        parts,
        rows,
        gc.u[0] as f64,
        gc.d[0],
    ))
}

pub(crate) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        PB_CALL_VAR_CLUSTERED => {
            let c = var_correlation(a.p[0], a.p[1], a.i[0] as i16, true)?;
            a.d[0] = var_clustered(c, false);
            Ok(())
        }
        PB_CALL_KEY_SKEW => {
            a.d[0] = key_skew_or_excess(a.p[0], a.p[1], a.i[0] as i16, None)?;
            Ok(())
        }
        PB_CALL_KEY_TOP_EXCESS => {
            a.d[0] = key_skew_or_excess(a.p[0], a.p[1], a.i[0] as i16, Some((a.d[0], a.d[1])))?;
            Ok(())
        }
        PB_CALL_SETS_GROUPS => {
            a.d[0] = sets_groups_rs(a.p[0], a.p[1], a.d[0], a.u[0] != 0)?;
            Ok(())
        }
        PB_CALL_REPORTED_GROUPS => super::set_f(a, reported_groups_rs(a.p[0], a.p[1], a.d[0])),
        PB_CALL_CLAUSE_PRUNE => super::set_f(a, clause_prune_rs(a.p[0], a.p[1], a.i[0] as i16)),
        PB_CALL_TABLE_PRUNE => super::set_f(
            a,
            table_prune_rs(a.p[0], a.u[0] as u32, a.p[1], a.i[0] as i16),
        ),
        PB_CALL_LEAD_HEAP_ATT => super::set_i(a, lead_heap_att_rs(a.p[0]).map(i64::from)),
        PB_CALL_INDEX_PRUNE => super::set_f(a, index_prune_rs(a.p[0], a.p[1], a.p[2], a.p[3])),
        PB_CALL_PARTS_OPEN_COST => {
            super::set_f(a, parts_open_cost_rs(a.d[0], a.p[0], a.p[1], a.d[1]))
        }
        PB_CALL_INDEX_PARTS => super::set_f(a, index_view(a.p[0]).map(stats_parts)),
        _ => dispatch_bytes(op, a),
    }
}
