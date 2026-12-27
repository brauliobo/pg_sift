//! Replaces `src/host_pg/plan_bridge_price.c` (sections 1-2):
//! correlation/clustering, ordering ops, key skew & top excess, grouping-sets
//! group count estimation, clause/table/index/TID pruning, and open costs.

use super::backend;
use super::backend::query;
use crate::plan::pb::leaf_helpers::{pb_op1, pb_op2};
use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::{BPCHAROID, TEXTOID, VARCHAROID};

use crate::plan::cost::pricing::{sift_rs_f6_key_skew, sift_rs_f6_key_top_excess};
use sift_cost::{
    block_share_exact, clause_share_exact, parts_open_cost_exact, tid_share_exact, var_clustered,
};
use sift_host::SiftError;

use crate::plan::cost::model::SiftCardStatsView;

use super::card_prune::{card_prune_rs, card_shape_prune_rs};
use super::cost::card_group_estimate_rs;

use super::rules::tid_bounds_rs;
use super::{
    PB_TAG_BOOLEXPR as TAG_BOOLEXPR, PB_TAG_SAOP as TAG_SAOP, SiftPbLeafArgs, bms_next_member,
    list_len, list_nth, node_tag, pg_cat_oid, pg_lappend, pg_list_free,
};
use crate::plan::consts::{TAG_CONST, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_VAR};

use crate::plan::consts::FIRST_LOW_INVALID_HEAP_ATT;
use crate::plan::consts::{AND_EXPR, F_EQSEL, OR_EXPR, SELF_ITEM_POINTER_ATTNO};
const F_SCALARLTSEL: u64 = 103;
const F_SCALARLESEL: u64 = 336;
const F_SCALARGTSEL: u64 = 104;
const F_SCALARGESEL: u64 = 337;
const SIFT_AGG_LIFT_GROUPS: f64 = 1000.0;

pub fn index_view(ix: *const c_void) -> Result<*const SiftCardStatsView, SiftError> {
    if ix.is_null() {
        return Ok(ptr::null());
    }
    let ii = query::index_info(ix.cast_mut());
    if (ii.flags & 1) != 0 {
        return Ok(ptr::null());
    }
    let mut va = SiftPbLeafArgs::default();
    va.u[0] = 34; // sift_agg_rel_card_view(ix->indexoid, false)
    va.u[1] = ii.oid;
    va.u[2] = 0;
    backend::sift_range::op_sift_call(&mut va)?;
    Ok(va.p[0].cast())
}

fn var_correlation(
    root: *mut c_void,
    var: *mut c_void,
    lead_att: i16,
    strict_lead: bool,
) -> Result<f64, SiftError> {
    if lead_att > 0 && node_tag(var) == TAG_VAR {
        let vi = query::var_info(var);
        if vi.attno as i16 == lead_att {
            return Ok(1.0);
        }
    }
    if lead_att < 0 || (strict_lead && lead_att > 0) {
        return Ok(0.0);
    }
    let sa = pb_op2(backend::core_ops::tail::stats, 5, root, var)?;
    Ok(sa.d[0])
}

pub fn ordering_op_rs(opno: u32) -> Result<bool, SiftError> {
    let rest = pg_cat_oid(1, opno as u64, 0, 0, 0)?; // get_oprrest
    Ok(matches!(
        rest,
        F_EQSEL | F_SCALARLTSEL | F_SCALARLESEL | F_SCALARGTSEL | F_SCALARGESEL
    ))
}

