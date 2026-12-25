//! Derived-list lookup key verification (`two_preagg_derived_keys.c`), driving
//! PlanState traversal in Rust over the thin PG AST step leaf `sift_f2pg_two_ps_inspect`.

use core::ffi::c_void;

use sift_abi::SiftErrBuf;
use sift_f2_agg::two_preagg::derived_keys::{
    ConstEqPred, DerivedKeySlotInput, const_entity_pred_matches, match_derived_key_slots,
    plan_entity_key_match,
};

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListHdr;
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use crate::r3_f2as_ffi::agg_two_core_ffi::abi::{
    CSiftTwoExtPlan, CTwoPsStep, CTwoUnRun, TWO_SAGG_SRC_DIM, TWO_SAGG_SRC_ELEM, TWO_STAR_MAX_KEYS,
    dlh_fk_leaf, dlh_raw_key_leaf, offer_leaf,
};
use crate::r3_f2as_ffi::agg_two_core_ffi::pg::{
    sift_f2pg_two_list_nth_ptr, sift_f2pg_two_ps_inspect,
};
use crate::r3_f2as_ffi::err_failed;

unsafe fn entity_scan_pk_eq(
    mut ps: *mut c_void,
    mut pslot: i16,
    h: *const SiftDerivedListHdr,
    paramno: i32,
    val_out: Option<&mut i64>,
    err: *mut SiftErrBuf,
) -> bool {
    for _depth in 0..16 {
        let mut step = CTwoPsStep::default();
        // SAFETY: `sift_f2pg_two_ps_inspect` is `F2AGG_TRY`-guarded.
        unsafe { sift_f2pg_two_ps_inspect(ps, pslot, pslot, h, true, paramno, &mut step, err) };
        if err_failed(err) {
            return false;
        }
        match step.kind {
            2 => {
                ps = step.child;
                pslot = step.next_p;
            }
            4 => {
                if let Some(v) = val_out {
                    *v = step.pk_val;
                }
                return true;
            }
            _ => return false,
        }
    }
    let mut step = CTwoPsStep::default();
    // SAFETY: final leaf check at depth 16 matching C loop exit.
    unsafe { sift_f2pg_two_ps_inspect(ps, pslot, pslot, h, true, paramno, &mut step, err) };
    if err_failed(err) {
        return false;
    }
    if step.kind == 4 {
        if let Some(v) = val_out {
            *v = step.pk_val;
        }
        return true;
    }
    false
}

unsafe fn base_pair_matches(
    ps: *mut c_void,
    kslot: i16,
    pslot: i16,
    h: *const SiftDerivedListHdr,
    err: *mut SiftErrBuf,
) -> bool {
    let mut step = CTwoPsStep::default();
    // SAFETY: `sift_f2pg_two_ps_inspect` is `F2AGG_TRY`-guarded.
    unsafe { sift_f2pg_two_ps_inspect(ps, kslot, pslot, h, false, -1, &mut step, err) };
    if err_failed(err) {
        return false;
    }
    match step.kind {
        1 => {
            if step.nplans <= 0 || step.plans.is_null() {
                return false;
            }
            for i in 0..(step.nplans as usize) {
                // SAFETY: `step.plans` covers `step.nplans` child `PlanState *`.
                let child = unsafe { *step.plans.add(i) };
                if !unsafe { base_pair_matches(child, kslot, pslot, h, err) } || err_failed(err) {
                    return false;
                }
            }
            true
        }
        2 => unsafe { base_pair_matches(step.child, step.next_k, step.next_p, h, err) },
        3 => {
            for i in 0..(step.nparams.clamp(0, 16) as usize) {
                if unsafe {
                    entity_scan_pk_eq(step.child, step.next_p, h, step.paramnos[i], None, err)
                } {
                    return true;
                }
                if err_failed(err) {
                    return false;
                }
            }
            false
        }
        4 => true,
        _ => false,
    }
}

