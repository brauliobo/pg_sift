//! Parallel planner path construction & thread-pool pricing
//! (replaces `src/host_pg/agg_exec_par_path.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::agg::exec::abi::spec::{CSiftAggSpec, SIFT_AGG_MAX_KEYS, SIFT_STAR_MAX_DIMS};
use crate::agg::exec::consts::{SAGG_C_BOOL, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT};
use crate::agg::exec::par::exec_bridges::{
    sift_rs_par_col_ns, sift_rs_par_read_rows, sift_rs_par_scan_ms, sift_rs_par_text_key_ns,
    sift_rs_par_threads_take, sift_rs_par_unnest_rows, sift_rs_par_unnest_threads_ok,
};
use crate::agg::exec::par::pin_workers::sift_agg_pin_wanted;
use crate::agg::exec::vexpr::expr_str::CSiftAggCol;
use crate::agg_plan_ffi::cost::sift_card_mean;
use crate::c_host::sift_host_limit_get;
use crate::r3_apv_ffi::par_path_cost::{
    sift_rs_par_granule_worker_budget, sift_rs_par_pick_workers, sift_rs_par_threads_share,
};
use crate::r3_csys_ffi::par_pool::sift_par_pool_threads;

use crate::agg::exec::abi::{
    par::{SIFT_PAR_ITEMS_MIN, SIFT_PAR_WORD_AGGS, SIFT_ROWS_MORSELS},
    win_topn::CSiftAggAggPrice,
};
use crate::agg::exec::par::threads_run::sift_agg_par_wanted;
use crate::{
    agg::{
        exec::abi::pg_leaves::{
            agg_exact_float, bms_add_member, c_try, debug_parallel_query, list_concat_copy,
            list_len, list_nth_ptr, node_fields, p_u64, parallel_setup_cost, parallel_tuple_cost,
            pg_op, plan_op, pull_var_clause, pwt_pg_entry, sift_agg_elem_ord_slot, sift_card_col,
            sift_f2_granule_rows, u64_p,
        },
        plan::pb::exports::part2::{sift_agg_clause_prune, sift_agg_table_prune},
    },
    ile::{keys_src::sift_agg_table_lead, util::sift_agg_rel_card_view},
    pg::externs::{bms_is_member, max_parallel_workers_per_gather, parallel_leader_participation},
    r3_apv_ffi::core_a::datum::sift_agg_key_generic,
    sys::crt::host::store_host::sift_store_ops_for_oid,
};

const DICT_MAX: f64 = 65_536.0;
pub(crate) const COLD_GROUPS: f64 = 400_000.0;

#[inline]
pub(crate) fn clamp_row_est(nrows: f64) -> f64 {
    if nrows <= 1.0 {
        1.0
    } else if nrows.is_nan() {
        1.0
    } else {
        nrows.round()
    }
}

#[inline]
pub(crate) fn is_distinct_kind(kind: u32) -> bool {
    matches!(
        kind,
        sift_abi::agg::SAGG_COUNT_DISTINCT
            | sift_abi::agg::SAGG_SUM_DISTINCT
            | sift_abi::agg::SAGG_AVG_DISTINCT
    )
}

#[inline]
pub(crate) fn star_preserves_dim(mode: u32) -> bool {
    matches!(mode, 6 | 7 | 10 | 11)
}

pub(crate) struct CostPick {
    pub(crate) serial_total: f64,
    pub(crate) once_total: f64,
    pub(crate) serial_ms: f64,
    pub(crate) scan_ms: f64,
    pub(crate) rows: f64,
    pub(crate) groups: f64,
    pub(crate) pairs: f64,
    pub(crate) topk: u32,
    pub(crate) values: bool,
    pub(crate) nkeys: i32,
}

unsafe fn col_ns(sp: *const CSiftAggSpec, c: *const CSiftAggCol, tns: f64, nns: f64) -> f64 {
    // SAFETY: `sp` and `c` are valid.
    unsafe {
        let d = (*c).derive;
        let t = if d > 0 {
            (*sp).derive[(d - 1) as usize].src.typid
        } else {
            (*c).typid
        };
        sift_rs_par_col_ns(
            d > 0,
            (*c).attno > 0 && crate::agg::exec::common::agg_class_of_oid(t) == SAGG_C_TEXT,
            tns,
            nns,
        )
    }
}

