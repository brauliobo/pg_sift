use crate::guard::opt_slice;
use crate::plan::abi::scope::{CScopePlan, SCOPE_LAYOUT_MEAS};
use crate::plan::common::write_opt;
use crate::plan::scope::dim_compose::dimension_groups::{expr_hashable_det, pext_append_map_meas};
use crate::plan::scope::lookup_map::map_each::{
    FnRelPathArgs, const_lists_equal, fn_rel_path, map_eval_slot_row, map_inspect_bin_node,
    map_key_safe, map_prepare_cands, map_slot_passes_quals,
};
use crate::plan::scope::pg_leaf::{expr_eq, lappend, list_len, list_nth, scope_pg_call, u2p};
use crate::plan::scope::window::sift_agg_scope_windows_whole_units;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_scope_plan::map_each::{
    MapMeasCand, finalize_map_each, map_bin_cmp_mask, prepare_map_slots,
};
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftRsMapMeasCand {
    pub cut0: f64,
    pub cut1: f64,
    pub path: c_int,
    pub meas_idx: u8,
    pub scale: u8,
    pub is_float: bool,
    pub has_bin: bool,
    pub matches_group: bool,
}
pub unsafe fn sift_agg_scope_map_rel_fn(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::PgNode,
    p: *const CScopePlan,
    allow_join: bool,
    col_out: *mut c_int,
    is_text_out: *mut bool,
) -> bool {
    let mut ok = false;
    let _: Result<(), sift_host::SiftError> = (|| {
        let (mut col, mut is_text) = (0i32, false);
        ok = fn_rel_path(FnRelPathArgs {
            root: root,
            rel: rel,
            p: p,
            allow_join: allow_join,
            want_recordset: false,
            col_out: if col_out.is_null() {
                None
            } else {
                Some(&mut col)
            },
            is_text_out: if is_text_out.is_null() {
                None
            } else {
                Some(&mut is_text)
            },
            path_out: None,
            rtf_out: None,
        })?;
        if ok {
            unsafe {
                write_opt(col_out, col);
                write_opt(is_text_out, is_text);
            }
        }
        Ok(())
    })();
    ok
}
fn find_in_expr_list(
    list: *const sift_abi::PgNode,
    target: *const sift_abi::PgNode,
) -> Result<Option<c_int>, SiftError> {
    let len = list_len((list.cast_mut()) as usize as u64)?;
    for i in 0..len {
        if expr_eq(
            list_nth((list.cast_mut()) as usize as u64, i)? as usize as *mut sift_abi::PgNode,
            target.cast_mut(),
        )? {
            return Ok(Some(i));
        }
    }
    Ok(None)
}
pub unsafe fn sift_agg_scope_map_each_group(p: *mut CScopePlan, g: *mut sift_abi::PgNode) -> bool {
    let mut ok = false;
    let _: Result<(), sift_host::SiftError> = (|| {
        let Some(plan) = (unsafe { p.as_mut() }) else {
            return Ok(());
        };
        if !plan.spec.map_each || !expr_hashable_det(g)? || !map_key_safe(p, g, true)? {
            return Ok(());
        }
        if find_in_expr_list(plan.map_out_exprs.cast_const().cast(), g)?.is_none() {
            plan.map_out_exprs = u2p(lappend(
                (plan.map_out_exprs) as usize as u64,
                (g) as usize as u64,
            )?);
            plan.spec.nmap_groups += 1;
        }
        ok = true;
        Ok(())
    })();
    ok
}
pub unsafe fn sift_agg_scope_map_each_out_col(
    p: *mut CScopePlan,
    n: *mut sift_abi::PgNode,
) -> c_int {
    let mut col = -1;
    let _: Result<(), sift_host::SiftError> = (|| {
        let Some(plan) = (unsafe { p.as_mut() }) else {
            return Ok(());
        };
        if !plan.spec.map_each || n.is_null() {
            return Ok(());
        }
        if let Some(idx) = find_in_expr_list(plan.map_out_exprs.cast_const().cast(), n)? {
            col = idx;
            return Ok(());
        }
        if plan.spec.nmap_active == 1 && map_key_safe(p, n, true)? {
            plan.map_out_exprs = u2p(lappend(
                (plan.map_out_exprs) as usize as u64,
                (n) as usize as u64,
            )?);
            col = plan.spec.nmap_groups;
            plan.spec.nmap_groups += 1;
        }
        Ok(())
    })();
    col
}
pub unsafe fn sift_agg_scope_map_each_finalize(p: *mut CScopePlan) -> bool {
    unsafe {
        let mut ok = false;
        let _: Result<(), sift_host::SiftError> = (|| {
            let Some(plan) = p.as_mut() else {
                return Ok(());
            };
            if !plan.spec.map_each {
                ok = true;
                return Ok(());
            }
            let mut d1m = -1i32;
            let nmeas = (plan.layout.nmeas.max(0) as usize).min(plan.layout.meas_key.len());
            for m in 0..nmeas {
                let in_bin = ((plan.layout.bin_meas.w[m >> 6] >> (m & 63)) & 1) != 0;
                if plan.layout.meas_key[m][0] != 0 && in_bin {
                    d1m = m as i32;
                    break;
                }
            }
            plan.spec.map_slot_vals = ptr::null_mut();
            let nactive = (plan.spec.nmap_active.max(0) as usize).min(plan.spec.map_slots.len());
            if plan.spec.nmap_groups > 0 {
                for i in 0..nactive {
                    let m = i32::from(plan.spec.map_slots[i]);
                    let row = map_eval_slot_row(&*p, m)?;
                    plan.spec.map_slot_vals = u2p(lappend(
                        (plan.spec.map_slot_vals) as usize as u64,
                        (row) as usize as u64,
                    )?);
                }
            }
            let mut static_inj = plan.spec.nmap_groups > 0;
            let mut has_map_lookup = false;
            if plan.has_map_distinct_id && nactive > 1 {
                'outer: for i in 0..nactive {
                    if !static_inj {
                        break;
                    }
                    let ri = list_nth((plan.spec.map_slot_vals) as usize as u64, i as c_int)?
                        as usize as *mut sift_abi::PgNode;
                    for j in 0..i {
                        let rj = list_nth((plan.spec.map_slot_vals) as usize as u64, j as c_int)?
                            as usize as *mut sift_abi::PgNode;
                        if const_lists_equal(ri, rj)? {
                            static_inj = false;
                            break 'outer;
                        }
                    }
                }
                if !static_inj {
                    let lgs = opt_slice(
                        plan.spec.lookup_groups,
                        plan.spec.nlookup_groups.max(0) as usize,
                    );
                    let lks = opt_slice(plan.spec.lookups, plan.spec.nlookups.max(0) as usize);
                    has_map_lookup = lgs.iter().any(|lg| {
                        lg.is_key
                            && lks.get(lg.lookup.max(0) as usize).is_some_and(|lk| {
                                let nk = (lk.nkeys.max(0) as usize).min(lk.keys.len());
                                lk.keys[..nk].iter().any(|k| k.kind == 2)
                            })
                    });
                }
            }
            let whole = sift_agg_scope_windows_whole_units(p);
            if let Some(need_id) =
                finalize_map_each(sift_scope_plan::map_each::FinalizeMapEachArgs {
                    naggs: plan.spec.naggs,
                    has_map_distinct_ent: plan.has_map_distinct_ent,
                    has_entity_month: plan.layout.has_entity_month,
                    by_member: plan.spec.by_member,
                    has_dim_usage: plan.spec.has_dim_usage,
                    has_em_day_masks: plan.layout.has_em_day_masks,
                    nmap_active: plan.spec.nmap_active,
                    slot0: plan.spec.map_slots[0],
                    d1m,
                    windows_whole_units: whole,
                    has_map_distinct_id: plan.has_map_distinct_id,
                    static_inj,
                    has_map_lookup,
                })
            {
                if need_id {
                    plan.spec.map_distinct_id = true;
                }
                ok = true;
            }
            Ok(())
        })();
        ok
    }
}
fn eval_map_bin_filter_rec(
    p: *const CScopePlan,
    n: *const sift_abi::PgNode,
) -> Result<Option<c_int>, SiftError> {
    let Some(plan) = (unsafe { p.as_ref() }) else {
        return Ok(None);
    };
    if !plan.map_has_cuts || n.is_null() {
        return Ok(None);
    }
    let (mut kind, mut val, mut strat, mut swapped, mut args) = (0u8, 0.0, 0, false, ptr::null());
    if !map_inspect_bin_node(
        p,
        &mut kind,
        &mut val,
        &mut strat,
        &mut swapped,
        &mut args,
        n,
    )? {
        return Ok(None);
    }
    Ok(match kind {
        0 => Some(0),
        1 => Some(31),
        2 => map_bin_cmp_mask(val, plan.map_cuts[0], plan.map_cuts[1], strat, swapped),
        3 | 4 => {
            let is_and = kind == 3;
            let mut acc = if is_and { 31 } else { 0 };
            let len = list_len((args.cast_mut()) as usize as u64)?;
            for i in 0..len {
                let sub = list_nth((args.cast_mut()) as usize as u64, i)? as usize
                    as *mut sift_abi::PgNode;
                let Some(bm) = eval_map_bin_filter_rec(p, sub)? else {
                    return Ok(None);
                };
                acc = if is_and { acc & bm } else { acc | bm };
            }
            Some(acc)
        }
        _ => None,
    })
}
pub unsafe extern "C" fn sift_agg_scope_map_bin_filter(
    p: *const CScopePlan,
    n: *const c_void,
    mask: *mut c_int,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            if let Some(m) = eval_map_bin_filter_rec(p, n.cast())? {
                write_opt(mask, m);
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }
}
pub unsafe fn sift_agg_scope_map_each_prepare(p: *mut CScopePlan) -> bool {
    let mut ok = false;
    let _: Result<(), sift_host::SiftError> = (|| {
        let Some(plan) = (unsafe { p.as_mut() }) else {
            return Ok(());
        };
        if plan.map_rel.is_null() {
            return Ok(());
        }
        let mut raw_cands = [SiftRsMapMeasCand::default(); SCOPE_LAYOUT_MEAS];
        let mut ncands = 0;
        if !map_prepare_cands(p, raw_cands.as_mut_ptr(), &mut ncands)? {
            return Ok(());
        }
        let n = (ncands.max(0) as usize).min(SCOPE_LAYOUT_MEAS);
        let mapped: Vec<MapMeasCand> = raw_cands[..n]
            .iter()
            .map(|c| MapMeasCand {
                meas_idx: c.meas_idx,
                path: c.path,
                scale: c.scale,
                is_float: c.is_float,
                has_bin: c.has_bin,
                cut0: c.cut0,
                cut1: c.cut1,
                matches_group: c.matches_group,
            })
            .collect();
        let Some(res) = prepare_map_slots(&mapped) else {
            return Ok(());
        };
        plan.map_has_cuts = res.has_cuts;
        plan.map_cuts = [res.cut0, res.cut1];
        plan.spec.nmap_active = 0;
        for &m_u8 in &res.slots {
            let m = c_int::from(m_u8);
            if map_slot_passes_quals(p, m)? {
                let idx = plan.spec.nmap_active as usize;
                plan.spec.map_slots[idx] = m_u8;
                plan.spec.nmap_active += 1;
                pext_append_map_meas(
                    p,
                    m,
                    plan.layout.meas_path[m as usize],
                    plan.layout.meas_key[m as usize].as_ptr(),
                )?;
            }
        }
        if plan.spec.nmap_active == 0 && !res.slots.is_empty() {
            let rep = res.slots[0];
            plan.spec.map_slots[0] = rep;
            pext_append_map_meas(
                p,
                c_int::from(rep),
                plan.layout.meas_path[usize::from(rep)],
                plan.layout.meas_key[usize::from(rep)].as_ptr(),
            )?;
        }
        plan.spec.map_each = true;
        ok = true;
        Ok(())
    })();
    ok
}