unsafe fn entity_key_matches(
    u: &CTwoUnRun,
    ext: &CSiftTwoExtPlan,
    o: &CSiftF2GranOffer,
    h: &SiftDerivedListHdr,
    key: &CSiftAggCol,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `u.x`, `u.pipe`, `u.cols` are valid per `UnRun` invariant.
    unsafe {
        let dim = if key.src == TWO_SAGG_SRC_DIM {
            Some(&(*u.x).dim[key.dim as usize])
        } else {
            None
        };
        let fk_leaf = match dim {
            Some(d) if d.nkeys > 0 => {
                let fslot = (*u.pipe).fslot[key.dim as usize][0];
                (*u.cols.add(fslot as usize)).leaf
            }
            _ => -1,
        };
        let fk_phys = if fk_leaf >= 0 {
            offer_leaf(o, fk_leaf)
        } else {
            -1
        };
        let plan = plan_entity_key_match(
            ext.mapping_entity_dim,
            ext.lookup_dims,
            key.src as u8,
            key.dim,
            dim.map_or(0, |d| d.mode),
            dim.map_or(0, |d| d.null_safe),
            dim.map_or(0, |d| d.nkeys),
            fk_leaf,
            fk_phys,
            dlh_fk_leaf(h),
        ) as u8;
        if plan == 0 {
            return false;
        }
        let Some(dr) = dim else {
            return false;
        };
        let ps = sift_f2pg_two_list_nth_ptr(ext.dead_lookup.dim_states, key.dim);
        if plan == 1 {
            let mut pk_val = 0i64;
            if !entity_scan_pk_eq(
                ps,
                dr.pcol[key.slot as usize],
                h,
                -1,
                Some(&mut pk_val),
                err,
            ) || err_failed(err)
                || u.ps.npred <= 0
            {
                return false;
            }
            let np = u.ps.npred as usize;
            let mut preds = Vec::with_capacity(np);
            for k in 0..np {
                let p = &*u.ps.pred.add(k);
                let (isnull, overflow, val_i64) = if p.nvals > 0 && !p.vals.is_null() {
                    let v0 = &*p.vals;
                    (v0.isnull, v0.overflow, v0.v.i)
                } else {
                    (false, false, 0)
                };
                preds.push(ConstEqPred {
                    op: p.op,
                    nvals: p.nvals,
                    isnull,
                    overflow,
                    phys_leaf: offer_leaf(o, p.col),
                    val_i64,
                });
            }
            return const_entity_pred_matches(&preds, dlh_fk_leaf(h), pk_val);
        }
        for k in 0..(dr.nkeys.max(0) as usize) {
            if dr.kres[k] == 0
                && base_pair_matches(ps, dr.kcol[k], dr.pcol[key.slot as usize], h, err)
            {
                return true;
            }
            if err_failed(err) {
                return false;
            }
        }
        false
    }
}

pub(crate) unsafe fn two_preagg_derived_keys_match(
    u: &CTwoUnRun,
    ext: &CSiftTwoExtPlan,
    o: &CSiftF2GranOffer,
    h: &SiftDerivedListHdr,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `u.x` is valid and `ext.dead_left_dim >= 0`.
    unsafe {
        let dl = &ext.dead_lookup;
        let e = &(*u.x).elem;
        let dim = &(*u.x).dim[ext.dead_left_dim as usize];
        let nk = dim.nkeys.clamp(0, TWO_STAR_MAX_KEYS as i32) as usize;
        let mut slots = [DerivedKeySlotInput {
            att: 0,
            src: 0,
            typid: 0,
            phys_leaf: -1,
        }; TWO_STAR_MAX_KEYS];
        for k in 0..nk {
            let key = &dl.key[k];
            let raw = if key.src == TWO_SAGG_SRC_ELEM {
                e.col_leaf[key.slot as usize]
            } else {
                -1
            };
            slots[k] = DerivedKeySlotInput {
                att: dl.plan.key_attnum[k],
                src: key.src as u8,
                typid: key.typid,
                phys_leaf: if raw >= 0 { offer_leaf(o, raw) } else { -1 },
            };
        }
        let Some(entity_idx) = match_derived_key_slots(
            dim.null_safe,
            h.lk_attr_attnum,
            h.lk_key_attnum,
            dlh_raw_key_leaf(h),
            &slots[..nk],
        ) else {
            return false;
        };
        entity_key_matches(u, ext, o, h, &dl.key[entity_idx], err)
    }
}
