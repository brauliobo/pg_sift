//! Rust-owned planner hook, costing, and AST loop orchestration for `f2_root_plan_ffi`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::common::pg_rs_call;
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::plan::cost::{CAmCostPgInput, CScatteredInArg};

use sift_abi::format::SIFT_BOUND_COMPS;
use sift_abi::pg::{
    DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID,
};

use crate::f2::consts::SIFT_POINT_SAMPLE;

#[inline]
const fn ord_is_time(t: u32) -> bool {
    t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID
}

#[inline]
const fn ord_key_type(t: u32) -> bool {
    t == INT2OID || t == INT4OID || t == INT8OID || ord_is_time(t)
}

#[inline]
fn card_ndv(ndv: f64, rows: f64, sample: f64) -> f64 {
    if ndv <= 0.0 || rows <= 0.0 {
        return 0.0;
    }
    let ratio = (sample / rows).min(1.0);
    ndv * (1.0 - (-ratio * (rows / ndv.max(1.0))).exp())
}

unsafe fn enough_groups(
    root: *mut sift_abi::HostPlannerInfo,
    path: *mut c_void,
    exprs: &[*mut c_void],
    rows: f64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut estimate = 0.0;
    let st = unsafe {
        leaf::f2r_num_groups(
            root.cast(),
            path,
            exprs.as_ptr(),
            exprs.len() as i32,
            &mut estimate,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let sample = SIFT_POINT_SAMPLE as f64;
    Ok(card_ndv(estimate, rows, sample) >= sample / 4.0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_ord_withhold_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut HostRel,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut bc = leaf::RootPlannerIndexes::default();
            let st = leaf::f2r_planner_indexes(root, rel.cast(), &mut bc, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            crate::f2::storage::meta::plan::sift_meta_plan_cache_begin_glob(bc.glob);
            let n = bc.count as usize;
            let list_ptr: *mut *mut c_void = bc.indexes;
            let mut out_st = SiftStatus::Ok;
            for i in 0..n {
                let st = leaf::f2r_withhold_order(*list_ptr.add(i), eb);
                if st != SiftStatus::Ok {
                    out_st = st;
                    break;
                }
            }
            if !list_ptr.is_null() {
                pg_free(list_ptr);
            }
            crate::f2::storage::meta::plan::sift_meta_plan_cache_end_glob(true);
            out_st
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_ord_pathlist_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut HostRel,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut c = leaf::RootOrderedPaths::default();
            let st = leaf::f2r_ordered_paths(rel.cast(), &mut c, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            let paths: *mut *mut c_void = c.paths;
            let npaths = c.npaths as usize;
            let rinfos = c.restrictions;
            let nrinfos = c.nrestrictions as usize;
            let mut added: Vec<*mut c_void> = Vec::new();
            let mut out_st = SiftStatus::Ok;
            'outer: for pi in 0..npaths {
                let p = *paths.add(pi);
                let mut picked: *mut c_void = ptr::null_mut();
                let mut picked_n: i32 = 0;
                for &ri in sift_pg_base::guard::opt_slice(rinfos, nrinfos) {
                    let mut vc = leaf::RootCompareShape::default();
                    leaf::f2r_compare_shape(p, ri, &mut vc);
                    let ncomp = vc.nargs;
                    let max_comp = vc.nkeys.min(SIFT_BOUND_COMPS as i32);
                    if ncomp <= 0 || ncomp > max_comp || vc.present {
                        continue;
                    }
                    let mut ok = true;
                    for comp in 0..ncomp {
                        let mut cc = leaf::RootCompareTypes::default();
                        let st = leaf::f2r_compare_types(
                            root.cast(),
                            rel.cast(),
                            p,
                            ri,
                            comp,
                            &mut cc,
                            eb,
                        );
                        if st != SiftStatus::Ok {
                            out_st = st;
                            break 'outer;
                        }
                        let lt = cc.left_type;
                        let rt = cc.right_type;
                        if !cc.matches
                            || !ord_key_type(lt)
                            || !ord_key_type(rt)
                            || (lt != rt && ord_is_time(lt))
                        {
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        picked = ri;
                        picked_n = ncomp;
                        break;
                    }
                }
                if !picked.is_null() {
                    let mut ac = core::ptr::null_mut();
                    let st = leaf::f2r_compare_path(root, p, picked, picked_n, &mut ac, eb);
                    if st != SiftStatus::Ok {
                        out_st = st;
                        break 'outer;
                    }
                    if !ac.is_null() {
                        added.push(ac);
                    }
                }
            }
            if !paths.is_null() {
                pg_free(paths);
            }
            if !rinfos.is_null() {
                pg_free(rinfos);
            }
            if out_st == SiftStatus::Ok {
                for np in added {
                    let st = leaf::f2r_add_path(rel.cast(), np, eb);
                    if st != SiftStatus::Ok {
                        return st;
                    }
                }
            }
            out_st
        });
    }
}

pub(super) unsafe fn cost_gather_rust(
    root: *mut sift_abi::HostPlannerInfo,
    path: *mut c_void,
    inp: *mut CAmCostPgInput,
    sin: *mut CScatteredInArg,
    rel_out: *mut *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *rel_out = ptr::null_mut();

        let mut c0 = leaf::RootCostInputs::default();

        let st = leaf::f2r_cost_inputs(root, path, &mut c0, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let irel = c0.irel;
        *rel_out = irel.cast();
        crate::f2::storage::meta::plan::sift_meta_plan_cache_begin_glob(c0.glob);
        let meta = crate::f2::storage::root::cache::sift_f2_manifest_meta_plan(irel.cast());
        let index_ncols = c0.ncols;
        let nkey = c0.nkeys;
        let lead_col = c0.lead_col;
        let n_clauses = c0.nclauses;
        let n_rest = c0.nrest;
        let index_only = c0.index_only;
        let has_pathkeys = c0.has_pathkeys;
        let has_sortopfamily = c0.has_sortopfamily;
        let has_epoch = c0.has_epoch;
        let manifest_version = meta.manifest_version;
        let total_rows = meta.total_rows;
        let total_dead = meta.total_dead;
        let total_bytes = meta.total_bytes;
        let shared_buffers = c0.buffers as f64;
        let point_max_vals = c0.max_vals;
        let point_max_comp = c0.max_comp as usize;
        let random_page_cost = c0.random_page_cost;
        let cpu_operator_cost = c0.cpu_operator_cost;
        let cpu_index_tuple_cost = c0.cpu_index_tuple_cost;
        let seq_page_cost = c0.seq_page_cost;
        let index_pages = c0.index_pages;
        let f_time = c0.f_time;
        let sel = c0.sel;
        let f_mark = c0.f_mark;
        let rel_tuples = c0.rel_tuples.max(1.0);
        let loc = core::ptr::read(crate::f2::manifest::pg_io::sift_f2_pg_rel_locator(
            irel.cast(),
        ));

        let lead_corr = if has_pathkeys && has_sortopfamily {
            let mut cc = 0.0;
            let st = leaf::f2r_correlation(root.cast(), path, &mut cc, err);
            if st != SiftStatus::Ok {
                return st;
            }
            cc
        } else {
            0.0
        };

        // Per-column filter loop
        let mut n_filt: c_int = 0;
        let mut lead_sel: f64 = 1.0;
        let mut filt_ops: f64 = 0.0;
        let mut all_in_lists: Vec<*mut c_void> = Vec::new();
        for k in 0..index_ncols {
            let mut kc = leaf::RootColumnClauses::default();
            let st = leaf::f2r_column_clauses(root.cast(), path, k, &mut kc, err);
            if st != SiftStatus::Ok {
                return st;
            }
            let nr = kc.count as usize;
            if nr == 0 {
                continue;
            }
            n_filt += 1;
            let rinfos = kc.clauses;
            let integer = ord_key_type(kc.expr_type);
            let fam = kc.family;
            let col_sel = kc.selectivity;
            let mut ops: f64 = 0.0;
            let mut single = false;
            let mut in_l: Vec<*mut c_void> = Vec::new();
            for j in 0..nr {
                let ri = *rinfos.add(j);
                let mut rc = leaf::RootFilterClause::default();
                let st = leaf::f2r_filter_clause(root.cast(), ri, fam, &mut rc, err);
                if st != SiftStatus::Ok {
                    pg_free(rinfos);
                    return st;
                }
                let kind = rc.kind;
                let eq_strat = rc.equality;
                let is_const = rc.is_const;
                let use_or = rc.use_or;
                if kind == 1 {
                    ops = ops.max(1.0 / 64.0);
                } else if integer && kind == 2 && eq_strat {
                    single = true;
                } else if integer && kind == 3 && is_const && use_or && eq_strat {
                    if rc.estimate <= 1 {
                        single = true;
                    } else {
                        in_l.push(ri);
                    }
                } else {
                    ops = 2.0;
                }
            }
            pg_free(rinfos);
            if single {
                ops = ops.max(1.0);
            } else {
                all_in_lists.extend_from_slice(&in_l);
            }
            filt_ops += if index_only { 2.0 } else { ops };
            lead_sel = lead_sel.min(col_sel);
        }
        let in_lists_cost = if !all_in_lists.is_empty() {
            let mut estimate = 0.0;
            let st = leaf::f2r_in_lists_cost(
                path,
                all_in_lists.as_ptr(),
                all_in_lists.len() as i32,
                &mut estimate,
                err,
            );
            if st != SiftStatus::Ok {
                return st;
            }
            estimate
        } else {
            0.0
        };

        // Point lookups estimate
        let rows = ((total_rows as f64) - (total_dead as f64)).max(1.0);
        let mut lookups: c_int = 0;
        if rows >= 1000.0 && n_clauses > 0 {
            let mut exprs: Vec<*mut c_void> = Vec::new();
            let mut prod: f64 = 1.0;
            let mut fewest: c_int = 0;
            for ci in 0..n_clauses {
                let mut cc = leaf::RootPointClause::default();
                let st = leaf::f2r_point_clause(path, ci, &mut cc, err);
                if st != SiftStatus::Ok {
                    return st;
                }
                let icol = cc.col;
                let et = cc.expr_type;
                let det = cc.deterministic;
                let nv = cc.values;
                let expr = cc.expr;
                let ok_ty = ord_key_type(et)
                    || et == UUIDOID
                    || ((et == TEXTOID || et == VARCHAROID) && det);
                if icol == lead_col || !ok_ty || nv == 0 || nv > point_max_vals {
                    continue;
                }
                if fewest == 0 || (nv as c_int) < fewest {
                    let one = [expr];
                    let enough = match enough_groups(root, path, &one, rel_tuples, err) {
                        Ok(enough) => enough,
                        Err(st) => return st,
                    };
                    if enough {
                        fewest = nv as c_int;
                    }
                }
                exprs.push(expr);
                prod *= f64::from(nv);
            }
            if fewest == 0
                && exprs.len() > 1
                && exprs.len() <= point_max_comp
                && prod <= f64::from(point_max_vals)
            {
                let enough = match enough_groups(root, path, &exprs, rel_tuples, err) {
                    Ok(enough) => enough,
                    Err(st) => return st,
                };
                if enough {
                    fewest = prod as c_int;
                }
            }
            lookups = fewest;
        }

        *inp = CAmCostPgInput {
            locator: loc,
            manifest_version,
            total_rows,
            total_dead,
            total_bytes,
            has_epoch,
            nkey,
            index_only,
            has_pathkeys,
            has_sortopfamily,
            index_ncols,
            index_pages,
            n_clauses,
            n_filt,
            n_rest,
            lookups,
            sel,
            f_time,
            f_mark,
            lead_sel,
            filt_ops,
            in_lists_cost,
            seq_page_cost,
            random_page_cost,
            shared_buffers,
            cpu_operator_cost,
            cpu_index_tuple_cost,
            lead_corr,
        };

        // Scattered IN analysis on lead_col
        if nkey > 0 && lead_col >= 0 {
            let mut kc = leaf::RootColumnClauses::default();
            let st = leaf::f2r_column_clauses(root.cast(), path, lead_col, &mut kc, err);
            if st != SiftStatus::Ok {
                return st;
            }
            let nr = kc.count as usize;
            let rinfos = kc.clauses;
            let fam = kc.family;
            let mut cs_loaded = false;
            let mut cs_has_range = false;
            let mut cs_min = 0i64;
            let mut cs_max = 0i64;
            let mut mnc: f64 = 0.0;
            let mut arrs: Vec<*mut c_void> = Vec::new();
            for j in 0..nr {
                let ri = *rinfos.add(j);
                let mut rc = leaf::RootFilterClause::default();
                let st = leaf::f2r_filter_clause(root.cast(), ri, fam, &mut rc, err);
                if st != SiftStatus::Ok {
                    if !rinfos.is_null() {
                        pg_free(rinfos);
                    }
                    return st;
                }
                let kind = rc.kind;
                let eq_strat = rc.equality;
                let is_const = rc.is_const;
                let use_or = rc.use_or;
                let const_nonnull = rc.nonnull;
                if kind == 2 && eq_strat {
                    (*sin).has_eq = true;
                } else if kind == 3 && use_or && eq_strat {
                    let nv = if is_const {
                        rc.length as f64
                    } else {
                        rc.estimate as f64
                    };
                    if nv >= 2.0 {
                        (*sin).has_in = true;
                        if is_const && const_nonnull && nv <= 256.0 && arrs.len() < 8 {
                            if !cs_loaded {
                                let mut vc = leaf::RootCardRange::default();
                                let st = leaf::f2r_card_range(path, irel, &mut vc, err);
                                if st != SiftStatus::Ok {
                                    if !rinfos.is_null() {
                                        pg_free(rinfos);
                                    }
                                    return st;
                                }
                                cs_loaded = true;
                                cs_has_range = vc.has_range;
                                cs_min = vc.min_value;
                                cs_max = vc.max_value;
                                if cs_has_range {
                                    (*sin).has_range = true;
                                    (*sin).min_i64 = cs_min;
                                    (*sin).max_i64 = cs_max;
                                }
                            }
                            if cs_has_range && cs_max > cs_min {
                                arrs.push(rc.array);
                            } else {
                                mnc = mnc.max(nv);
                            }
                        } else if !is_const || const_nonnull {
                            mnc = mnc.max(nv);
                        }
                    }
                }
            }
            if !rinfos.is_null() {
                pg_free(rinfos);
            }
            (*sin).max_nonconst_runs = mnc;
            let mut val_off: c_int = 0;
            for arr in arrs {
                let mut ac = leaf::RootArrayValues::default();
                let st = leaf::f2r_array_values(
                    arr,
                    (&raw mut (*sin).list_vals[val_off as usize]),
                    256 - val_off,
                    &mut ac,
                    err,
                );
                if st != SiftStatus::Ok {
                    return st;
                }
                if ac.fits {
                    let nl = (*sin).nlists as usize;
                    (*sin).list_offs[nl] = val_off;
                    (*sin).list_lens[nl] = ac.count;
                    (*sin).nlists += 1;
                    val_off += ac.count;
                } else {
                    let nv = ac.length;
                    if nv > (*sin).max_nonconst_runs {
                        (*sin).max_nonconst_runs = nv;
                    }
                }
            }
        }
        SiftStatus::Ok
    }
}
