//! Replaces `src/host_pg/plan_bridge_price.c` (sections 1-2):
//! correlation/clustering, ordering ops, key skew & top excess, grouping-sets
//! group count estimation, clause/table/index/TID pruning, and open costs.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;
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
    PB_TAG_BOOLEXPR as TAG_BOOLEXPR, PB_TAG_SAOP as TAG_SAOP, bms_next_member, list_len, list_nth,
    node_tag, pg_lappend, pg_list_free,
};
use crate::plan::consts::{TAG_CONST, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_VAR};

use crate::plan::consts::FIRST_LOW_INVALID_HEAP_ATT;
use crate::plan::consts::{AND_EXPR, F_EQSEL, OR_EXPR, SELF_ITEM_POINTER_ATTNO};
const F_SCALARLTSEL: u64 = 103;
const F_SCALARLESEL: u64 = 336;
const F_SCALARGTSEL: u64 = 104;
const F_SCALARGESEL: u64 = 337;
const SIFT_AGG_LIFT_GROUPS: f64 = 1000.0;

pub fn index_view(
    ix: *const sift_abi::HostIndexOptInfo,
) -> Result<*const SiftCardStatsView, SiftError> {
    if ix.is_null() {
        return Ok(ptr::null());
    }
    let ii = query::index_info(ix.cast_mut().cast());
    if (ii.flags & 1) != 0 {
        return Ok(ptr::null());
    }
    let va = backend::sift_range::relation_cardinality(ii.oid, 0)?;
    Ok(va.cast())
}

fn var_correlation(
    root: *mut sift_abi::HostPlannerInfo,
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
    Ok(pg_leaf::variable_stats(root.cast(), var, 2, 0.0)?.value)
}

pub fn ordering_op_rs(opno: u32) -> Result<bool, SiftError> {
    let rest = pg_leaf::operator_info(opno as u64)?.restriction; // get_oprrest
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
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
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
        let ex = backend::core_ops::unique_vars(cl)?;
        if list_len(ex) == 1 {
            var_correlation(root, list_nth(ex, 0), lead_att, strict_lead)?
        } else {
            0.0
        }
    };
    let gc = query::guc_costs();
    let gran_rows = gc.granule_rows as f64;
    if rii.selectivity < 0.0 && c <= 0.7 && !rel.is_null() {
        let reli = query::rel_info(rel.cast_mut().cast());
        if reli.tuples > 0.0 && reli.rows > 1.0 {
            let min_sel = (reli.rows / reli.tuples).min(1.0);
            if clause_share_exact(min_sel, 0.0, gran_rows) >= 0.999999 {
                return Ok(1.0);
            }
        }
    }
    let sa = pg_leaf::clause_selectivity(root.cast(), ri, 0, 0, core::ptr::null_mut())?;
    Ok(clause_share_exact(sa, c, gran_rows))
}

pub(super) fn key_skew_or_excess(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    att: i16,
    excess_args: Option<(f64, f64)>,
) -> Result<f64, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if let Some((keys, _)) = excess_args
            && keys <= 0.0
        {
            return Ok(0.0);
        }
        let var = pg_leaf::make_var(query::rel_info(rel.cast()).relid, att as i64, 0, 0, 0, 0)?;
        let sa = pg_leaf::variable_stats(root.cast(), var, 3, 0.0)?;
        if sa.found == 0 {
            return Ok(if excess_args.is_some() { 0.0 } else { 1.0 });
        }
        let nd = sa.distinct_count;
        let null_frac = sa.value;
        let n = sa.count as usize;
        let freqs = if n > 0 && !sa.numbers.is_null() {
            core::slice::from_raw_parts(sa.numbers.cast::<f32>(), n)
        } else {
            &[]
        };
        let res = match excess_args {
            Some((keys, share)) => sift_rs_f6_key_top_excess(
                nd,
                null_frac,
                freqs.as_ptr(),
                freqs.len() as u32,
                keys,
                share,
            ),
            None => sift_rs_f6_key_skew(nd, null_frac, freqs.as_ptr(), freqs.len() as u32),
        };
        if !sa.slot.is_null() {
            pg_leaf::free_stats_slot(sa.slot)?;
        }
        Ok(res)
    }
}

