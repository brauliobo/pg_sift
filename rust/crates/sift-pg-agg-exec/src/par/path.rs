use crate::abi::par::{SIFT_PAR_ITEMS_MIN, SIFT_PAR_WORD_AGGS, SIFT_ROWS_MORSELS};
use crate::abi::pg_leaves::{
    agg_exact_float, bms_add_member, c_try, debug_parallel_query, list_concat_copy, list_iter_ptr, list_len,
    node_fields, parallel_setup_cost, parallel_tuple_cost, plan_rte, pull_var_clause, pwt_pg_entry, pwt_statistic,
    sift_agg_elem_ord_slot, sift_card_col, sift_f2_granule_rows, sift_plan_price, sift_pwt_index_att, u64_p,
};
use crate::abi::spec::{CSiftAggSpec, SIFT_AGG_MAX_KEYS, SIFT_STAR_MAX_DIMS};
use crate::abi::win_topn::CSiftAggAggPrice;
use crate::c::sift_host_limit_get;
use crate::consts::{SAGG_C_BOOL, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT};
use crate::host::{
    sift_agg_clause_prune, sift_agg_key_generic, sift_agg_rel_card_view, sift_agg_table_lead, sift_agg_table_prune,
    sift_card_mean, sift_par_pool_threads, sift_rs_par_granule_worker_budget, sift_rs_par_pick_workers,
    sift_rs_par_threads_share, sift_store_ops_for_oid,
};
use crate::par::pin_workers::sift_agg_pin_wanted;
use crate::par::threads_run::sift_agg_par_wanted;
use crate::pg::externs::bms_is_member;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_agg_exec::par::exec::{par_scan_and_serial_ms, par_unnest_threads_ok};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::planner::live;
use sift_pg_sys::pg::{max_parallel_workers_per_gather, parallel_leader_participation};
const DICT_MAX: f64 = 65_536.0;
pub const COLD_GROUPS: f64 = 400_000.0;
#[inline]
pub fn clamp_row_est(nrows: f64) -> f64 {
    if nrows <= 1.0 {
        1.0
    } else if nrows.is_nan() {
        1.0
    } else {
        nrows.round()
    }
}
#[inline]
pub fn is_distinct_kind(kind: u32) -> bool {
    matches!(
        kind,
        sift_abi::agg::SAGG_COUNT_DISTINCT | sift_abi::agg::SAGG_SUM_DISTINCT | sift_abi::agg::SAGG_AVG_DISTINCT
    )
}
#[derive(Debug)]
pub struct CostPick {
    pub serial_total: f64,
    pub once_total: f64,
    pub serial_ms: f64,
    pub scan_ms: f64,
    pub rows: f64,
    pub groups: f64,
    pub pairs: f64,
    pub topk: u32,
    pub values: bool,
    pub nkeys: i32,
}
fn col_ns(sp: &CSiftAggSpec, c: &CSiftAggCol, tns: f64, nns: f64) -> f64 {
    {
        let d = c.derive;
        let t = if d > 0 { sp.derive[(d - 1) as usize].src.typid } else { c.typid };
        sift_agg_exec::par::exec::par_col_ns(
            d > 0,
            c.attno > 0 && crate::common::agg_class_of_oid(t) == SAGG_C_TEXT,
            tns,
            nns,
        )
    }
}
fn spec_hatt(sp: &CSiftAggSpec, attno: i32) -> Result<i16, SiftError> {
    if attno <= 0 {
        return Ok(0);
    }
    {
        if sp.is_table {
            return Ok(attno as i16);
        }
        Ok(unsafe { c_try(|| sift_pwt_index_att(sp.relid, attno))? } as i16)
    }
}
fn is_key_col(sp: &CSiftAggSpec, ha: i16) -> Result<bool, SiftError> {
    if ha <= 0 {
        return Ok(false);
    }

    for k in &*sp.keys {
        if k.derive == 0 && spec_hatt(sp, i32::from(k.attno))? == ha {
            return Ok(true);
        }
    }

    Ok(false)
}
pub unsafe fn read_rows(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRel,
    sp: &CSiftAggSpec,
    sc: *const CSiftAggAggPrice,
    pg_out: &mut f64,
    fb: bool,
) -> Result<f64, SiftError> {
    unsafe {
        let rf = node_fields::relation(live(rel)?);
        let relid = rf[0] as u32;
        let rel_rows = f64::from_bits(rf[5]);
        let rel_tups = f64::from_bits(rf[6]);
        let gran_rows = f64::from(sift_f2_granule_rows());
        let sc_ref = sc.as_ref();
        *pg_out = sc_ref.map_or(gran_rows, |s| s.granule_rows);
        let root = sift_pg_base::pg::borrow::PgRef::from_raw(root);
        let clauses = sift_pg_base::pg::borrow::PgListRef::from_raw(u64_p(rf[7]));
        let mut pr = 1.0f64;
        if sp.is_table {
            let lead = c_try(|| sift_agg_table_lead(sp.relid))?;
            pr = c_try(|| sift_agg_table_prune(root, relid, clauses, lead))?;
        } else if sc_ref.is_none() {
            pr = sift_agg_clause_prune(root, clauses, 0)?;
        }
        Ok(sift_agg_exec::par::exec::par_read_rows(
            sp.is_table,
            sp.tid_range,
            rel_rows,
            rel_tups,
            pr,
            sc_ref.is_some(),
            sc_ref.map_or(0.0, |s| s.answered),
            sc_ref.map_or(0.0, |s| s.budget_rows),
            sc_ref.map_or(0.0, |s| s.rows_in_units),
            fb,
        ))
    }
}
pub unsafe extern "C" fn sift_agg_granule_rows(
    r: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    sp: *const CSiftAggSpec,
    sc: *const CSiftAggAggPrice,
) -> f64 {
    unsafe {
        pwt_pg_entry(|| {
            let mut pg = 0.0;
            read_rows(r, rel.cast(), &*sp, sc, &mut pg, false)
        })
    }
}
pub fn gran_wb(
    r: &mut sift_abi::HostPlannerInfo,
    rel: &mut sift_abi::HostRel,
    sp: &CSiftAggSpec,
    sc: Option<&CSiftAggAggPrice>,
) -> Result<f64, SiftError> {
    let (r, rel): (*mut sift_abi::HostPlannerInfo, *mut sift_abi::HostRel) = (r, rel);
    unsafe {
        let mut pg = 0.0;

        let rows = read_rows(r, rel.cast(), sp, sc.map_or(ptr::null(), ptr::from_ref), &mut pg, true)?;
        let rf = node_fields::relation(live(rel)?);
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
pub fn key_dist(
    r: &mut sift_abi::HostPlannerInfo,
    rel: &mut sift_abi::HostRel,
    sp: &CSiftAggSpec,
    c: &CSiftAggCol,
) -> Result<f64, SiftError> {
    let (r, rel): (*mut sift_abi::HostPlannerInfo, *mut sift_abi::HostRel) = (r, rel);
    unsafe {
        let a = spec_hatt(sp, i32::from(c.attno))?;
        if a <= 0 {
            return Ok(0.0);
        }
        let rf = node_fields::relation(live(rel)?);
        let rte = plan_rte(r.cast::<sift_abi::HostPlannerInfo>().as_ref(), None, rf[0] as u32, 0)?;
        let st = pwt_statistic(rte[0] as u32, i32::from(a))?;
        if st[0] == 0 {
            return Ok(0.0);
        }
        let nd = f64::from_bits(st[1]);
        let rel_tups = f64::from_bits(rf[6]);
        Ok(if nd > 0.0 { nd } else { -nd * rel_tups })
    }
}
pub fn cold_ns(
    r: &mut sift_abi::HostPlannerInfo,
    rel: &mut sift_abi::HostRel,
    sp: &CSiftAggSpec,
) -> Result<f64, SiftError> {
    for k in &*sp.keys {
        let cns = col_ns(sp, k, 1.0, 0.0) - if k.derive > 0 { 40.0 } else { 0.0 };
        if cns > 0.0 {
            let is_small_dict = if k.derive == 0 {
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
    Ok(25.0)
}
pub fn unnest_rows(sp: &CSiftAggSpec, fr: f64) -> f64 {
    unsafe {
        let x = sp.ext.as_ref();
        let has_un = x.is_some_and(|x| x.unnest);
        let semi = x.is_some_and(|x| x.elem.semi);
        let left = x.is_some_and(|x| x.elem.left);
        let v = if has_un && !semi { sift_agg_rel_card_view(sp.relid, sp.is_table) } else { ptr::null() };
        let cs = if let Some(x) = x
            && x.elem.group_leaf >= 0
            && !v.is_null()
        {
            sift_card_col(v.cast(), x.elem.group_leaf as u32)
        } else {
            ptr::null()
        };
        let cs_ref = cs.as_ref();
        sift_agg_exec::par::exec::par_unnest_rows(
            fr,
            has_un,
            semi,
            left,
            cs_ref.is_some(),
            if cs_ref.is_some() { sift_card_mean(&*cs.cast()) } else { 0.0 },
            cs_ref.map_or(0, |c| c.null_rows),
            cs_ref.map_or(0, |c| c.total_rows),
        )
    }
}
pub fn scan_ms_of(sp: &CSiftAggSpec, tups: f64, fr: f64, groups: f64, rscale: f64) -> Result<f64, SiftError> {
    unsafe {
        let sp_r = sp;
        let tk = sift_agg_exec::par::exec::par_text_key_ns(groups);
        let pr = unnest_rows(sp, fr);
        let (mut ns, mut tq, mut ens, mut rr) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        let mut cols: *mut c_void = ptr::null_mut();
        let combined = c_try(|| list_concat_copy(sp_r.indexqual.cast(), sp_r.vqual.cast()))?;
        let vars = c_try(|| pull_var_clause(combined.cast(), 0))?;
        let (_, _, index_var) = crate::host::pg_special_vars();
        for v in list_iter_ptr::<u8>(vars.cast()) {
            let vf = node_fields::var(live(v)?);
            let varno = vf[0] as u32;
            let varattno = vf[1] as i64 as i16;
            let vartype = vf[3] as u32;
            let a = if varno == index_var { spec_hatt(sp_r, i32::from(varattno))? } else { varattno };
            if crate::common::agg_class_of_oid(vartype) == SAGG_C_TEXT
                && !c_try(|| bms_is_member(i32::from(a), cols.cast()))?
            {
                if a > 0 {
                    cols = c_try(|| bms_add_member(cols.cast(), i32::from(a)))?.cast();
                }
                tq += if groups <= DICT_MAX && is_key_col(sp_r, a)? { 5.0 } else { 30.0 };
            }
        }
        for k in &*sp_r.keys {
            ns += col_ns(sp_r, k, tk, 10.0);
            if sift_agg_key_generic(sp, k) {
                ens += 80.0;
            }
        }
        for a in &*sp_r.calls {
            let d = is_distinct_kind(a.kind);
            ns += col_ns(sp_r, &a.arg, if d { 4.0 } else { 80.0 }, if sp_r.keys.count() == 0 { 2.0 } else { 8.0 })
                + if d { if sp_r.keys.count() == 0 { 12.0 } else { 8.0 } } else { 0.0 };
        }
        if let Some(x) = sp_r.ext.as_ref() {
            if x.unnest && !x.elem.semi {
                ens += 80.0;
            }
            ens += f64::from(list_len(x.jexpr.cast::<sift_abi::PgList>().as_ref())) * 60.0;
            for d in 0..(x.ndims as usize) {
                ens += 25.0 + f64::from((x.dim[d].nkeys - 1).max(0)) * 40.0;
            }
            if x.unnest {
                if x.elem.group_leaf < 0 {
                    rr = fr;
                } else {
                    let v = sift_agg_rel_card_view(sp_r.relid, sp_r.is_table)
                        .cast::<crate::abi::win_topn::CSiftCardStatsView>();
                    if let Some(v) = v.as_ref() {
                        let vcols = opt_slice(v.cols, v.ncols as usize);
                        for c in -1..x.elem.ncols {
                            let lf = if c < 0 { x.elem.group_leaf } else { x.elem.col_leaf[c as usize] };
                            if lf >= 0 && (lf as usize) < vcols.len() {
                                rr = rr.max(vcols[lf as usize].unheld_rows as f64);
                            }
                        }
                    }
                    rr = rr.min(fr);
                }
            }
        }
        Ok(par_scan_and_serial_ms(tups, tq, pr, ns, ens, rr, rscale, groups, 0.0).0)
    }
}
pub unsafe extern "C" fn pick_workers_cb(arg: *mut c_void, mg: c_int) -> c_int {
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
fn unnest_threads_ok(sp: &CSiftAggSpec) -> bool {
    unsafe {
        let sp_r = sp;
        let Some(x) = sp_r.ext.as_ref() else {
            return false;
        };
        if (x.ndims as usize) > SIFT_STAR_MAX_DIMS
            || sp_r.keys.len() > SIFT_AGG_MAX_KEYS
            || sp_r.calls.len() > SIFT_PAR_WORD_AGGS
        {
            return false;
        }
        let dis = sp_r.rows
            || sp_r.sets.count() != 0
            || sp_r.nfilters != 0
            || sp_r.lock_k != 0
            || sp_r.affine
            || !sp_r.jsonqual.is_null()
            || !sp_r.vqual.is_null()
            || sp_r.text_indexoid != 0
            || sp_r.topk != 0
            || !sp_r.scope_weights.is_null()
            || sift_agg_elem_ord_slot(&x.elem) >= 0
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
            db[d] = !x.on[d].is_null() || x.dim[d].first_row || x.dim[d].probed || x.dim[d].kx[0] > 0;
        }
        let mut kc = [0u32; SIFT_AGG_MAX_KEYS];
        let mut kb = [false; SIFT_AGG_MAX_KEYS];
        for (i, k) in sp_r.keys.iter().enumerate() {
            let c = crate::common::agg_class_of_oid(k.typid);
            kc[i] = u32::from(matches!(c, SAGG_C_TEXT | SAGG_C_I32 | SAGG_C_I64 | SAGG_C_BOOL));
            kb[i] = sift_agg_key_generic(sp, k) || k.derive > 0;
        }
        let mut ak = [0u32; SIFT_PAR_WORD_AGGS];
        let mut at = [0u32; SIFT_PAR_WORD_AGGS];
        let mut ab = [false; SIFT_PAR_WORD_AGGS];
        for (j, a) in sp_r.calls.iter().enumerate() {
            ak[j] = a.kind;
            at[j] = a.arg.typid;
            ab[j] = a.fclause != 0 || a.nxcols != 0 || (a.kind != sift_abi::agg::SAGG_COUNT_STAR && a.arg.derive > 0);
        }
        let max_keys = sift_host_limit_get(c"par_group_keys".as_ptr(), 4) as i32;
        let (ndims, nkeys, naggs) = (x.ndims as usize, sp_r.keys.len(), sp_r.calls.len());
        par_unnest_threads_ok(
            x.unnest,
            sp_r.is_table,
            sp_r.parts.count(),
            x.elem.group_leaf,
            sift_par_pool_threads(),
            x.elem.r#fn,
            dis,
            sp_r.calls.count(),
            sp_r.keys.count(),
            SIFT_PAR_WORD_AGGS as i32,
            max_keys,
            &dm[..ndims],
            &db[..ndims],
            &kc[..nkeys],
            &kb[..nkeys],
            &ak[..naggs],
            &at[..naggs],
            &ab[..naggs],
            agg_exact_float(),
        )
    }
}
pub fn threads_take(sp: &CSiftAggSpec, rd: f64) -> bool {
    unsafe {
        let sp_r = sp;
        let ops = if sp_r.parts.is_empty() {
            sift_store_ops_for_oid(sp_r.relid, sp_r.is_table).cast::<crate::abi::win_topn::CSiftStoreOps>()
        } else {
            ptr::null()
        };
        let has_morsels =
            ops.as_ref().and_then(|o| o.order.as_ref()).is_some_and(|ord| (ord.rows_serves & SIFT_ROWS_MORSELS) != 0);
        sift_agg_exec::par::exec::par_threads_take(
            sp_r.derived_preagg != 0,
            has_morsels,
            sift_agg_pin_wanted(sp),
            sift_agg_par_wanted(sp),
            unnest_threads_ok(sp),
            rd / f64::from(sift_f2_granule_rows()),
            SIFT_PAR_ITEMS_MIN as f64,
        )
    }
}
pub unsafe fn sift_agg_threads_price(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRel,
    sp: *const CSiftAggSpec,
    sc: *const CSiftAggAggPrice,
    groups: f64,
    once: f64,
    path: *mut sift_pg_base::sys::pg::Path,
) {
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
            let sp = &*sp;
            let gr = read_rows(root, rel.cast(), sp, sc, &mut pg, false)?;
            if !threads_take(sp, gr) {
                return Ok(());
            }
            let rf = node_fields::relation(live(rel)?);
            let rel_rows = f64::from_bits(rf[5]);
            let er = if ans > 0.0 { rel_rows.min(gr) } else { rel_rows };
            let sm = scan_ms_of(sp, gr, er, groups, 1.0 - ans)?;
            let ser = sm
                + if groups >= COLD_GROUPS {
                    unnest_rows(sp, er) * cold_ns(&mut *root, &mut *rel, sp)? / 1e6
                } else {
                    0.0
                };
            let sh = sift_rs_par_threads_share(sm, ser, sift_par_pool_threads());
            let pf = node_fields::path(live(path)?);
            let old_st = f64::from_bits(pf[6]);
            let old_tot = f64::from_bits(pf[7]);
            let o = once.min(old_st);
            let nst = o + (old_st - o) * sh;
            let ntot = o + (old_tot - o) * sh;
            sift_plan_price(path.cast(), nst, ntot);
            Ok(())
        });
    }
}
pub use crate::par::path_add::*;