fn zone_answers(clause: *const c_void) -> Result<bool, SiftError> {
    match node_tag(clause) {
        TAG_BOOLEXPR => {
            let mi = query::node_fields::boolean_expr(clause.cast_mut());
            if mi.kind != OR_EXPR && mi.kind != AND_EXPR {
                return Ok(false);
            }
            for i in 0..list_len(mi.args) {
                if !zone_answers(list_nth(mi.args, i))? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        TAG_NULLTEST => Ok(true),
        TAG_OPEXPR | TAG_SAOP => {
            let oi = query::tail::op_func_info(clause.cast_mut());
            ordering_op_rs(oi.op_or_result_type as u32)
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
    let rii = query::restrict_info(ri);
    let cl = rii.clause;
    if !zone_answers(cl)? {
        return Ok(1.0);
    }
    let mut only_var: *mut c_void = ptr::null_mut();
    if node_tag(cl) == TAG_OPEXPR {
        let oi = query::tail::op_func_info(cl);
        if list_len(oi.args) == 2 {
            let a0 = list_nth(oi.args, 0);
            let a1 = list_nth(oi.args, 1);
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
        let ex = pb_op1(backend::core_ops::expr_extract, 5, cl)?;
        if list_len(ex.p[0]) == 1 {
            var_correlation(root, list_nth(ex.p[0], 0), lead_att, strict_lead)?
        } else {
            0.0
        }
    };
    let gc = query::guc_costs();
    let gran_rows = gc.granule_rows as f64;
    if rii.selectivity < 0.0 && c <= 0.7 && !rel.is_null() {
        let reli = query::rel_info(rel.cast_mut());
        if reli.tuples > 0.0 && reli.rows > 1.0 {
            let min_sel = (reli.rows / reli.tuples).min(1.0);
            if clause_share_exact(min_sel, 0.0, gran_rows) >= 0.999999 {
                return Ok(1.0);
            }
        }
    }
    let sa = pb_op2(backend::core_ops::tail::selectivity, 4, root, ri)?;
    Ok(clause_share_exact(sa.d[0], c, gran_rows))
}

pub(super) fn key_skew_or_excess(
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
    backend::core_ops::tail::stats(&mut sa)?;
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
    let _fr = pb_op1(backend::core_ops::tail::stats, 7, sa.p[1])?;
    Ok(res)
}

pub fn sets_groups_rs(
    p: *const c_void,
    group_exprs: *mut c_void,
    rows: f64,
    use_card: bool,
) -> Result<f64, SiftError> {
    let api = query::node_fields::aggplan_info(p.cast_mut());
    let root = api.root;
    let rel = api.rel;
    let spec = api.spec;
    let ix_a = pb_op1(backend::sift_range::op_sift_call, 54, p.cast_mut())?;
    let ix = ix_a.p[0];
    let lock_k = ix_a.i[0];

    let sp = query::node_fields::spec_info(spec);
    let nkeys = sp.keys;
    let nsets = sp.sets_count as usize;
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
            backend::core_ops::tail::selectivity(&mut eg)?;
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
        // SAFETY: `sp.sets` holds `nsets` readable `u32` masks.
        let masks = unsafe { core::slice::from_raw_parts(sp.sets.cast::<u32>(), nsets) };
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

pub(super) fn reported_groups_rs(
    p: *const c_void,
    group_exprs: *mut c_void,
    groups: f64,
) -> Result<f64, SiftError> {
    let api = query::node_fields::aggplan_info(p.cast_mut());
    let sp = query::node_fields::spec_info(api.spec);
    let ix_a = pb_op1(backend::sift_range::op_sift_call, 54, p.cast_mut())?;
    let lift_rows = ix_a.d[0];
    if lift_rows <= 0.0 || sp.keys == 0 {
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

pub fn clause_prune_rs(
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
    backend::sift_range::op_sift_call(&mut ba)?;
    let gc = query::guc_costs();
    Ok(block_share_exact(
        ba.d[0],
        lo,
        hi,
        lead_att != 0,
        gc.granule_rows as f64,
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

pub(super) fn table_prune_rs(
    root: *mut c_void,
    relid: u32,
    clauses: *const c_void,
    lead_att: i16,
) -> Result<f64, SiftError> {
    let gf = query::guc_flags();
    let plan_epoch = gf.path_flags;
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
    let rta = query::planner_rt(root, relid as u64);
    let rti = query::rte_info(rta);
    let reloid = rti.relid as u32;

    let pi = query::planner_info(root);
    let rel = if relid > 0 && (relid as i64) < pi.array_size {
        let pr = query::planner_rel(root, relid as i64);
        pr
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
        backend::sift_range::op_sift_call(&mut va)?;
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

pub fn lead_heap_att_rs(ix: *const c_void) -> Result<i16, SiftError> {
    if ix.is_null() {
        return Ok(0);
    }
    let ca = pb_op1(backend::sift_range::op_sift_call, 56, ix.cast_mut())?;
    Ok(ca.i[0] as i16)
}

fn clause_indexed(
    relid: u32,
    ix: *const c_void,
    tid_ok: bool,
    ri: *const c_void,
) -> Result<bool, SiftError> {
    let rii = query::restrict_info(ri.cast_mut());
    let mut ex = SiftPbLeafArgs::default();
    ex.u[0] = 1; // pull_varattnos(clause, relid, &attrs)
    ex.p[0] = rii.clause;
    ex.u[1] = relid as u64;
    backend::core_ops::expr_extract(&mut ex)?;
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
        backend::sift_range::op_sift_call(&mut ca)?;
        if ca.i[0] < 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

fn param_zone_clause(ri: *const c_void) -> Result<bool, SiftError> {
    let rii = query::restrict_info(ri.cast_mut());
    let cl = rii.clause;
    let ex = pb_op1(backend::core_ops::expr_extract, 0, cl)?;
    let t = if list_len(ex.p[0]) == 1 {
        let et = pb_op1(backend::core_ops::expr_extract, 19, list_nth(ex.p[0], 0))?;
        et.u[0] as u32
    } else {
        0
    };
    if t == 0 || t == TEXTOID || t == VARCHAROID || t == BPCHAROID {
        return Ok(false);
    }
    let ca = pb_op1(backend::sift_range::op_sift_call, 57, cl)?;
    Ok(ca.u[0] != 0)
}

pub fn f_prune(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    view: *const SiftCardStatsView,
    granules: f64,
    lead: i16,
    clauses: *mut c_void,
) -> Result<f64, SiftError> {
    let ri_info = query::rel_info(rel);
    let relid = ri_info.relid as u32;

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

pub fn index_prune_rs(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    clauses: *mut c_void,
) -> Result<f64, SiftError> {
    let view = index_view(ix)?;
    let ri = query::rel_info(rel);
    let gc = query::guc_costs();
    let granules = if let Some(sv) = unsafe { view.as_ref() } {
        (sv.total_granules.max(1)) as f64
    } else {
        (ri.tuples.max(1.0) / (gc.granule_rows as f64))
            .ceil()
            .max(1.0)
    };
    let lead = lead_heap_att_rs(ix)?;
    f_prune(root, rel, ix, view, granules, lead, clauses)
}

pub fn stats_parts(view: *const SiftCardStatsView) -> f64 {
    // SAFETY: `view` is null-checked.
    unsafe { view.as_ref() }.map_or(1.0, |sv| (sv.nfiles as f64).max(1.0))
}

pub(super) fn parts_open_cost_rs(
    base: f64,
    rel: *const c_void,
    ix: *const c_void,
    parts: f64,
) -> Result<f64, SiftError> {
    let v = index_view(ix)?;
    let ri = query::rel_info(rel.cast_mut());
    let rows = if let Some(sv) = unsafe { v.as_ref() } {
        (sv.total_live_rows.max(1)) as f64
    } else {
        ri.tuples.max(1.0)
    };
    let gc = query::guc_costs();
    Ok(parts_open_cost_exact(
        base,
        parts,
        rows,
        gc.granule_rows as f64,
        gc.operator_cost,
    ))
}

pub(super) fn export_var_clustered(
    r: *mut c_void,
    v: *mut c_void,
    ld: i16,
) -> Result<f64, SiftError> {
    let c = var_correlation(r, v, ld, true)?;
    Ok(var_clustered(c, false))
}