pub fn sets_groups_rs(
    p: *const c_void,
    group_exprs: *mut sift_abi::PgList,
    rows: f64,
    use_card: bool,
) -> Result<f64, SiftError> {
    let api = query::node_fields::aggplan_info(p.cast_mut());
    let root = api.root;
    let rel = api.rel;
    let spec = api.spec;
    let ix_a = backend::sift_range::index_paths::plan_index(p.cast_mut())?;
    let ix = ix_a.index;
    let lock_k = ix_a.lock_key;

    let sp = query::node_fields::spec_info(spec);
    let nkeys = sp.keys;
    let nsets = sp.sets_count as usize;
    let mut total = 0.0f64;

    let est_one = |exprs: *mut sift_abi::PgList| -> Result<f64, SiftError> {
        if use_card {
            card_group_estimate_rs(root.cast(), rel, ix, exprs, rows)
        } else {
            let eg = pg_leaf::estimate_groups(root, exprs.cast(), rows)?;
            Ok(eg)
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
        let nge = list_len(group_exprs.cast());
        for &mask in masks {
            if mask == 0 {
                total += 1.0;
                continue;
            }
            let mut set_exprs: *mut c_void = ptr::null_mut();
            for j in 0..nge {
                if (mask & (1u32 << j)) != 0 {
                    set_exprs = pg_lappend(set_exprs, list_nth(group_exprs.cast(), j))?;
                }
            }
            if set_exprs.is_null() {
                total += 1.0;
            } else {
                let g = est_one(set_exprs.cast());
                let _ = pg_list_free(set_exprs.cast());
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
    group_exprs: *mut sift_abi::PgList,
    groups: f64,
) -> Result<f64, SiftError> {
    let api = query::node_fields::aggplan_info(p.cast_mut());
    let sp = query::node_fields::spec_info(api.spec);
    let ix_a = backend::sift_range::index_paths::plan_index(p.cast_mut())?;
    let lift_rows = ix_a.lift_rows;
    if lift_rows <= 0.0 || sp.keys == 0 {
        return Ok(groups);
    }
    let lifted = sets_groups_rs(p, group_exprs, lift_rows, true)?;
    Ok(groups.max(lifted.min(groups + SIFT_AGG_LIFT_GROUPS)))
}

fn clauses_prune(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
    clauses: *const sift_abi::PgList,
    lead_att: i16,
    strict_lead: bool,
) -> Result<f64, SiftError> {
    let mut share = 1.0f64;
    for i in 0..list_len(clauses.cast()) {
        share *= clause_share(
            root,
            rel,
            list_nth(clauses.cast(), i),
            lead_att,
            strict_lead,
        )?;
    }
    Ok(share)
}

pub fn clause_prune_rs(
    root: *mut sift_abi::HostPlannerInfo,
    clauses: *const sift_abi::PgList,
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
    let ba = backend::sift_range::index_paths::visible_blocks(reloid as u64)?;
    let gc = query::guc_costs();
    Ok(block_share_exact(
        ba,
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
    root: *mut sift_abi::HostPlannerInfo,
    relid: u32,
    clauses: *const sift_abi::PgList,
    lead_att: i16,
) -> Result<f64, SiftError> {
    let gf = query::guc_flags();
    let plan_epoch = gf.path_flags;
    let nclauses = list_len(clauses.cast());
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
        let va = backend::sift_range::relation_cardinality(reloid as u64, 1)?;
        let ts = tid_share(va.cast(), lo, hi);
        let base_sh = if ts >= 0.0 {
            ts
        } else {
            block_share(reloid, lo, hi, lead_att)?
        };
        base_sh * clauses_prune(root, rel, rest.cast(), lead_att, false)?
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

pub fn lead_heap_att_rs(ix: *const sift_abi::HostIndexOptInfo) -> Result<i16, SiftError> {
    if ix.is_null() {
        return Ok(0);
    }
    let ca = backend::sift_range::index_paths::leading_attribute(ix.cast_mut())?;
    Ok(ca as i16)
}

fn clause_indexed(
    relid: u32,
    ix: *const sift_abi::HostIndexOptInfo,
    tid_ok: bool,
    ri: *const c_void,
) -> Result<bool, SiftError> {
    let rii = query::restrict_info(ri.cast_mut());
    let ex = pg_leaf::ast_varattnos(rii.clause, relid as u64)?;
    let attrs = ex;
    let mut a = -1;
    loop {
        a = bms_next_member(attrs.cast(), a);
        if a < 0 {
            break;
        }
        let att = (a + FIRST_LOW_INVALID_HEAP_ATT) as i16;
        if tid_ok && att == SELF_ITEM_POINTER_ATTNO {
            continue;
        }
        let ca = backend::sift_range::index_column(ix.cast_mut(), att as i64, 0)?;
        if ca.column < 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

fn param_zone_clause(ri: *const c_void) -> Result<bool, SiftError> {
    let rii = query::restrict_info(ri.cast_mut());
    let cl = rii.clause;
    let ex = backend::core_ops::expression_vars(cl)?;
    let t = if list_len(ex) == 1 {
        let et = pg_leaf::expression_info(list_nth(ex, 0))?.ty;
        et as u32
    } else {
        0
    };
    if t == 0 || t == TEXTOID || t == VARCHAROID || t == BPCHAROID {
        return Ok(false);
    }
    let ca = backend::sift_range::index_paths::has_param(cl)?;
    Ok(ca != 0)
}

pub fn f_prune(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    view: *const SiftCardStatsView,
    granules: f64,
    lead: i16,
    clauses: *mut sift_abi::PgList,
) -> Result<f64, SiftError> {
    let ri_info = query::rel_info(rel.cast());
    let relid = ri_info.relid as u32;

    let mut ixc: *mut c_void = ptr::null_mut();
    for i in 0..list_len(clauses.cast()) {
        let ri = list_nth(clauses.cast(), i);
        if clause_indexed(relid, ix, !view.is_null(), ri)? {
            ixc = pg_lappend(ixc, ri)?;
        }
    }
    let (zones, mut rest) = card_prune_rs(root, rel, ix, view, ixc.cast())?;
    let (tbounded, lo, hi, others) = tid_bounds_rs(relid, rest.cast())?;
    let tids = if tbounded {
        tid_share(view, lo, hi)
    } else {
        -1.0
    };
    if tids >= 0.0 {
        rest = others;
    }
    let (shape_sh, rest2) = card_shape_prune_rs(root, rel, ix, view, rest.cast())?;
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
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    clauses: *mut sift_abi::PgList,
) -> Result<f64, SiftError> {
    let view = index_view(ix)?;
    let ri = query::rel_info(rel.cast());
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
    rel: *const sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    parts: f64,
) -> Result<f64, SiftError> {
    let v = index_view(ix)?;
    let ri = query::rel_info(rel.cast_mut().cast());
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
    let c = var_correlation(r.cast(), v, ld, true)?;
    Ok(var_clustered(c, false))
}
