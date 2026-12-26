//! Top-level two-level scope eligibility and execution entrypoints
//! (`sift_agg_two_scope_eligible`, `sift_agg_two_scope_level`).

#![allow(missing_debug_implementations)]

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::{INT2OID, INT4OID, INT8OID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::two_scope::{
    COLOP_EQ as SIFT_COLOP_EQ, COLOP_IN as SIFT_COLOP_IN, DaySpan, intersect_day_spans,
};
use sift_f2_cube::shape::SIFT_SCOPE_NO_MONTH;

use crate::f2::cube::abi::{SiftScopeL2RootC, SiftScopeMetaC};
use crate::f2::scope::exec::run::abi::{CSiftF2ScopeCfg, CSiftScopeStorage, SIFT_SMETA_DUAL_EXCL};
use crate::f2::scope::exec::run::core_bridge::{dim_set_init_preds, int_key_of, switch_cx};
use crate::f2::scope::exec::run::pg_leaf::{
    PV_TWO_LEVEL, f2s_pg_phase_visit, f2s_pg_two_op, init_and_eval_expr, list_len, list_nth,
    pg_mcxt_create, pg_mcxt_delete, plan_arm_att_typid, rel_close, rel_open, scope_close,
    scope_dict_find, scope_l2_find, scope_need, scope_open_storage, scope_view, two_base_type_ex,
    two_cfg_meta_op, two_const_unpack, two_store_of,
};
use crate::f2::scope::exec::run::time_member::key_months;
use crate::f2::scope::store::delta_serve::CSiftScopeQueryNeeds;
use crate::f2::scope::store::list_meas_exec::CSiftScopeListMeasures;
use crate::f2::storage::common::pg_rs_call;
use crate::f2::storage::cube::core::SiftMeasMaskC;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_ajsp_ffi::scope_route::CSiftAggScopeRoute;

use super::exec_bind::{
    bind_list_and_aggs, bind_quals_and_dims, check_inner_joins_common, check_key_plan,
    count_single_int_array, scope_members_match, two_scope_spec_ok,
};
pub use super::exec_collect::{
    AggSlotPlan, CSiftTwoAggMap, CSiftTwoCellsPlan, CSiftTwoExtPlan, CSiftTwoKeyPlan, KeySlotBind,
    STWO_KEY_ATTR, STWO_KEY_CONST, STWO_KEY_MONTH, STWO_KEY_RDIM_PAY, STWO_KEY_SPINE, TwoScopePlan,
};
use super::exec_collect::{
    SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_AGG_JOINED_DIM, SIFT_AGG_MAX_KEYS,
    SIFT_PREAGG_VQUAL_MAX_SPANS, SIFT_SCOPE_READY, SIFT_SERVE_DELTA_CUBE, SIFT_STAR_MAX_KEYS,
    SIFT_TWO_CELLS_MAX_AGGS, SIFT_TWO_EXT_MAGIC, collect_period,
};
use super::exec_emit::{TwoSpoolBuf, two_scope_emit_groups};

unsafe fn eligible_impl(
    inner_spec: *const CSiftAggSpec,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if !two_scope_spec_ok(inner_spec) {
        return Ok(false);
    }
    let s = unsafe { &*inner_spec };
    let route = unsafe { &*s.route.cast::<CSiftAggScopeRoute>() };
    let ext = unsafe { &*s.ext };
    if s.is_table
        || s.relid == 0
        || route.summary_oid == 0
        || route.joined
        || unsafe { list_len(ext.elem_where) } != 1
    {
        return Ok(false);
    }
    let (is_c, c_type, c_val, c_null) = unsafe { two_const_unpack(route.keys, err)? };
    if is_c {
        let elem = unsafe { two_base_type_ex(c_type, 1, err)? };
        let base = if elem != 0 { elem } else { c_type };
        if c_null || (base != INT2OID && base != INT4OID && base != INT8OID) {
            return Ok(false);
        }
        let mut dummy = 0i64;
        if elem != 0 && unsafe { count_single_int_array(c_val, elem, &mut dummy, err)? } != 1 {
            return Ok(false);
        }
    }
    for k in 0..(s.nkeys.max(0) as usize) {
        let kc = unsafe { &*s.key.add(k) };
        if kc.src == SAGG_SRC_ELEM || (kc.src == SAGG_SRC_DIM && kc.dim == SIFT_AGG_JOINED_DIM) {
            return Ok(false);
        }
    }
    let index = unsafe { rel_open(s.relid, false, true, err)? };
    if index.is_null() {
        return Ok(false);
    }
    let summary = match unsafe { rel_open(route.summary_oid, false, true, err) } {
        Ok(p) => p,
        Err(st) => {
            unsafe { rel_close(index, false, true) };
            return Err(st);
        }
    };
    let res = if !summary.is_null() {
        (|| -> Result<bool, SiftStatus> {
            let store_p = unsafe { two_store_of(index, err)? };
            if store_p.is_null() {
                return Ok(false);
            }
            let mut cfg: CSiftF2ScopeCfg = unsafe { core::mem::zeroed() };
            let st = unsafe {
                f2s_pg_two_op(
                    2,
                    index,
                    summary,
                    store_p,
                    (&raw mut cfg).cast(),
                    route.ord,
                    0,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            let w0 = unsafe { list_nth(ext.elem_where, 0) };
            let mut ew_ok = false;
            for c in 0..(ext.elem.ncols.max(0) as usize) {
                if unsafe {
                    crate::f2::scope::unnest::where_eval::sift_f2_unnest_nn_elem(w0, c as i32)
                } {
                    let lf = ext.elem.col_leaf[c];
                    if lf >= 0 {
                        let st = unsafe {
                            f2s_pg_two_op(
                                4,
                                store_p,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                lf,
                                0,
                                0,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                &mut ew_ok,
                                err,
                            )
                        };
                        if st != SiftStatus::Ok {
                            return Err(st);
                        }
                    }
                    break;
                }
            }
            let mut lp_ok = false;
            let st = unsafe {
                f2s_pg_two_op(
                    3,
                    store_p,
                    (&raw mut cfg).cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut lp_ok,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            Ok(lp_ok
                && ew_ok
                && unsafe {
                    check_inner_joins_common(s, &*store_p.cast(), &cfg, ptr::null_mut(), None, err)?
                })
        })()
    } else {
        Ok(false)
    };
    unsafe {
        rel_close(summary, false, true);
        rel_close(index, false, true);
    }
    res
}

/// Direct C-ABI export replacing `sift_agg_two_scope_eligible` (`two_scope/pg_bridge.c`).
///
/// # Safety
/// `inner_spec` must be null or a valid `SiftAggSpec *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_two_scope_eligible(inner_spec: *const CSiftAggSpec) -> bool {
    let mut ok = false;
    // SAFETY: `pg_rs_call` catches PG errors and raises after Rust locals drop.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| match eligible_impl(inner_spec, eb) {
            Ok(v) => {
                ok = v;
                SiftStatus::Ok
            }
            Err(st) => st,
        });
    }
    ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn level_impl(
    outer_spec: *const CSiftAggSpec,
    outer_group: *mut c_void,
    ext_p: *const CSiftTwoExtPlan,
    inner_spec: *const CSiftAggSpec,
    inner_ps: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: i32,
    snap: *mut c_void,
    star: *mut c_void,
    spine_hash: *mut c_void,
    arm_desc: *mut c_void,
    delta_mode_out: *mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        f2s_pg_phase_visit(PV_TWO_LEVEL);
        *delta_mode_out = false;
    }
    if index.is_null()
        || ext_p.is_null()
        || unsafe { (*ext_p).magic != SIFT_TWO_EXT_MAGIC || (*ext_p).base.inner_elem_dims != 0 }
        || !two_scope_spec_ok(inner_spec)
        || !unsafe {
            crate::r3_aex_ffi::group_cells::sift_agg_group_takes_cells(outer_group.cast())
        }
    {
        return Ok(false);
    }
    let store_p = unsafe { two_store_of(index, err)? };
    if store_p.is_null() {
        return Ok(false);
    }
    let mut ready = 0i64;
    let st = unsafe {
        f2s_pg_two_op(
            1,
            index,
            snap,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            0,
            0,
            ptr::null_mut(),
            &mut ready,
            ptr::null_mut(),
            err,
        )
    };
    if st != SiftStatus::Ok || ready != SIFT_SCOPE_READY as i64 {
        return if st != SiftStatus::Ok {
            Err(st)
        } else {
            Ok(false)
        };
    }
    let inner = unsafe { &*inner_spec };
    let route = unsafe { &*inner.route.cast::<CSiftAggScopeRoute>() };
    let ord = route.ord;
    let summary = if route.summary_oid != 0 {
        unsafe { rel_open(route.summary_oid, false, true, err)? }
    } else {
        index
    };
    if summary.is_null()
        || (summary == index
            && !unsafe {
                crate::f2::scope::store::cfg_maps::sift_f2s_supported(index, store_p, ord)
            })
    {
        if summary != index {
            unsafe { rel_close(summary, false, false) };
        }
        return Ok(false);
    }

    let tcx = unsafe { pg_mcxt_create(ptr::null_mut(), c"sift two scope".as_ptr(), err)? };
    let old_cx = unsafe { switch_cx(tcx) };
    let mut sc: *mut c_void = ptr::null_mut();

    let run_res = (|| -> Result<bool, SiftStatus> {
        let mut storage = CSiftScopeStorage {
            base: index,
            summaries: summary,
            summary_gen: 0,
            build: ptr::null_mut(),
            publication_cost: 0,
        };
        let mut cfg: CSiftF2ScopeCfg = unsafe { core::mem::zeroed() };
        let mut list_copy: CSiftScopeListMeasures = unsafe { core::mem::zeroed() };

        // Vacuum read begin/end around `sift_scope_storage_open` + cfg/maps/lists/dims.
        let st = unsafe {
            f2s_pg_two_op(
                13,
                summary,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            )
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let open_meta_res = (|| -> Result<bool, SiftStatus> {
            let mut meta: SiftScopeMetaC = unsafe { core::mem::zeroed() };
            let mut opened = false;
            let st = unsafe {
                f2s_pg_two_op(
                    13,
                    (&raw mut storage).cast(),
                    (&raw mut meta).cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    1,
                    ord,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut opened,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            if !opened {
                return Ok(false);
            }
            let step = (|| -> Result<bool, SiftStatus> {
                let st = unsafe {
                    f2s_pg_two_op(
                        2,
                        index,
                        summary,
                        store_p,
                        (&raw mut cfg).cast(),
                        ord,
                        0,
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        err,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(st);
                }
                if !unsafe {
                    crate::f2::scope::store::cfg_maps::sift_f2s_maps_of(
                        (&raw mut cfg).cast(),
                        store_p,
                        (&raw const meta).cast(),
                    )
                } {
                    return Ok(false);
                }
                if !unsafe {
                    two_cfg_meta_op(
                        (&raw mut cfg).cast(),
                        store_p,
                        (&raw mut meta).cast(),
                        2,
                        err,
                    )?
                } {
                    return Ok(false);
                }
                list_copy =
                    unsafe { *(&raw const meta.list_meas).cast::<CSiftScopeListMeasures>() };
                cfg.list_meas = &raw const list_copy;
                unsafe {
                    two_cfg_meta_op(
                        (&raw mut cfg).cast(),
                        store_p,
                        (&raw mut meta).cast(),
                        3,
                        err,
                    )?;
                }
                storage.summary_gen = meta.hdr.meta_epoch;
                Ok(true)
            })();
            unsafe { crate::f2::cube::route_api::object::sift_scope_meta_close(&mut meta) };
            step
        })();
        unsafe { crate::sys::crt::horizon::sift_horizon_vacuum_read_end(summary) };
        if !open_meta_res? {
            return Ok(false);
        }

        let budget = crate::sys::crt::memtrack::sift_mem_raw_bytes(0) / 4;
        let mut tp = TwoScopePlan {
            outer_spec,
            ext: ext_p,
            inner_spec,
            store: store_p.cast(),
            index,
            ord,
            excl_col: 0,
            rdim_idx: -1,
            rdim: ptr::null(),
            scope_dim: ptr::null(),
            lm: ptr::null(),
            list_copy,
            cfg,
            measures: SiftMeasMaskC::default(),
            list_need_mask: 0,
            dim_mask: 0,
            used_enum_mask: 0,
            need_bins: false,
            need_minmax: false,
            need_dist_ent: false,
            has_month_key: false,
            months: Vec::new(),
            scratch: ptr::null_mut(),
            stage: TwoSpoolBuf::new(budget),
            val_ecol: -1,
            preds: ptr::null(),
            npred: 0,
            dflt: Vec::new(),
            base_spans: Vec::new(),
            kbind: [KeySlotBind {
                dim: -1,
                is_str: false,
            }; SIFT_AGG_MAX_KEYS],
            skbind: [KeySlotBind {
                dim: -1,
                is_str: false,
            }; SIFT_STAR_MAX_KEYS],
            aplan: [AggSlotPlan::default(); SIFT_TWO_CELLS_MAX_AGGS],
        };
        tp.cfg.list_meas = &raw const tp.list_copy;

        let cfg_snap = tp.cfg;
        let store_ref = unsafe { &*tp.store };
        if !unsafe {
            check_inner_joins_common(inner, store_ref, &cfg_snap, star, Some(&mut tp), err)?
        } || !unsafe { bind_list_and_aggs(&mut tp, err)? }
            || !unsafe { bind_quals_and_dims(&mut tp, heap, keys, nkeys, err)? }
        {
            return Ok(false);
        }
        let outer = unsafe { &*outer_spec };
        let ext = unsafe { &*ext_p };
        for i in 0..(outer.nkeys.max(0) as usize) {
            let k_oid = unsafe { (*outer.key.add(i)).typid };
            let Some(kb) =
                (unsafe { check_key_plan(&mut tp, &ext.keys[i], k_oid, !spine_hash.is_null()) })
            else {
                return Ok(false);
            };
            tp.kbind[i] = kb;
        }
        for s in 0..(ext.n_spine_keys.max(0) as usize) {
            let att = i32::from(ext.spine_keys[s].attno);
            let typid = unsafe { plan_arm_att_typid(arm_desc, att, err)? };
            let Some(kb) = (unsafe { check_key_plan(&mut tp, &ext.spine_keys[s], typid, false) })
            else {
                return Ok(false);
            };
            tp.skbind[s] = kb;
        }
        let ec_ps = ptr::null_mut::<c_void>();
        let (rk_d, rk_null, rk_typid) =
            unsafe { init_and_eval_expr(inner_ps, route.keys, ec_ps, err)? };
        let elem = unsafe { two_base_type_ex(rk_typid, 1, err)? };
        let base = if elem != 0 { elem } else { rk_typid };
        if base != INT2OID && base != INT4OID && base != INT8OID {
            return Ok(false);
        }
        let mut scope_key = 0i64;
        let n_scope_keys = if rk_null {
            0
        } else if elem == 0 {
            scope_key = int_key_of(rk_typid, rk_d);
            1
        } else {
            unsafe { count_single_int_array(rk_d, elem, &mut scope_key, err)? }
        };
        if !(0..=1).contains(&n_scope_keys) {
            return Ok(false);
        }
        if n_scope_keys == 0 {
            return Ok(true);
        }
        sc = unsafe {
            scope_open_storage(
                &storage,
                tp.ord,
                snap,
                tp.excl_col,
                &scope_key,
                1,
                tp.measures,
                tp.dim_mask,
                tp.need_dist_ent,
                tp.need_bins,
                err,
            )?
        };
        if sc.is_null() {
            return Ok(false);
        }
        if !tp.scope_dim.is_null()
            && !unsafe { scope_members_match(&*tp.scope_dim, sc, scope_key, err)? }
        {
            return Ok(false);
        }
        let mut pe_ok = false;
        let st = unsafe {
            crate::f2::scope::store::over_dv::sift_rs_f2b_prepare_exclusions(
                sc,
                crate::f2::scope::store::caches::CSiftScopeSpan {
                    all: true,
                    hi_open: false,
                    pad: [0; 6],
                    lo: 0,
                    hi: 0,
                },
                &mut pe_ok,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if !pe_ok {
            return Ok(false);
        }
        let sv = unsafe { scope_view(sc) };
        for df in &mut tp.dflt {
            let pr = unsafe { &*tp.preds.add(df.pred_idx) };
            if pr.op == SIFT_COLOP_IN {
                df.set = unsafe { dim_set_init_preds(pr, sc, df.is_str, err)? };
            } else if df.is_str && pr.op == SIFT_COLOP_EQ {
                let pv = unsafe { &*pr.vals };
                df.str_code = unsafe { scope_dict_find(sv.meta, pv.v.s.cast(), pv.len, err)? };
                df.str_missing = df.str_code < 0;
            }
        }
        let meta_flags = unsafe { (*sv.meta).hdr.flags };
        let q = CSiftScopeQueryNeeds {
            minmax: tp.need_minmax,
            distinct: tp.need_dist_ent,
            dim_bins: tp.dim_mask != 0 && tp.need_bins,
            month: SIFT_SCOPE_NO_MONTH,
            has_need: true,
            need: unsafe { scope_need(sc) },
            unfiltered_excl: tp.excl_col == 0 && (meta_flags & SIFT_SMETA_DUAL_EXCL) != 0,
            ..CSiftScopeQueryNeeds::default()
        };
        unsafe {
            *delta_mode_out = crate::f2::scope::store::delta_serve::sift_f2_scope_mode(sc)
                == SIFT_SERVE_DELTA_CUBE;
        }
        let mut rbuf: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
        let root = unsafe { scope_l2_find(sv.meta, scope_key, &mut rbuf, err)? };
        if tp.has_month_key {
            let mut inex = false;
            tp.months = unsafe { key_months(sc, root, scope_key, &q, None, &mut inex, err)? };
            let m_budget = crate::sys::crt::memtrack::sift_mem_raw_bytes(0) / 4;
            if inex || tp.months.len() * size_of::<i32>() > m_budget {
                return Ok(false);
            }
        }
        tp.scratch = unsafe { pg_mcxt_create(tcx, c"sift two scope period".as_ptr(), err)? };
        unsafe { switch_cx(tp.scratch) };
        let mut ok = true;
        let col_res = (|| -> Result<bool, SiftStatus> {
            if !tp.rdim.is_null() {
                let nrng = unsafe { (*tp.rdim).nrng };
                for r in 0..nrng {
                    if !ok {
                        break;
                    }
                    let (mut rlo, mut rhi) = (0i64, 0i64);
                    if !unsafe {
                        crate::agg_core::plan::star_push::sift_star_dim_range(
                            tp.rdim.cast(),
                            r,
                            &mut rlo,
                            &mut rhi,
                        )
                    } {
                        continue;
                    }
                    let rspan = DaySpan { lo: rlo, hi: rhi };
                    let Some(isect) =
                        intersect_day_spans(&tp.base_spans, &[rspan], SIFT_PREAGG_VQUAL_MAX_SPANS)
                    else {
                        ok = false;
                        break;
                    };
                    if !isect.is_empty() {
                        let prow = unsafe { *(*tp.rdim).rng_ord.add(r as usize) };
                        ok = unsafe {
                            collect_period(&mut tp, sc, root, scope_key, &q, &isect, prow, err)?
                        };
                    }
                }
            } else if !tp.base_spans.is_empty() {
                let bsp = tp.base_spans.clone();
                ok = unsafe { collect_period(&mut tp, sc, root, scope_key, &q, &bsp, 0, err)? };
            }
            Ok(ok)
        })();
        unsafe {
            switch_cx(tcx);
            pg_mcxt_delete(tp.scratch);
        }
        ok = col_res?;
        if ok && tp.stage.len() > 0 {
            unsafe { two_scope_emit_groups(&mut tp, sc, outer_group, spine_hash, arm_desc, err)? };
        }
        unsafe { tp.stage.close() };
        Ok(ok)
    })();

    if !sc.is_null() {
        unsafe { scope_close(sc) };
    } else if summary != index {
        unsafe { rel_close(summary, false, false) };
    }
    unsafe {
        switch_cx(old_cx);
        pg_mcxt_delete(tcx);
    }
    run_res
}

/// Direct C-ABI export replacing `sift_agg_two_scope_level` (`two_scope/pg_bridge.c`).
///
/// # Safety
/// All pointers must satisfy the `two_scope.h` C contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_two_scope_level(
    outer_spec: *const CSiftAggSpec,
    outer_group: *mut c_void,
    ext: *const CSiftTwoExtPlan,
    inner_spec: *const CSiftAggSpec,
    inner_ps: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut c_void,
    star: *mut c_void,
    spine_hash: *mut c_void,
    arm_desc: *mut c_void,
    delta_mode_out: *mut bool,
) -> bool {
    let mut ok = false;
    // SAFETY: `pg_rs_call` catches PG errors and raises after Rust locals drop.
    unsafe {
        pg_rs_call(index, |eb| {
            match level_impl(
                outer_spec,
                outer_group,
                ext,
                inner_spec,
                inner_ps,
                heap,
                index,
                keys,
                nkeys,
                snap,
                star,
                spine_hash,
                arm_desc,
                delta_mode_out,
                eb,
            ) {
                Ok(v) => {
                    ok = v;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
    }
    ok
}
