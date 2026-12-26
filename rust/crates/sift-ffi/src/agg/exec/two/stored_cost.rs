//! Two-level generic memory-fit & stored-cohort cost heuristics (`sift_two_gen_fits`,
//! `sift_two_cohort_worth_stored`) (replaces Part 2 of `src/host_pg/agg_exec_topn_node.c`).

use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use crate::agg::exec::abi::spec::{CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::agg::exec::consts::SAGG_C_TEXT;
use crate::agg::exec::two::plan_bridges::{
    CTwoGenKeyMeta, sift_rs_two_gen_avail_mem, sift_rs_two_gen_fits_generic,
    sift_rs_two_gen_unkeyed_fits,
};

use crate::agg::exec::abi::{
    par::{
        PG_AGGKIND_NORMAL, PWT_TAG_INDEXPATH, PWT_TAG_LIMITPATH, PWT_TAG_RELABEL,
        PWT_TAG_SUBQUERYSCANPATH, PWT_TAG_VAR, SAGG_J_RANGE_SMALL, TWO_ARM_STORED,
    },
    win_topn::CTwoPlan,
};
use crate::{
    agg::exec::{
        abi::pg_leaves::{
            c_try, estimate_num_groups, exprType, exprTypmod, fast, get_typavgwidth, getBaseType,
            list_len, list_nth_i32, list_nth_ptr, node_fields, node_tag, p_u64, pg_op,
            pg_type_len_byval, plan_op, pwt_pg_entry, relation_open, u64_p,
        },
        generic::exports::sift_agg_gen_fits,
        two::disjoint::sift_two_arm_read,
    },
    pg::externs::{get_hash_memory_limit, relation_close, work_mem},
    r3_apv_ffi::core_a::datum::sift_agg_key_generic,
    sys::crt::host::store_host::sift_store_ops_for_oid,
};

#[inline]
fn is_distinct_kind(kind: u32) -> bool {
    matches!(
        kind,
        sift_abi::agg::SAGG_COUNT_DISTINCT
            | sift_abi::agg::SAGG_SUM_DISTINCT
            | sift_abi::agg::SAGG_AVG_DISTINCT
    )
}

#[inline]
fn star_keeps_fact(mode: u32) -> bool {
    // SAGG_J_LEFT_EQUI = 2, SAGG_J_FULL_EQUI = 7, SAGG_J_RANGE_LEFT = 12
    matches!(mode, 2 | 7 | 12)
}

unsafe fn two_gen_can_spill(spec: *const CSiftAggSpec) -> Result<bool, SiftError> {
    // SAFETY: checks whether all generic Aggrefs in `spec->genref` have combine + serial/deserial fns.
    unsafe {
        if (*spec).nkeys == 0 {
            return Ok(false);
        }
        for s in 0..((*spec).nsets as usize) {
            if *(*spec).set_mask.add(s) == 0 {
                return Ok(false);
            }
        }
        let n = list_len((*spec).genref);
        for i in 0..n {
            let a = list_nth_ptr((*spec).genref, i);
            let af = node_fields(14, a)?;
            if af[4] != 0 || af[5] != 0 || af[2] != PG_AGGKIND_NORMAL {
                return Ok(false);
            }
            if pg_op(8, &[2, p_u64(a)])?[0] == 0 {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

unsafe fn var_rel_width(
    root: *const c_void,
    mut e: *const c_void,
    fallback: i32,
) -> Result<i32, SiftError> {
    while !e.is_null() && node_tag(e) == PWT_TAG_RELABEL {
        e = u64_p(node_fields(22, e)?[0]);
    }
    if e.is_null() || node_tag(e) != PWT_TAG_VAR {
        return Ok(fallback);
    }
    let vf = node_fields(0, e)?;
    let r = plan_op(6, &[p_u64(root), vf[0], vf[1], i64::from(fallback) as u64])?;
    Ok(r[0] as i64 as i32)
}

unsafe fn input_avg_width(
    t: *const CTwoPlan,
    e: *const c_void,
    typid: u32,
) -> Result<i32, SiftError> {
    // SAFETY: reads avg width from outer rel and underlying arm sub-plans.
    unsafe {
        let tm = c_try(|| exprTypmod(e))?;
        let fb = c_try(|| get_typavgwidth(typid, tm))?;
        let mut w = var_rel_width((*t).root, e, fb)?;
        let mut n = e;
        while !n.is_null() && node_tag(n) == PWT_TAG_RELABEL {
            n = u64_p(node_fields(22, n)?[0]);
        }
        if !n.is_null() && node_tag(n) == PWT_TAG_VAR {
            let vf = node_fields(0, n)?;
            if (vf[0] as u32) == (*t).srti {
                let att = vf[1] as i64 as i32;
                for i in 0..((*t).narms as usize) {
                    let arm = &*(*t).arm.add(i);
                    if att >= 1 && att <= list_len(arm.cols) {
                        let col = list_nth_ptr(arm.cols, att - 1);
                        w = var_rel_width(arm.sub, col, w)?;
                    }
                }
            }
        }
        Ok(w)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_gen_fits(t: *const CTwoPlan, cells: f64, groups: f64) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let spec = (*t).spec;
            if two_gen_can_spill(spec)? {
                return Ok(true);
            }
            let keyed_sets = if (*spec).nsets == 0 {
                i32::from((*spec).nkeys > 0)
            } else {
                let mut ks = 0i32;
                for s in 0..((*spec).nsets as usize) {
                    ks += i32::from(*(*spec).set_mask.add(s) != 0);
                }
                ks
            };
            let mut has_gen_key = false;
            for i in 0..((*spec).nkeys as usize) {
                has_gen_key |= sift_agg_key_generic(spec, (*spec).key.add(i));
            }
            let mut has_dist = false;
            for j in 0..((*spec).naggs as usize) {
                has_dist |= is_distinct_kind((*(*spec).agg.add(j)).kind);
            }
            let avail =
                sift_rs_two_gen_avail_mem(get_hash_memory_limit() as u64, work_mem, has_dist);
            let ngen = list_len((*spec).genref);
            if keyed_sets == 0 {
                return Ok(sift_rs_two_gen_unkeyed_fits(ngen, (*spec).nsets, avail)
                    && c_try(|| sift_agg_gen_fits(spec.cast(), f64::from((*spec).nsets.max(1))))?);
            }
            if !has_gen_key {
                let est = c_try(|| {
                    estimate_num_groups(
                        (*t).root,
                        (*t).group_exprs,
                        cells.max(1.0),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )
                })? * f64::from((*spec).nsets.max(1));
                return c_try(|| sift_agg_gen_fits(spec.cast(), groups.max(est)));
            }
            let mut keys = [CTwoGenKeyMeta {
                is_generic: false,
                is_text: false,
                typbyval: true,
                avg_width: 0,
            }; SIFT_AGG_MAX_KEYS];
            for i in 0..((*spec).nkeys as usize) {
                let k = (*spec).key.add(i);
                let e = list_nth_ptr((*t).inputs, i32::from((*k).attno) - 1);
                let typid = c_try(|| getBaseType(exprType(e)))?;
                let is_gen = sift_agg_key_generic(spec, k);
                let bv = if is_gen {
                    pg_type_len_byval(typid)?.1
                } else {
                    true
                };
                keys[i] = CTwoGenKeyMeta {
                    is_generic: is_gen,
                    is_text: crate::agg::exec::common::agg_class_of_oid(typid) == SAGG_C_TEXT,
                    typbyval: bv,
                    avg_width: input_avg_width(t, e, typid)?,
                };
            }
            Ok(sift_rs_two_gen_fits_generic(
                keyed_sets,
                (*spec).naggs,
                ngen,
                cells,
                groups,
                avail,
                keys.as_ptr(),
                (*spec).nkeys,
            ))
        })
    }
}

unsafe fn two_arm_star_sel(g: *const c_void, spec: *const CSiftAggSpec) -> Result<f64, SiftError> {
    // SAFETY: estimates selectivity of inner-joined star dimensions via `pg_statistic`.
    unsafe {
        if g.is_null() || spec.is_null() || (*spec).ext.is_null() {
            return Ok(1.0);
        }
        let cpaths: *const c_void = u64_p(node_fields(16, g)?[4]);
        if cpaths.is_null() {
            return Ok(1.0);
        }
        let base = c_try(|| relation_open((*spec).relid, 1))?;
        let mut binfo = [0u64; 4];
        fast(21, p_u64(base), p_u64(binfo.as_mut_ptr()), 0);
        let heap = if (*spec).is_table {
            base
        } else {
            c_try(|| relation_open(binfo[0] as u32, 1))?
        };
        let (heap_oid, base_rows) = if (*spec).is_table {
            ((*spec).relid, f64::from_bits(binfo[1]).max(1.0))
        } else {
            let mut hinfo = [0u64; 4];
            fast(21, p_u64(heap), p_u64(hinfo.as_mut_ptr()), 0);
            (binfo[0] as u32, f64::from_bits(hinfo[1]).max(1.0))
        };
        let mut star_sel = 1.0f64;
        let res = (|| -> Result<(), SiftError> {
            let ext = &*(*spec).ext;
            let ncp = list_len(cpaths) as usize;
            let lim = (ext.ndims as usize).min(ncp);
            for d in 0..lim {
                let xd = &ext.dim[d];
                let child = list_nth_ptr(cpaths, d as i32);
                if star_keeps_fact(xd.mode)
                    || xd.mode == SAGG_J_RANGE_SMALL
                    || xd.nkeys != 1
                    || xd.fsrc[0] != crate::agg::exec::par::wordsink::SAGG_SRC_ATTR
                    || child.is_null()
                {
                    continue;
                }
                let st = pg_op(8, &[0, u64::from(heap_oid), i64::from(xd.fatt[0]) as u64])?;
                if st[0] != 0 {
                    let sd = f64::from_bits(st[1]);
                    let ndv = if sd > 0.0 {
                        sd
                    } else if sd < 0.0 {
                        -sd * base_rows
                    } else {
                        0.0
                    };
                    if ndv > 0.0 {
                        let crows = f64::from_bits(node_fields(15, child)?[5]);
                        star_sel = star_sel.min((crows / ndv).clamp(0.0, 1.0));
                    }
                }
            }
            Ok(())
        })();
        if heap != base {
            let _ = c_try(|| relation_close(heap, 1));
        }
        let _ = c_try(|| relation_close(base, 1));
        res?;
        Ok(star_sel)
    }
}

unsafe fn index_probe_cost(root: *mut c_void, mut path: *const c_void) -> Result<f64, SiftError> {
    while !path.is_null() {
        let tag = node_tag(path);
        if tag == PWT_TAG_SUBQUERYSCANPATH || tag == PWT_TAG_LIMITPATH {
            path = u64_p(node_fields(16, path)?[3]);
        } else {
            break;
        }
    }
    if path.is_null() || node_tag(path) != PWT_TAG_INDEXPATH {
        return Ok(0.0);
    }
    let r = plan_op(7, &[p_u64(root), p_u64(path)])?;
    Ok(f64::from_bits(r[0]))
}

unsafe fn dead_lookup_probe_cost(
    root: *mut c_void,
    g: *const c_void,
    specs: &[*const CSiftAggSpec],
) -> Result<f64, SiftError> {
    if g.is_null() {
        return Ok(0.0);
    }
    let cpaths: *const c_void = u64_p(node_fields(16, g)?[4]);
    if cpaths.is_null() {
        return Ok(0.0);
    }
    let ncp = list_len(cpaths);
    let mut best = 0.0f64;
    // SAFETY: reads `specs[i]->derived_dead_left_dim1`.
    unsafe {
        for &sp in specs {
            let d = i32::from((*sp).derived_dead_left_dim1) - 1;
            if d < 0 || d >= ncp {
                continue;
            }
            let child = list_nth_ptr(cpaths, d);
            let probe = index_probe_cost(root, child)?;
            if probe > best {
                best = probe;
            }
        }
    }
    Ok(best)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_cohort_worth_stored(
    t: *const CTwoPlan,
    stored_arms: *const c_void,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let mut stored_specs = [ptr::null::<CSiftAggSpec>(); 64];
            let mut first_group: *const c_void = ptr::null();
            let mut nstored = 0usize;
            let n = list_len(stored_arms);
            for i in 0..n {
                if nstored >= stored_specs.len() {
                    break;
                }
                let si = list_nth_i32(stored_arms, i) as usize;
                let arm = &*(*t).arm.add(si);
                let mut g: *const c_void = ptr::null();
                let mut sp: *mut CSiftAggSpec = ptr::null_mut();
                let rd = c_try(|| {
                    sift_two_arm_read(arm.path, !arm.id.is_null(), &raw mut g, &raw mut sp)
                })?;
                if rd == TWO_ARM_STORED && !sp.is_null() {
                    if first_group.is_null() {
                        first_group = g;
                    }
                    stored_specs[nstored] = sp;
                    nstored += 1;
                }
            }
            if nstored == 0 {
                return Ok(true);
            }
            let sp0 = &*stored_specs[0];
            let ops = sift_store_ops_for_oid(sp0.relid, sp0.is_table)
                .cast::<crate::agg::exec::abi::win_topn::CSiftStoreOps>();
            if ops.is_null() || (*ops).preagg.is_null() {
                return Ok(true);
            }
            let Some(worth_fn) = (*(*ops).preagg).cohort_worth_stored else {
                return Ok(true);
            };
            let star_sel = two_arm_star_sel(first_group, stored_specs[0])?;
            let probe_cost =
                dead_lookup_probe_cost((*t).root, first_group, &stored_specs[..nstored])?;
            c_try(|| worth_fn(stored_specs.as_ptr(), nstored as i32, star_sel, probe_cost))
        })
    }
}
