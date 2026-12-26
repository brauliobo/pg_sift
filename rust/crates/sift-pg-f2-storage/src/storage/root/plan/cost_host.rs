//! Rust-owned planner hook, costing, and AST loop orchestration for `f2_root_plan_ffi`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::{CRelFileLocator, pg_free};
use crate::f2::storage::common::pg_rs_call;
use crate::f2::storage::root::host::F2rCall;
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
unsafe fn call_75_sub(
    sub: i64,
    root: *mut c_void,
    path: *mut c_void,
    i1: i64,
    u0: u64,
    err: *mut SiftErrBuf,
) -> Result<F2rCall, SiftStatus> {
    let mut c = F2rCall::new();
    c.i[0] = sub;
    c.p[0] = root;
    c.p[1] = path;
    c.i[1] = i1;
    c.u[0] = u0;
    let st = unsafe { c.r(75, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(c)
}

#[inline]
unsafe fn call_75_list(
    kind: i64,
    root: *mut c_void,
    path: *mut c_void,
    items: &mut [*mut c_void],
    err: *mut SiftErrBuf,
) -> Result<f64, SiftStatus> {
    let mut c = F2rCall::new();
    c.i[0] = 5;
    c.i[1] = kind;
    c.p[0] = root;
    c.p[1] = path;
    c.p[2] = items.as_mut_ptr().cast();
    c.i[2] = items.len() as i64;
    let st = unsafe { c.r(75, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(f64::from_bits(c.u[0]))
}

#[inline]
unsafe fn call_74_ri(
    sub: i64,
    root: *mut c_void,
    rel: *mut c_void,
    p: *mut c_void,
    ri: *mut c_void,
    i1: i64,
    err: *mut SiftErrBuf,
) -> Result<F2rCall, SiftStatus> {
    let mut c = F2rCall::new();
    c.i[0] = sub;
    c.p[0] = root;
    c.p[1] = rel;
    c.p[2] = p;
    c.p[3] = ri;
    c.i[1] = i1;
    let st = unsafe { c.r(74, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(c)
}

#[inline]
fn card_ndv(ndv: f64, rows: f64, sample: f64) -> f64 {
    if ndv <= 0.0 || rows <= 0.0 {
        return 0.0;
    }
    let ratio = (sample / rows).min(1.0);
    ndv * (1.0 - (-ratio * (rows / ndv.max(1.0))).exp())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_ord_withhold_rs(root: *mut c_void, rel: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut bc = F2rCall::new();
            bc.i[0] = 0;
            bc.p[0] = root;
            bc.p[1] = rel;
            let st = bc.r(74, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            crate::f2::storage::meta::plan::sift_meta_plan_cache_begin_glob(bc.p[3]);
            let n = bc.i[1] as usize;
            let list_ptr: *mut *mut c_void = bc.p[2].cast();
            let mut out_st = SiftStatus::Ok;
            for i in 0..n {
                let mut ic = F2rCall::new();
                ic.i[0] = 1;
                ic.p[0] = *list_ptr.add(i);
                let st = ic.r(74, eb);
                if st != SiftStatus::Ok {
                    out_st = st;
                    break;
                }
            }
            if !list_ptr.is_null() {
                pg_free(list_ptr.cast());
            }
            crate::f2::storage::meta::plan::sift_meta_plan_cache_end_glob(true);
            out_st
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_ord_pathlist_rs(root: *mut c_void, rel: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut c = F2rCall::new();
            c.i[0] = 3;
            c.p[0] = root;
            c.p[1] = rel;
            let st = c.r(74, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            let paths: *mut *mut c_void = c.p[2].cast();
            let npaths = c.i[1] as usize;
            let rinfos: *mut *mut c_void = c.p[3].cast();
            let nrinfos = c.i[2] as usize;
            let mut added: Vec<*mut c_void> = Vec::new();
            let mut out_st = SiftStatus::Ok;
            'outer: for pi in 0..npaths {
                let p = *paths.add(pi);
                let mut picked: *mut c_void = ptr::null_mut();
                let mut picked_n: i64 = 0;
                for ri_idx in 0..nrinfos {
                    let ri = *rinfos.add(ri_idx);
                    let vc = match call_74_ri(4, root, rel, p, ri, 0, eb) {
                        Ok(v) => v,
                        Err(st) => {
                            out_st = st;
                            break 'outer;
                        }
                    };
                    let ncomp = vc.i[1];
                    let max_comp = vc.i[2].min(SIFT_BOUND_COMPS as i64);
                    if ncomp <= 0 || ncomp > max_comp || vc.b[0] {
                        continue;
                    }
                    let mut ok = true;
                    for comp in 0..ncomp {
                        let cc = match call_74_ri(5, root, rel, p, ri, comp, eb) {
                            Ok(v) => v,
                            Err(st) => {
                                out_st = st;
                                break 'outer;
                            }
                        };
                        let lt = cc.u[0] as u32;
                        let rt = cc.u[1] as u32;
                        if !cc.b[0]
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
                    let mut ac = F2rCall::new();
                    ac.i[0] = 6;
                    ac.p[0] = root;
                    ac.p[1] = p;
                    ac.p[2] = picked;
                    ac.i[1] = picked_n;
                    let st = ac.r(74, eb);
                    if st != SiftStatus::Ok {
                        out_st = st;
                        break 'outer;
                    }
                    if !ac.p[3].is_null() {
                        added.push(ac.p[3]);
                    }
                }
            }
            if !paths.is_null() {
                pg_free(paths.cast());
            }
            if !rinfos.is_null() {
                pg_free(rinfos.cast());
            }
            if out_st == SiftStatus::Ok {
                for np in added {
                    let mut pc = F2rCall::new();
                    pc.i[0] = 7;
                    pc.p[0] = rel;
                    pc.p[1] = np;
                    let st = pc.r(74, eb);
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
    root: *mut c_void,
    path: *mut c_void,
    inp: *mut CAmCostPgInput,
    sin: *mut CScatteredInArg,
    rel_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *rel_out = ptr::null_mut();
        let mut dv = [0.0f64; 9];
        let mut c0 = F2rCall::new();
        c0.i[0] = 0;
        c0.p[0] = root;
        c0.p[1] = path;
        c0.p[4] = dv.as_mut_ptr().cast();
        let st = c0.r(75, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let irel = c0.p[2];
        *rel_out = irel;
        crate::f2::storage::meta::plan::sift_meta_plan_cache_begin_glob(c0.p[3]);
        let meta = crate::f2::storage::root::cache::sift_f2_manifest_meta_plan(irel);
        let index_ncols = c0.i[1] as c_int;
        let nkey = c0.i[2] as c_int;
        let lead_col = c0.i[3] as c_int;
        let n_clauses = c0.i[4] as c_int;
        let n_rest = c0.i[5] as c_int;
        let index_only = c0.b[0];
        let has_pathkeys = c0.b[1];
        let has_sortopfamily = c0.b[2];
        let has_epoch = c0.b[3];
        let manifest_version = meta.manifest_version;
        let total_rows = meta.total_rows;
        let total_dead = meta.total_dead;
        let total_bytes = meta.total_bytes;
        let shared_buffers = c0.u[0] as f64;
        let point_max_vals = c0.u[1] as u32;
        let point_max_comp = c0.u[2] as usize;
        let random_page_cost = dv[0];
        let cpu_operator_cost = dv[1];
        let cpu_index_tuple_cost = dv[2];
        let seq_page_cost = dv[3];
        let index_pages = dv[4];
        let f_time = dv[5];
        let sel = dv[6];
        let f_mark = dv[7];
        let rel_tuples = dv[8].max(1.0);
        let loc = core::ptr::read(
            crate::f2::manifest::pg_io::sift_f2_pg_rel_locator(irel).cast::<CRelFileLocator>(),
        );

        let lead_corr = if has_pathkeys && has_sortopfamily {
            let mut cc = F2rCall::new();
            cc.i[0] = 2;
            cc.p[0] = root;
            cc.p[1] = path;
            let st = cc.r(75, err);
            if st != SiftStatus::Ok {
                return st;
            }
            f64::from_bits(cc.u[0])
        } else {
            0.0
        };

        // Per-column filter loop (was C sub 3)
        let mut n_filt: c_int = 0;
        let mut lead_sel: f64 = 1.0;
        let mut filt_ops: f64 = 0.0;
        let mut all_in_lists: Vec<*mut c_void> = Vec::new();
        for k in 0..index_ncols {
            let kc = match call_75_sub(3, root, path, i64::from(k), 0, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
            let nr = kc.i[2] as usize;
            if nr == 0 {
                continue;
            }
            n_filt += 1;
            let rinfos: *mut *mut c_void = kc.p[2].cast();
            let integer = ord_key_type(kc.u[0] as u32);
            let fam = kc.u[1] as u32;
            let col_sel = f64::from_bits(kc.u[2]);
            let mut ops: f64 = 0.0;
            let mut single = false;
            let mut in_l: Vec<*mut c_void> = Vec::new();
            for j in 0..nr {
                let ri = *rinfos.add(j);
                let rc = match call_75_sub(4, root, ri, 0, u64::from(fam), err) {
                    Ok(v) => v,
                    Err(st) => {
                        pg_free(rinfos.cast());
                        return st;
                    }
                };
                let kind = rc.i[1];
                let eq_strat = rc.b[0];
                let is_const = rc.b[1];
                let use_or = rc.b[2];
                if kind == 1 {
                    ops = ops.max(1.0 / 64.0);
                } else if integer && kind == 2 && eq_strat {
                    single = true;
                } else if integer && kind == 3 && is_const && use_or && eq_strat {
                    if rc.i[2] <= 1 {
                        single = true;
                    } else {
                        in_l.push(ri);
                    }
                } else {
                    ops = 2.0;
                }
            }
            pg_free(rinfos.cast());
            if single {
                ops = ops.max(1.0);
            } else {
                all_in_lists.extend_from_slice(&in_l);
            }
            filt_ops += if index_only { 2.0 } else { ops };
            lead_sel = lead_sel.min(col_sel);
        }
        let in_lists_cost = if !all_in_lists.is_empty() {
            match call_75_list(0, root, path, &mut all_in_lists, err) {
                Ok(v) => v,
                Err(st) => return st,
            }
        } else {
            0.0
        };

        // Point lookups estimate (was C sub 4)
        let rows = ((total_rows as f64) - (total_dead as f64)).max(1.0);
        let mut lookups: c_int = 0;
        if rows >= 1000.0 && n_clauses > 0 {
            let mut exprs: Vec<*mut c_void> = Vec::new();
            let mut prod: f64 = 1.0;
            let mut fewest: c_int = 0;
            for ci in 0..n_clauses {
                let cc = match call_75_sub(7, root, path, i64::from(ci), 0, err) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                let icol = cc.i[2] as c_int;
                let et = cc.u[0] as u32;
                let det = cc.b[0];
                let nv = cc.u[1] as u32;
                let expr = cc.p[2];
                let ok_ty = ord_key_type(et)
                    || et == UUIDOID
                    || ((et == TEXTOID || et == VARCHAROID) && det);
                if icol == lead_col || !ok_ty || nv == 0 || nv > point_max_vals {
                    continue;
                }
                if fewest == 0 || (nv as c_int) < fewest {
                    let mut one = [expr];
                    let est = match call_75_list(1, root, path, &mut one, err) {
                        Ok(v) => v,
                        Err(st) => return st,
                    };
                    if card_ndv(est, rel_tuples, SIFT_POINT_SAMPLE as f64)
                        >= SIFT_POINT_SAMPLE as f64 / 4.0
                    {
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
                let est = match call_75_list(1, root, path, &mut exprs, err) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                if card_ndv(est, rel_tuples, SIFT_POINT_SAMPLE as f64)
                    >= SIFT_POINT_SAMPLE as f64 / 4.0
                {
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

        // Scattered IN analysis on lead_col (was C sub 5)
        if nkey > 0 && lead_col >= 0 {
            let kc = match call_75_sub(3, root, path, i64::from(lead_col), 0, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
            let nr = kc.i[2] as usize;
            let rinfos: *mut *mut c_void = kc.p[2].cast();
            let fam = kc.u[1] as u32;
            let mut cs_loaded = false;
            let mut cs_has_range = false;
            let mut cs_min = 0i64;
            let mut cs_max = 0i64;
            let mut mnc: f64 = 0.0;
            let mut arrs: Vec<*mut c_void> = Vec::new();
            for j in 0..nr {
                let ri = *rinfos.add(j);
                let rc = match call_75_sub(4, root, ri, 0, u64::from(fam), err) {
                    Ok(v) => v,
                    Err(st) => {
                        if !rinfos.is_null() {
                            pg_free(rinfos.cast());
                        }
                        return st;
                    }
                };
                let kind = rc.i[1];
                let eq_strat = rc.b[0];
                let is_const = rc.b[1];
                let use_or = rc.b[2];
                let const_nonnull = rc.b[3];
                if kind == 2 && eq_strat {
                    (*sin).has_eq = true;
                } else if kind == 3 && use_or && eq_strat {
                    let nv = if is_const {
                        rc.u[1] as f64
                    } else {
                        rc.i[2] as f64
                    };
                    if nv >= 2.0 {
                        (*sin).has_in = true;
                        if is_const && const_nonnull && nv <= 256.0 && arrs.len() < 8 {
                            if !cs_loaded {
                                let mut vc = F2rCall::new();
                                vc.i[0] = 5;
                                vc.i[1] = 2;
                                vc.p[1] = path;
                                vc.p[2] = irel;
                                let st = vc.r(75, err);
                                if st != SiftStatus::Ok {
                                    if !rinfos.is_null() {
                                        pg_free(rinfos.cast());
                                    }
                                    return st;
                                }
                                cs_loaded = true;
                                cs_has_range = vc.b[0];
                                cs_min = vc.i[2];
                                cs_max = vc.i[3];
                                if cs_has_range {
                                    (*sin).has_range = true;
                                    (*sin).min_i64 = cs_min;
                                    (*sin).max_i64 = cs_max;
                                }
                            }
                            if cs_has_range && cs_max > cs_min {
                                arrs.push(rc.p[2]);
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
                pg_free(rinfos.cast());
            }
            (*sin).max_nonconst_runs = mnc;
            let mut val_off: c_int = 0;
            for arr in arrs {
                let mut ac = F2rCall::new();
                ac.i[0] = 6;
                ac.p[0] = arr;
                ac.p[1] = (&raw mut (*sin).list_vals[val_off as usize]).cast();
                ac.i[1] = i64::from(256 - val_off);
                let st = ac.r(75, err);
                if st != SiftStatus::Ok {
                    return st;
                }
                if ac.b[0] {
                    let nl = (*sin).nlists as usize;
                    (*sin).list_offs[nl] = val_off;
                    (*sin).list_lens[nl] = ac.i[2] as c_int;
                    (*sin).nlists += 1;
                    val_off += ac.i[2] as c_int;
                } else {
                    let nv = f64::from_bits(ac.u[0]);
                    if nv > (*sin).max_nonconst_runs {
                        (*sin).max_nonconst_runs = nv;
                    }
                }
            }
        }
        SiftStatus::Ok
    }
}
