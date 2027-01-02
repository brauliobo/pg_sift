use crate::abi::par::{
    PG_AGGKIND_NORMAL, PWT_TAG_INDEXPATH, PWT_TAG_LIMITPATH, PWT_TAG_RELABEL, PWT_TAG_SUBQUERYSCANPATH, PWT_TAG_VAR,
    SAGG_J_RANGE_SMALL, TWO_ARM_STORED,
};
use crate::abi::pg_leaves::{
    c_try, estimate_num_groups, exprType, exprTypmod, fast_relation, get_typavgwidth, getBaseType, list_iter_int,
    list_iter_ptr, list_len, list_nth_ptr, node_fields, node_tag, pg_type_len_byval, pwt_statistic, relation_open,
    sift_plan_index_cost, sift_plan_width, sift_pwt_combinable, u64_p,
};
use crate::abi::spec::{CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::abi::win_topn::CTwoPlan;
use crate::consts::SAGG_C_TEXT;
use crate::generic::exports::sift_agg_gen_fits;
use crate::host::{sift_agg_key_generic, sift_store_ops_for_oid};
use crate::pg::externs::{relation_close, work_mem};

use crate::two::plan_bridges::{CTwoGenKeyMeta, sift_rs_two_gen_fits_generic};
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::planner::live;
use sift_pg_sys::pg::get_hash_memory_limit;
#[inline]
fn is_distinct_kind(kind: u32) -> bool {
    matches!(
        kind,
        sift_abi::agg::SAGG_COUNT_DISTINCT | sift_abi::agg::SAGG_SUM_DISTINCT | sift_abi::agg::SAGG_AVG_DISTINCT
    )
}
#[inline]
fn star_keeps_fact(mode: u32) -> bool {
    matches!(mode, 2 | 7 | 12)
}
fn two_gen_can_spill(spec: &CSiftAggSpec) -> Result<bool, SiftError> {
    unsafe {
        if spec.keys.count() == 0 {
            return Ok(false);
        }
        if spec.sets.contains(&0) {
            return Ok(false);
        }
        for a in list_iter_ptr::<u8>(spec.genref.cast()) {
            let af = node_fields::aggregate(live(a)?);
            if af[4] != 0 || af[5] != 0 || af[2] != PG_AGGKIND_NORMAL {
                return Ok(false);
            }
            if !c_try(|| sift_pwt_combinable(a.cast()))? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
fn var_rel_width(
    root: Option<&sift_abi::HostPlannerInfo>,
    e: Option<&sift_abi::PgNode>,
    fallback: i32,
) -> Result<i32, SiftError> {
    let Some(root) = root else { return Ok(fallback) };
    let mut e = e.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        while !e.is_null() && node_tag(PgRef::from_raw(e.cast())) == PWT_TAG_RELABEL {
            e = u64_p(node_fields::unwrap(live(e)?)[0]);
        }
        if e.is_null() || node_tag(PgRef::from_raw(e.cast())) != PWT_TAG_VAR {
            return Ok(fallback);
        }
        let vf = node_fields::var(live(e)?);
        Ok(sift_plan_width(root, vf[0] as u32, vf[1] as i16, fallback))
    }
}
fn input_avg_width(t: &CTwoPlan, e: Option<&sift_pg_base::sys::pg::Expr>, typid: u32) -> Result<i32, SiftError> {
    let e_ptr = e.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        let tm = c_try(|| exprTypmod(e_ptr.cast()))?;
        let fb = c_try(|| get_typavgwidth(typid, tm))?;
        let mut w = var_rel_width(t.root.as_ref(), e_ptr.cast::<sift_abi::PgNode>().as_ref(), fb)?;
        let mut n = e_ptr;
        while !n.is_null() && node_tag(PgRef::from_raw(n.cast())) == PWT_TAG_RELABEL {
            n = u64_p(node_fields::unwrap(live(n)?)[0]);
        }
        if !n.is_null() && node_tag(PgRef::from_raw(n.cast())) == PWT_TAG_VAR {
            let vf = node_fields::var(live(n)?);
            if (vf[0] as u32) == t.srti {
                let att = vf[1] as i64 as i32;
                for i in 0..(t.narms as usize) {
                    let arm = &*t.arm.add(i);
                    if att >= 1 && att <= list_len(arm.cols.cast::<PgList>().as_ref()) {
                        let col = list_nth_ptr(arm.cols.cast::<PgList>().as_ref(), att - 1);
                        w = var_rel_width(
                            arm.sub.cast::<sift_abi::HostPlannerInfo>().as_ref(),
                            col.cast::<sift_abi::PgNode>().as_ref(),
                            w,
                        )?;
                    }
                }
            }
        }
        Ok(w)
    }
}
pub(super) fn sift_two_gen_fits(t: &CTwoPlan, cells: f64, groups: f64) -> Result<bool, SiftError> {
    unsafe {
        let spec = t.spec;
        if two_gen_can_spill(&*(spec))? {
            return Ok(true);
        }
        let sets = (*spec).sets;
        let keyed_sets = if sets.is_empty() {
            i32::from((*spec).keys.count() > 0)
        } else {
            sets.iter().filter(|&&mask| mask != 0).count() as i32
        };
        let spec_keys = &(*spec).keys;
        let has_gen_key = spec_keys.iter().any(|key| sift_agg_key_generic(&*spec, key));
        let mut has_dist = false;
        for j in 0..(&*spec).calls.len() {
            has_dist |= is_distinct_kind((&*spec).calls[j].kind);
        }
        let avail = sift_agg_two::plan::two_gen_avail_mem(get_hash_memory_limit() as u64, work_mem, has_dist);
        let ngen = list_len(((*spec).genref).cast::<PgList>().as_ref());
        if keyed_sets == 0 {
            return Ok(sift_agg_two::plan::two_gen_unkeyed_fits(ngen, (*spec).sets.count(), avail)
                && c_try(|| sift_agg_gen_fits(spec.cast(), f64::from((*spec).sets.count().max(1))))?);
        }
        if !has_gen_key {
            let est = c_try(|| {
                estimate_num_groups(
                    t.root.cast(),
                    t.group_exprs.cast(),
                    cells.max(1.0),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            })? * f64::from((*spec).sets.count().max(1));
            return c_try(|| sift_agg_gen_fits(spec.cast(), groups.max(est)));
        }
        let mut keys =
            [CTwoGenKeyMeta { is_generic: false, is_text: false, typbyval: true, avg_width: 0 }; SIFT_AGG_MAX_KEYS];
        for i in 0..(&*spec).keys.len() {
            let k = (*spec).keys.as_ptr().add(i);
            let e = list_nth_ptr(t.inputs.cast::<PgList>().as_ref(), i32::from((*k).attno) - 1);
            let typid = c_try(|| getBaseType(exprType(e.cast())))?;
            let is_gen = sift_agg_key_generic(&*spec, &*k);
            let bv = if is_gen { pg_type_len_byval(typid)?.1 } else { true };
            keys[i] = CTwoGenKeyMeta {
                is_generic: is_gen,
                is_text: crate::common::agg_class_of_oid(typid) == SAGG_C_TEXT,
                typbyval: bv,
                avg_width: input_avg_width(t, e.cast::<sift_pg_base::sys::pg::Expr>().as_ref(), typid)?,
            };
        }
        Ok(sift_rs_two_gen_fits_generic(
            keyed_sets,
            (*spec).calls.count(),
            ngen,
            cells,
            groups,
            avail,
            &keys[..(&*spec).keys.len()],
        ))
    }
}
fn two_arm_star_sel(g: Option<&sift_pg_base::sys::pg::CustomPath>, spec: &CSiftAggSpec) -> Result<f64, SiftError> {
    let Some(g) = g.filter(|_| !spec.ext.is_null()) else {
        return Ok(1.0);
    };
    unsafe {
        let cpaths: *const PgList = u64_p(node_fields::path_data(live(ptr::from_ref(g))?)[4]);
        if cpaths.is_null() {
            return Ok(1.0);
        }
        let lock = sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw();
        let base = c_try(|| relation_open(spec.relid, lock))?;
        let binfo = fast_relation(&*base.cast());
        let heap = if spec.is_table { base } else { c_try(|| relation_open(binfo[0] as u32, lock))? };
        let (heap_oid, base_rows) = if spec.is_table {
            (spec.relid, f64::from_bits(binfo[1]).max(1.0))
        } else {
            let hinfo = fast_relation(&*heap.cast());
            (binfo[0] as u32, f64::from_bits(hinfo[1]).max(1.0))
        };
        let mut star_sel = 1.0f64;
        let res = (|| -> Result<(), SiftError> {
            let ext = &*spec.ext;
            let ncp = list_len(cpaths.cast::<PgList>().as_ref()) as usize;
            let lim = (ext.ndims as usize).min(ncp);
            for (xd, child) in ext.dim[..lim].iter().zip(list_iter_ptr::<u8>(cpaths.cast())) {
                if star_keeps_fact(xd.mode)
                    || xd.mode == SAGG_J_RANGE_SMALL
                    || xd.nkeys != 1
                    || xd.fsrc[0] != crate::par::wordsink::SAGG_SRC_ATTR
                    || child.is_null()
                {
                    continue;
                }
                let st = pwt_statistic(heap_oid, i32::from(xd.fatt[0]))?;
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
                        let crows = f64::from_bits(node_fields::path(live(child)?)[5]);
                        star_sel = star_sel.min((crows / ndv).clamp(0.0, 1.0));
                    }
                }
            }
            Ok(())
        })();
        let mut res = res;
        if heap != base {
            res = res.and(c_try(|| relation_close(heap, lock)));
        }
        res = res.and(c_try(|| relation_close(base, lock)));
        res?;
        Ok(star_sel)
    }
}
fn index_probe_cost(root: &mut sift_abi::HostPlannerInfo, path: Option<&sift_abi::PgNode>) -> Result<f64, SiftError> {
    let mut path = path.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        while !path.is_null() {
            let tag = node_tag(PgRef::from_raw(path.cast()));
            if tag == PWT_TAG_SUBQUERYSCANPATH || tag == PWT_TAG_LIMITPATH {
                path = u64_p(node_fields::path_data(live(path)?)[3]);
            } else {
                break;
            }
        }
        if path.is_null() || node_tag(PgRef::from_raw(path.cast())) != PWT_TAG_INDEXPATH {
            return Ok(0.0);
        }
        c_try(|| sift_plan_index_cost(root, path.cast::<sift_pg_base::sys::pg::IndexPath>().cast_mut()))
    }
}
fn dead_lookup_probe_cost(
    root: &mut sift_abi::HostPlannerInfo,
    g: Option<&sift_pg_base::sys::pg::CustomPath>,
    specs: &[Option<&CSiftAggSpec>],
) -> Result<f64, SiftError> {
    let Some(g) = g else {
        return Ok(0.0);
    };
    unsafe {
        let cpaths: *const PgList = u64_p(node_fields::path_data(live(ptr::from_ref(g))?)[4]);
        if cpaths.is_null() {
            return Ok(0.0);
        }
        let mut best = 0.0f64;

        let ncp = list_len(cpaths.cast::<PgList>().as_ref());
        for sp in specs.iter().flatten() {
            let d = i32::from((*sp).derived_dead_left_dim1) - 1;
            if d < 0 || d >= ncp {
                continue;
            }
            let child = list_nth_ptr(cpaths.cast::<PgList>().as_ref(), d);
            let probe = index_probe_cost(root, child.cast::<sift_abi::PgNode>().as_ref())?;
            if probe > best {
                best = probe;
            }
        }

        Ok(best)
    }
}
pub(super) fn sift_two_cohort_worth_stored(t: &CTwoPlan, stored_arms: Option<&PgList>) -> Result<bool, SiftError> {
    let stored_arms = stored_arms.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        let mut stored_specs = [None; 64];
        let mut first_group: *const c_void = ptr::null();
        let mut nstored = 0usize;
        for si in list_iter_int(stored_arms.cast()) {
            if nstored >= stored_specs.len() {
                break;
            }
            let si = si as usize;
            let arm = &*t.arm.add(si);
            let (g, sp, rd) =
                super::ops::inspect_path(arm.path.cast::<sift_abi::PgNode>().as_ref(), !arm.id.is_null())?;
            if rd == TWO_ARM_STORED && sp.is_some() {
                if first_group.is_null() {
                    first_group = g.cast();
                }
                stored_specs[nstored] = sp;
                nstored += 1;
            }
        }

        let Some(sp0) = stored_specs[0] else { return Ok(true) };
        let ops = sift_store_ops_for_oid(sp0.relid, sp0.is_table).cast::<crate::abi::win_topn::CSiftStoreOps>();
        if ops.is_null() || (*ops).preagg.is_null() {
            return Ok(true);
        }
        let Some(worth_fn) = (*(*ops).preagg).cohort_worth_stored else {
            return Ok(true);
        };
        let fg = first_group.cast::<sift_pg_base::sys::pg::CustomPath>().as_ref();
        let star_sel = two_arm_star_sel(fg, sp0)?;
        let probe_cost = dead_lookup_probe_cost(&mut *t.root, fg, &stored_specs[..nstored])?;
        c_try(|| worth_fn(stored_specs.as_ptr().cast(), nstored as i32, star_sel, probe_cost))
    }
}