unsafe fn spec_hatt(sp: *const CSiftAggSpec, attno: i32) -> Result<i16, SiftError> {
    if attno <= 0 {
        return Ok(0);
    }
    // SAFETY: `sp` is valid.
    unsafe {
        if (*sp).is_table {
            return Ok(attno as i16);
        }
        let r = pg_op(8, &[1, u64::from((*sp).relid), attno as u64])?;
        Ok(r[0] as i64 as i16)
    }
}

unsafe fn is_key_col(sp: *const CSiftAggSpec, ha: i16) -> Result<bool, SiftError> {
    if ha <= 0 {
        return Ok(false);
    }
    // SAFETY: `sp` is valid.
    unsafe {
        for i in 0..((*sp).nkeys as usize) {
            let k = &*(*sp).key.add(i);
            if k.derive == 0 && spec_hatt(sp, i32::from(k.attno))? == ha {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(crate) unsafe fn read_rows(
    root: *mut c_void,
    rel: *mut c_void,
    sp: *const CSiftAggSpec,
    sc: *const CSiftAggAggPrice,
    pg_out: &mut f64,
    fb: bool,
) -> Result<f64, SiftError> {
    // SAFETY: reads `rel` fields and calls prune helpers under `c_try`.
    unsafe {
        let rf = node_fields(17, rel)?;
        let relid = rf[0] as u32;
        let rel_rows = f64::from_bits(rf[5]);
        let rel_tups = f64::from_bits(rf[6]);
        let bri: *mut c_void = u64_p(rf[7]);
        let gran_rows = f64::from(sift_f2_granule_rows());
        *pg_out = if !sc.is_null() {
            (*sc).granule_rows
        } else {
            gran_rows
        };
        let mut pr = 1.0f64;
        if (*sp).is_table {
            let lead = c_try(|| sift_agg_table_lead((*sp).relid))?;
            pr = c_try(|| sift_agg_table_prune(root, relid, bri, lead))?;
        } else if sc.is_null() {
            pr = c_try(|| sift_agg_clause_prune(root, bri, 0))?;
        }
        Ok(sift_rs_par_read_rows(
            (*sp).is_table,
            (*sp).tid_range,
            rel_rows,
            rel_tups,
            pr,
            !sc.is_null(),
            if !sc.is_null() { (*sc).answered } else { 0.0 },
            if !sc.is_null() {
                (*sc).budget_rows
            } else {
                0.0
            },
            if !sc.is_null() {
                (*sc).rows_in_units
            } else {
                0.0
            },
            fb,
        ))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_granule_rows(
    r: *mut c_void,
    rel: *mut c_void,
    sp: *const CSiftAggSpec,
    sc: *const CSiftAggAggPrice,
) -> f64 {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let mut pg = 0.0;
            read_rows(r, rel, sp, sc, &mut pg, false)
        })
    }
}

pub(crate) unsafe fn gran_wb(
    r: *mut c_void,
    rel: *mut c_void,
    sp: *const CSiftAggSpec,
    sc: *const CSiftAggAggPrice,
) -> Result<f64, SiftError> {
    let mut pg = 0.0;
    // SAFETY: reads `rel` fields and computes worker budget.
    unsafe {
        let rows = read_rows(r, rel, sp, sc, &mut pg, true)?;
        let rf = node_fields(17, rel)?;
        let rel_pw = rf[4] as i64 as i32;
        let rel_tups = f64::from_bits(rf[6]);
        Ok(sift_rs_par_granule_worker_budget(
            rel_pw,
            rows,
            pg,
            f64::from(sift_f2_granule_rows()),
            rel_tups,
            parallel_setup_cost,
            parallel_leader_participation,
        ))
    }
}

pub(crate) unsafe fn key_dist(
    r: *mut c_void,
    rel: *mut c_void,
    sp: *const CSiftAggSpec,
    c: *const CSiftAggCol,
) -> Result<f64, SiftError> {
    // SAFETY: looks up `pg_statistic.stadistinct` via `pg_op(8, ...)`.
    unsafe {
        let a = spec_hatt(sp, i32::from((*c).attno))?;
        if a <= 0 {
            return Ok(0.0);
        }
        let rf = node_fields(17, rel)?;
        let rte = plan_op(2, &[p_u64(r), 0, rf[0], 0])?;
        let st = pg_op(8, &[0, rte[0], i64::from(a) as u64])?;
        if st[0] == 0 {
            return Ok(0.0);
        }
        let nd = f64::from_bits(st[1]);
        let rel_tups = f64::from_bits(rf[6]);
        Ok(if nd > 0.0 { nd } else { -nd * rel_tups })
    }
}

pub(crate) unsafe fn cold_ns(
    r: *mut c_void,
    rel: *mut c_void,
    sp: *const CSiftAggSpec,
) -> Result<f64, SiftError> {
    // SAFETY: inspects key columns for non-dictionary text cost.
    unsafe {
        for i in 0..((*sp).nkeys as usize) {
            let k = (*sp).key.add(i);
            let cns = col_ns(sp, k, 1.0, 0.0) - if (*k).derive > 0 { 40.0 } else { 0.0 };
            if cns > 0.0 {
                let is_small_dict = if (*k).derive == 0 {
                    let nd = key_dist(r, rel, sp, k)?;
                    nd > 0.0 && nd <= DICT_MAX
                } else {
                    false
                };
                if !is_small_dict {
                    return Ok(150.0);
                }
            }
        }
    }
    Ok(25.0)
}

pub(crate) unsafe fn unnest_rows(sp: *const CSiftAggSpec, fr: f64) -> f64 {
    // SAFETY: reads cardinality stats for unnest expansion estimate.
    unsafe {
        let x = (*sp).ext;
        let has_un = !x.is_null() && (*x).unnest;
        let semi = !x.is_null() && (*x).elem.semi;
        let left = !x.is_null() && (*x).elem.left;
        let v = if has_un && !semi {
            sift_agg_rel_card_view((*sp).relid, (*sp).is_table)
        } else {
            ptr::null()
        };
        let cs = if !x.is_null() && (*x).elem.group_leaf >= 0 && !v.is_null() {
            sift_card_col(v.cast(), (*x).elem.group_leaf as u32)
        } else {
            ptr::null()
        };
        sift_rs_par_unnest_rows(
            fr,
            has_un,
            semi,
            left,
            !cs.is_null(),
            if !cs.is_null() {
                sift_card_mean(cs.cast())
            } else {
                0.0
            },
            if !cs.is_null() { (*cs).null_rows } else { 0 },
            if !cs.is_null() { (*cs).total_rows } else { 0 },
        )
    }
}

pub(crate) unsafe fn scan_ms_of(
    sp: *const CSiftAggSpec,
    tups: f64,
    fr: f64,
    groups: f64,
    rscale: f64,
) -> Result<f64, SiftError> {
    // SAFETY: estimates serial scan milliseconds from spec quals, keys, aggs, and ext.
    unsafe {
        let tk = sift_rs_par_text_key_ns(groups);
        let pr = unnest_rows(sp, fr);
        let mut ns = 0.0f64;
        let mut tq = 0.0f64;
        let mut ens = 0.0f64;
        let mut rr = 0.0f64;
        let mut cols: *mut c_void = ptr::null_mut();
        let combined = c_try(|| list_concat_copy((*sp).indexqual, (*sp).vqual))?;
        let vars = c_try(|| pull_var_clause(combined, 0))?;
        let nv = list_len(vars);
        let (_, _, index_var) = crate::pg::pg_special_vars();
        for i in 0..nv {
            let v = list_nth_ptr(vars, i);
            let vf = node_fields(0, v)?;
            let varno = vf[0] as u32;
            let varattno = vf[1] as i64 as i16;
            let vartype = vf[3] as u32;
            let a = if varno == index_var {
                spec_hatt(sp, i32::from(varattno))?
            } else {
                varattno
            };
            if crate::agg::exec::common::agg_class_of_oid(vartype) == SAGG_C_TEXT
                && !c_try(|| bms_is_member(i32::from(a), cols))?
            {
                if a > 0 {
                    cols = c_try(|| bms_add_member(cols, i32::from(a)))?;
                }
                tq += if groups <= DICT_MAX && is_key_col(sp, a)? {
                    5.0
                } else {
                    30.0
                };
            }
        }
        for i in 0..((*sp).nkeys as usize) {
            let k = (*sp).key.add(i);
            ns += col_ns(sp, k, tk, 10.0);
            if sift_agg_key_generic(sp, k) {
                ens += 80.0;
            }
        }
        for j in 0..((*sp).naggs as usize) {
            let a = &*(*sp).agg.add(j);
            let d = is_distinct_kind(a.kind);
            ns += col_ns(
                sp,
                &raw const a.arg,
                if d { 4.0 } else { 80.0 },
                if (*sp).nkeys == 0 { 2.0 } else { 8.0 },
            ) + if d {
                if (*sp).nkeys == 0 { 12.0 } else { 8.0 }
            } else {
                0.0
            };
        }
        if !(*sp).ext.is_null() {
            let x = &*(*sp).ext;
            if x.unnest && !x.elem.semi {
                ens += 80.0;
            }
            ens += f64::from(list_len(x.jexpr)) * 60.0;
            for d in 0..(x.ndims as usize) {
                ens += 25.0 + f64::from((x.dim[d].nkeys - 1).max(0)) * 40.0;
            }
            if x.unnest {
                if x.elem.group_leaf < 0 {
                    rr = fr;
                } else {
                    let v = sift_agg_rel_card_view((*sp).relid, (*sp).is_table)
                        .cast::<crate::agg::exec::abi::win_topn::CSiftCardStatsView>();
                    if !v.is_null() {
                        for c in -1..x.elem.ncols {
                            let lf = if c < 0 {
                                x.elem.group_leaf
                            } else {
                                x.elem.col_leaf[c as usize]
                            };
                            if lf >= 0 && (lf as u32) < (*v).ncols {
                                rr = rr.max((*(*v).cols.add(lf as usize)).unheld_rows as f64);
                            }
                        }
                    }
                    rr = rr.min(fr);
                }
            }
        }
        Ok(sift_rs_par_scan_ms(
            tups,
            tq,
            pr,
            ns,
            ens,
            rr,
            rscale,
            groups,
            0.0,
            ptr::null_mut(),
        ))
    }
}

pub(crate) unsafe extern "C" fn pick_workers_cb(arg: *mut c_void, mg: c_int) -> c_int {
    // SAFETY: `arg` points to stack `CostPick`.
    unsafe {
        let c = &*arg.cast::<CostPick>();
        sift_rs_par_pick_workers(
            c.serial_ms,
            c.scan_ms,
            c.rows,
            c.groups,
            c.pairs,
            c.nkeys,
            c.values,
            mg,
            parallel_setup_cost,
            parallel_tuple_cost,
        )
    }
}

unsafe fn unnest_threads_ok(sp: *const CSiftAggSpec) -> bool {
    // SAFETY: inspects `sp` and `sp->ext` arrays.
    unsafe {
        let x_ptr = (*sp).ext;
        if x_ptr.is_null() {
            return false;
        }
        let x = &*x_ptr;
        if (x.ndims as usize) > SIFT_STAR_MAX_DIMS
            || ((*sp).nkeys as usize) > SIFT_AGG_MAX_KEYS
            || ((*sp).naggs as usize) > SIFT_PAR_WORD_AGGS
        {
            return false;
        }
        let dis = (*sp).rows
            || (*sp).nsets != 0
            || (*sp).nfilters != 0
            || (*sp).lock_k != 0
            || (*sp).affine
            || !(*sp).jsonqual.is_null()
            || !(*sp).vqual.is_null()
            || (*sp).text_indexoid != 0
            || (*sp).topk != 0
            || !(*sp).scope_weights.is_null()
            || sift_agg_elem_ord_slot((&raw const x.elem).cast()) >= 0
            || x.ntests > 0
            || x.elem.semi
            || !x.elem_where.is_null()
            || x.series.lo > 0
            || !x.resid.is_null()
            || !x.jexpr.is_null();
        let mut dm = [0u32; SIFT_STAR_MAX_DIMS];
        let mut db = [false; SIFT_STAR_MAX_DIMS];
        for d in 0..(x.ndims as usize) {
            dm[d] = x.dim[d].mode;
            db[d] =
                !x.on[d].is_null() || x.dim[d].first_row || x.dim[d].probed || x.dim[d].kx[0] > 0;
        }
        let mut kc = [0u32; SIFT_AGG_MAX_KEYS];
        let mut kb = [false; SIFT_AGG_MAX_KEYS];
        for i in 0..((*sp).nkeys as usize) {
            let k = &*(*sp).key.add(i);
            let c = crate::agg::exec::common::agg_class_of_oid(k.typid);
            kc[i] = u32::from(matches!(
                c,
                SAGG_C_TEXT | SAGG_C_I32 | SAGG_C_I64 | SAGG_C_BOOL
            ));
            kb[i] = sift_agg_key_generic(sp, k) || k.derive > 0;
        }
        let mut ak = [0u32; SIFT_PAR_WORD_AGGS];
        let mut at = [0u32; SIFT_PAR_WORD_AGGS];
        let mut ab = [false; SIFT_PAR_WORD_AGGS];
        for j in 0..((*sp).naggs as usize) {
            let a = &*(*sp).agg.add(j);
            ak[j] = a.kind;
            at[j] = a.arg.typid;
            ab[j] = a.fclause != 0
                || a.nxcols != 0
                || (a.kind != sift_abi::agg::SAGG_COUNT_STAR && a.arg.derive > 0);
        }
        let max_keys = sift_host_limit_get(c"par_group_keys".as_ptr(), 4) as i32;
        sift_rs_par_unnest_threads_ok(
            x.unnest,
            (*sp).is_table,
            (*sp).nparts,
            x.elem.group_leaf,
            sift_par_pool_threads(),
            x.elem.r#fn,
            dis,
            (*sp).naggs,
            (*sp).nkeys,
            SIFT_PAR_WORD_AGGS as i32,
            max_keys,
            x.ndims,
            dm.as_ptr(),
            db.as_ptr(),
            kc.as_ptr(),
            kb.as_ptr(),
            ak.as_ptr(),
            at.as_ptr(),
            ab.as_ptr(),
            agg_exact_float(),
        )
    }
}

pub(crate) unsafe fn threads_take(sp: *const CSiftAggSpec, rd: f64) -> bool {
    // SAFETY: checks whether backend compute threads should execute `sp`.
    unsafe {
        let ops = if (*sp).nparts == 0 {
            sift_store_ops_for_oid((*sp).relid, (*sp).is_table)
                .cast::<crate::agg::exec::abi::win_topn::CSiftStoreOps>()
        } else {
            ptr::null()
        };
        let has_morsels = !ops.is_null()
            && !(*ops).order.is_null()
            && ((*(*ops).order).rows_serves & SIFT_ROWS_MORSELS) != 0;
        sift_rs_par_threads_take(
            (*sp).derived_preagg != 0,
            has_morsels,
            sift_agg_pin_wanted(sp),
            sift_agg_par_wanted(sp),
            unnest_threads_ok(sp),
            rd / f64::from(sift_f2_granule_rows()),
            SIFT_PAR_ITEMS_MIN as f64,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_threads_price(
    root: *mut c_void,
    rel: *mut c_void,
    sp: *const CSiftAggSpec,
    sc: *const CSiftAggAggPrice,
    groups: f64,
    once: f64,
    path: *mut c_void,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            if sift_par_pool_threads() <= 1
                || (parallel_setup_cost == 0.0 && max_parallel_workers_per_gather > 0)
                || debug_parallel_query != 0
            {
                return Ok(());
            }
            let mut pg = 0.0;
            let ans = if !sc.is_null() { (*sc).answered } else { 0.0 };
            let gr = read_rows(root, rel, sp, sc, &mut pg, false)?;
            if !threads_take(sp, gr) {
                return Ok(());
            }
            let rf = node_fields(17, rel)?;
            let rel_rows = f64::from_bits(rf[5]);
            let er = if ans > 0.0 {
                rel_rows.min(gr)
            } else {
                rel_rows
            };
            let sm = scan_ms_of(sp, gr, er, groups, 1.0 - ans)?;
            let ser = sm
                + if groups >= COLD_GROUPS {
                    unnest_rows(sp, er) * cold_ns(root, rel, sp)? / 1e6
                } else {
                    0.0
                };
            let sh = sift_rs_par_threads_share(sm, ser, sift_par_pool_threads());
            let pf = node_fields(15, path)?;
            let old_st = f64::from_bits(pf[6]);
            let old_tot = f64::from_bits(pf[7]);
            let o = once.min(old_st);
            let nst = o + (old_st - o) * sh;
            let ntot = o + (old_tot - o) * sh;
            let _ = plan_op(5, &[0, p_u64(path), nst.to_bits(), ntot.to_bits()])?;
            Ok(())
        });
    }
}

pub(crate) use crate::agg::exec::par::path_add::*;
