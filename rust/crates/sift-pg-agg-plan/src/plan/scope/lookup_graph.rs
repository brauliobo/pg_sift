//! Rust helpers for deferred unique lookup joins, backed by
//! `#![forbid(unsafe_code)]` `sift_scope_plan::lookup_core` and `scope_lookup_map_rt`.

use core::ffi::{c_int, c_void};

use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::abi::scope::{CScopeLookupGroup, CScopePlan, pg_regrow_array};
use crate::plan::scope::dim_map::layout_dims_vec;
use crate::plan::scope::lookup_map::{
    lookup_append_nulls, lookup_build_path, lookup_est_groups, lookup_fk_col, lookup_rel_cost_rows,
    lookup_walk_outs,
};
use crate::plan::scope::periods::window::expr_grain;
use crate::plan::scope::pg_leaf::{
    cost_snapshot, expr_eq, expr_type_mod_coll, lappend, list_len, p2u, u2p,
};
use crate::plan::scope::window::sift_agg_scope_windows_whole_units;
use sift_scope_plan::lookup::LookupKeyCompileIn;
use sift_scope_plan::lookup::LookupKeyCompileOut;
use sift_scope_plan::lookup::compile_lookup_keys;
use sift_scope_plan::lookup::finalize_lookups;
use sift_scope_plan::lookup::lookup_group_rows_clamp;
use sift_scope_plan::lookup::lookup_total_cost;

pub unsafe fn sift_agg_scope_lookup_out_col(p: *const CScopePlan, n: *const c_void) -> c_int {
    let mut col = -1;
    let _: Result<(), sift_host::SiftError> = (|| {
        let Some(plan) = (unsafe { p.as_ref() }) else {
            return Ok(());
        };
        let ng = plan.spec.nlookup_groups.max(0) as usize;
        let lgs = unsafe { opt_slice(plan.spec.lookup_groups, ng) };
        for (i, lg) in lgs.iter().enumerate() {
            if expr_eq(p2u(n), p2u(lg.expr))? {
                col = i as c_int;
                break;
            }
        }
        Ok(())
    })();
    col
}

pub unsafe fn sift_agg_scope_compile_lookups(p: *mut CScopePlan) -> bool {
    let mut ok = false;
    let _: Result<(), sift_host::SiftError> = (|| {
        let Some(plan) = (unsafe { p.as_mut() }) else {
            return Ok(());
        };
        let n = plan.nlookup_rels.max(0) as usize;
        if n == 0 {
            ok = true;
            return Ok(());
        }
        let dims = layout_dims_vec(&plan.layout);
        for k in 0..n {
            let lr = unsafe { opt_slice(plan.lookup_rels, n) }[k];
            let nk = (lr.nkeys.max(0) as usize).min(lr.keys.len());
            let mut kin = [LookupKeyCompileIn::default(); 8];
            let mut kout = [LookupKeyCompileOut::default(); 8];
            for (j, slot) in kin.iter_mut().enumerate().take(nk) {
                let fcol = if lr.keys[j].kind == 2 {
                    0
                } else {
                    lookup_fk_col(p, lr.keys[j].fk_att)?
                };
                *slot = LookupKeyCompileIn {
                    kind: lr.keys[j].kind,
                    fact_idx_col: fcol,
                };
            }
            if !compile_lookup_keys(
                plan.spec.map_each,
                plan.layout.member_col,
                plan.layout.has_entity_month,
                plan.layout.has_dsets,
                &dims,
                &kin[..nk],
                &mut plan.spec.dim_mask,
                &mut kout[..nk],
            ) {
                return Ok(());
            }
            let lk = &mut unsafe { opt_slice_mut(plan.spec.lookups, n) }[k];
            lk.left = lr.left;
            lk.nkeys = lr.nkeys;
            lk.nout = list_len(p2u(lk.out_exprs))?;
            for (j, ko) in kout.iter().enumerate().take(nk) {
                lk.keys[j] = lr.keys[j];
                lk.keys[j].kind = ko.kind;
                lk.keys[j].dim = ko.dim;
            }
        }
        plan.spec.nlookups = plan.nlookup_rels;
        ok = true;
        Ok(())
    })();
    ok
}

pub unsafe fn sift_agg_scope_finalize_lookups(p: *mut CScopePlan) -> bool {
    let mut ok = false;
    let _: Result<(), sift_host::SiftError> = (|| {
        let Some(plan) = (unsafe { p.as_ref() }) else {
            return Ok(());
        };
        if plan.spec.nlookups == 0 {
            ok = true;
            return Ok(());
        }
        let nlk = plan.spec.nlookups.max(0) as usize;
        let lks = unsafe { opt_slice(plan.spec.lookups, nlk) };
        let has_member = lks.iter().any(|lk| {
            let nk = (lk.nkeys.max(0) as usize).min(lk.keys.len());
            lk.keys[..nk].iter().any(|k| k.kind == 3)
        });
        let grain = if plan.spec.by_month {
            expr_grain(plan.month_expr)? as u8
        } else {
            0
        };
        let naggs = plan.spec.naggs.max(0) as usize;
        let aggs = unsafe { opt_slice(plan.spec.agg, naggs) };
        let kinds: Vec<u32> = aggs.iter().map(|a| a.kind).collect();
        let fclauses: Vec<i32> = aggs.iter().map(|a| a.fclause).collect();
        let ncols = plan.spec.ncols.max(0) as usize;
        let cols = unsafe { opt_slice(plan.spec.col, ncols) };
        let has_keys_col = cols.contains(&-3);
        let whole = unsafe { sift_agg_scope_windows_whole_units(p) };
        ok = finalize_lookups(
            plan.spec.nlookups,
            !plan.leaf.is_null(),
            has_member,
            plan.spec.by_member,
            plan.layout.has_entity_month,
            plan.layout.has_dsets,
            plan.spec.key_given,
            plan.spec.key_array,
            plan.spec.by_key,
            plan.spec.nkey_rel_groups,
            plan.spec.by_month,
            grain,
            whole,
            &kinds,
            &fclauses,
            has_keys_col,
        );
        Ok(())
    })();
    ok
}

pub unsafe fn sift_agg_scope_lookup_cost(p: *const CScopePlan, out_rows: f64) -> f64 {
    let mut total = 0.0;
    let _: Result<(), sift_host::SiftError> = (|| {
        let Some(plan) = (unsafe { p.as_ref() }) else {
            return Ok(());
        };
        let n = plan.nlookup_rels.max(0) as usize;
        if n == 0 {
            return Ok(());
        }
        let lrs = unsafe { opt_slice(plan.lookup_rels, n) };
        let mut dcs = Vec::with_capacity(n);
        let mut rrs = Vec::with_capacity(n);
        let mut nks = Vec::with_capacity(n);
        for (k, lr) in lrs.iter().enumerate() {
            let (dc, rr) = lookup_rel_cost_rows(p, k as c_int)?;
            dcs.push(dc);
            rrs.push(rr);
            nks.push(lr.nkeys);
        }
        let cpu_op = cost_snapshot()?.0;
        total = lookup_total_cost(&dcs, &rrs, &nks, out_rows, cpu_op);
        Ok(())
    })();
    total
}

pub unsafe fn sift_agg_scope_add_lookup_out_exprs(
    p: *mut CScopePlan,
    out: *mut c_void,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> bool {
    unsafe {
        crate::plan::scope::pg_leaf::walk_plan_outs(
            p,
            out,
            extra,
            |plan| plan.nlookup_rels,
            lookup_walk_outs,
        )
    }
}

pub unsafe fn sift_agg_scope_lookup_group_rows(
    p: *const CScopePlan,
    expr: *mut c_void,
    dim: *mut f64,
) -> bool {
    let mut found = false;
    let _: Result<(), sift_host::SiftError> = (|| {
        let (Some(plan), Some(dim_slot)) = (unsafe { p.as_ref() }, unsafe { dim.as_mut() }) else {
            return Ok(());
        };
        let ng = plan.spec.nlookup_groups.max(0) as usize;
        let lgs = unsafe { opt_slice(plan.spec.lookup_groups, ng) };
        for lg in lgs {
            if lg.is_key && expr_eq(p2u(expr), p2u(lg.expr))? {
                let est = lookup_est_groups(p, lg.lookup, expr)?;
                *dim_slot = lookup_group_rows_clamp(*dim_slot, est);
                found = true;
                break;
            }
        }
        Ok(())
    })();
    found
}

pub unsafe fn sift_rs_scope_lookup_register_out(
    p: *mut CScopePlan,
    k: c_int,
    e: *mut c_void,
    is_key: bool,
    has_map_key: bool,
) -> c_int {
    let mut slot = -1;
    let _: Result<(), sift_host::SiftError> = (|| {
        let Some(plan) = (unsafe { p.as_mut() }) else {
            return Ok(());
        };
        let ng = plan.spec.nlookup_groups.max(0) as usize;
        let existing = unsafe { opt_slice(plan.spec.lookup_groups, ng) };
        for (i, lg) in existing.iter().enumerate() {
            if expr_eq(p2u(lg.expr), p2u(e))? {
                slot = i as c_int;
                return Ok(());
            }
        }
        unsafe {
            pg_regrow_array(
                &mut plan.spec.lookup_groups,
                plan.spec.nlookup_groups,
                &mut plan.cap_lookup_groups,
                8,
            );
        }
        let ku = k as usize;
        let lks = unsafe { opt_slice_mut(plan.spec.lookups, ku + 1) };
        lks[ku].out_exprs = u2p(lappend(p2u(lks[ku].out_exprs), p2u(e))?);
        let attr = list_len(p2u(lks[ku].out_exprs))? - 1;
        if unsafe { opt_slice(plan.lookup_rels, ku + 1) }[ku].left {
            lookup_append_nulls(p, k, e, has_map_key)?;
        }
        let s = plan.spec.nlookup_groups;
        plan.spec.nlookup_groups += 1;
        if is_key {
            plan.spec.nlookup_key_groups += 1;
        }
        let (ty, _, coll) = expr_type_mod_coll(p2u(e))?;
        let dst = unsafe { opt_slice_mut(plan.spec.lookup_groups, (s + 1) as usize) };
        dst[s as usize] = CScopeLookupGroup {
            expr: e,
            r#type: ty,
            coll,
            lookup: k,
            attr,
            is_key,
            has_map_key,
        };
        slot = s;
        Ok(())
    })();
    slot
}

pub unsafe fn sift_agg_scope_lookup_paths(p: *mut CScopePlan) -> *mut c_void {
    let mut paths = 0u64;
    let _: Result<(), sift_host::SiftError> = (|| {
        let Some(plan) = (unsafe { p.as_ref() }) else {
            return Ok(());
        };
        for k in 0..plan.nlookup_rels {
            let path = lookup_build_path(p, k)?;
            paths = lappend(paths, p2u(path))?;
        }
        Ok(())
    })();
    u2p(paths)
}
