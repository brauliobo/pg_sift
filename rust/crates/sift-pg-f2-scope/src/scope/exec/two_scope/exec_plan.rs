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
use crate::f2::cube::abi::{SiftScopeL2RootC, SiftScopeMetaC};
use crate::f2::scope::exec::run::abi::{CSiftF2ScopeCfg, CSiftScopeStorage, SIFT_SMETA_DUAL_EXCL};
use crate::f2::scope::exec::run::core::{dim_set_init_preds, int_key_of, switch_cx};
use crate::f2::scope::exec::run::pg::{
    PV_TWO_LEVEL, element_leaf_supported, f2s_pg_phase_visit, init_and_eval_expr, list_len,
    list_nth, load_scope_config, pair_layout_supported, pg_mcxt_create, pg_mcxt_delete,
    plan_arm_att_typid, rel_close, rel_open, scope_close, scope_dict_find, scope_l2_find,
    scope_need, scope_open_storage, scope_readiness, scope_view, storage_read_step,
    two_base_type_ex, two_cfg_meta_op, two_const_unpack, two_store_of,
};
use crate::f2::scope::exec::run::time_member::key_months;
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::f2::scope::store::list::meas_exec::CSiftScopeListMeasures;
use crate::shared::{CSiftAggScopeRoute, CSiftAggSpec, SiftMeasMaskC};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::two_scope::{
    COL_CMP_EQ as SIFT_COL_CMP_EQ, COL_CMP_IN as SIFT_COL_CMP_IN, DaySpan, intersect_day_spans,
};
use sift_f2_cube::shape::SIFT_SCOPE_NO_MONTH;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::zero::FromZeros;
unsafe fn eligible_impl(
    inner_spec: *const CSiftAggSpec,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if !two_scope_spec_ok(inner_spec) {
            return Ok(false);
        }
        let s = &*inner_spec;
        let (route, ext) = (&*s.route.cast::<CSiftAggScopeRoute>(), &*s.ext);
        if s.is_table || s.relid == 0 || route.summary_oid == 0 || route.joined || {
            list_len(ext.elem_where.cast())
        } != 1
        {
            return Ok(false);
        }
        let (is_c, c_type, c_val, c_null) = two_const_unpack(route.keys, err)?;
        if is_c {
            let elem = two_base_type_ex(c_type, 1, err)?;
            let base = if elem != 0 { elem } else { c_type };
            if c_null || (base != INT2OID && base != INT4OID && base != INT8OID) {
                return Ok(false);
            }
            let mut dummy = 0i64;
            if elem != 0 && count_single_int_array(c_val, elem, &mut dummy, err)? != 1 {
                return Ok(false);
            }
        }
        for kc in sift_pg_base::guard::opt_slice(s.key, s.nkeys.max(0) as usize) {
            if kc.src == SAGG_SRC_ELEM || (kc.src == SAGG_SRC_DIM && kc.dim == SIFT_AGG_JOINED_DIM)
            {
                return Ok(false);
            }
        }
        let index = rel_open(s.relid, false, true, err)?;
        if index.is_null() {
            return Ok(false);
        }
        let summary = match rel_open(route.summary_oid, false, true, err) {
            Ok(p) => p,
            Err(st) => {
                rel_close(index, false, true);
                return Err(st);
            }
        };
        let res = if !summary.is_null() {
            (|| -> Result<bool, SiftStatus> {
                let store_p = two_store_of(index, err)?;
                if store_p.is_null() {
                    return Ok(false);
                }
                let mut cfg: CSiftF2ScopeCfg = FromZeros::new_zeroed();
                crate::check_status(load_scope_config(
                    crate::scope::leaf::entity_probe::LoadScopeConfigArgs {
                        a0: index.cast(),
                        b0: summary.cast(),
                        c0: store_p,
                        d0: (&raw mut cfg).cast(),
                        i0: route.ord,
                        i1: 0,
                        b_out: ptr::null_mut(),
                        err,
                    },
                ))?;
                let w0 = list_nth(ext.elem_where.cast(), 0);
                let mut ew_ok = false;
                for c in 0..(ext.elem.ncols.max(0) as usize) {
                    if crate::f2::scope::unnest::where_eval::sift_f2_unnest_nn_elem(w0, c as i32) {
                        let lf = ext.elem.col_leaf[c];
                        if lf >= 0 {
                            crate::check_status(element_leaf_supported(
                                crate::scope::leaf::entity_probe::ElementLeafSupportedArgs {
                                    a0: store_p,
                                    b0: ptr::null_mut(),
                                    c0: ptr::null_mut(),
                                    d0: ptr::null_mut(),
                                    i0: lf,
                                    i1: 0,
                                    b_out: &mut ew_ok,
                                    err,
                                },
                            ))?;
                        }
                        break;
                    }
                }
                let mut lp_ok = false;
                crate::check_status(pair_layout_supported(
                    crate::scope::leaf::entity_probe::PairLayoutSupportedArgs {
                        a0: store_p,
                        b0: (&raw mut cfg).cast(),
                        c0: ptr::null_mut(),
                        d0: ptr::null_mut(),
                        i0: 0,
                        i1: 0,
                        b_out: &mut lp_ok,
                        err,
                    },
                ))?;
                Ok(lp_ok
                    && ew_ok
                    && check_inner_joins_common(
                        s,
                        &*store_p.cast(),
                        &cfg,
                        ptr::null_mut(),
                        None,
                        err,
                    )?)
            })()
        } else {
            Ok(false)
        };
        rel_close(summary, false, true);
        rel_close(index, false, true);
        res
    }
}
pub unsafe extern "C" fn sift_agg_two_scope_eligible(inner_spec: *const CSiftAggSpec) -> bool {
    let mut ok = false;
    unsafe {
        pg_global::call(|eb| match eligible_impl(inner_spec, eb) {
            Ok(v) => {
                ok = v;
                SiftStatus::Ok
            }
            Err(st) => st,
        });
    }
    ok
}
struct LevelImplArgs<'a0, 'a1> {
    outer_spec: *const CSiftAggSpec,
    outer_group: *mut c_void,
    ext_p: *const CSiftTwoExtPlan,
    inner_spec: *const CSiftAggSpec,
    inner_ps: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: i32,
    snap: *mut sift_abi::HostSnap,
    star: *mut c_void,
    spine_hash: *mut c_void,
    arm_desc: *mut c_void,
    delta_mode_out: &'a0 mut bool,
    err: &'a1 mut SiftErrBuf,
}
unsafe fn level_impl(
    LevelImplArgs {
        outer_spec,
        outer_group,
        ext_p,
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
        err,
    }: LevelImplArgs<'_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        f2s_pg_phase_visit(PV_TWO_LEVEL);
        *delta_mode_out = false;
        if index.is_null()
            || ext_p.is_null()
            || (*ext_p).magic != SIFT_TWO_EXT_MAGIC
            || (*ext_p).base.inner_elem_dims != 0
            || !two_scope_spec_ok(inner_spec)
            || !crate::host::sift_agg_group_takes_cells(outer_group.cast())
        {
            return Ok(false);
        }
        let store_p = two_store_of(index, err)?;
        if store_p.is_null() {
            return Ok(false);
        }
        let mut ready = 0i64;
        let st = scope_readiness(crate::scope::leaf::entity_probe::ScopeReadinessArgs {
            a0: index.cast(),
            b0: snap.cast(),
            c0: ptr::null_mut(),
            d0: ptr::null_mut(),
            i0: 0,
            i1: 0,
            i_out: &mut ready,
            err,
        });
        if st != SiftStatus::Ok || ready != SIFT_SCOPE_READY as i64 {
            return if st != SiftStatus::Ok {
                Err(st)
            } else {
                Ok(false)
            };
        }
        let inner = &*inner_spec;
        let route = &*inner.route.cast::<CSiftAggScopeRoute>();
        let ord = route.ord;
        let summary = if route.summary_oid != 0 {
            rel_open(route.summary_oid, false, true, err)?
        } else {
            index
        };
        if summary.is_null()
            || (summary == index
                && !crate::f2::scope::store::cfg::maps::sift_f2s_supported(
                    index.cast(),
                    store_p.cast(),
                    ord,
                ))
        {
            if summary != index {
                rel_close(summary, false, false);
            }
            return Ok(false);
        }
        let tcx = pg_mcxt_create(ptr::null_mut(), c"sift two scope".as_ptr(), err)?;
        let old_cx = switch_cx(tcx);
        let mut sc: *mut sift_abi::HostScope = ptr::null_mut();
        let run_res = (|| -> Result<bool, SiftStatus> {
            let mut storage = CSiftScopeStorage {
                base: index.cast(),
                summaries: summary.cast(),
                summary_gen: 0,
                build: ptr::null_mut(),
                publication_cost: 0,
            };
            let mut cfg: CSiftF2ScopeCfg = FromZeros::new_zeroed();
            let mut list_copy: CSiftScopeListMeasures = FromZeros::new_zeroed();
            crate::check_status(storage_read_step(
                summary.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                ptr::null_mut(),
                err,
            ))?;
            let open_meta_res = (|| -> Result<bool, SiftStatus> {
                let mut meta: SiftScopeMetaC = FromZeros::new_zeroed();
                let mut opened = false;
                crate::check_status(storage_read_step(
                    (&raw mut storage).cast(),
                    (&raw mut meta).cast(),
                    ptr::null_mut(),
                    1,
                    ord,
                    &mut opened,
                    err,
                ))?;
                if !opened {
                    return Ok(false);
                }
                let step = (|| -> Result<bool, SiftStatus> {
                    crate::check_status(load_scope_config(
                        crate::scope::leaf::entity_probe::LoadScopeConfigArgs {
                            a0: index.cast(),
                            b0: summary.cast(),
                            c0: store_p,
                            d0: (&raw mut cfg).cast(),
                            i0: ord,
                            i1: 0,
                            b_out: ptr::null_mut(),
                            err,
                        },
                    ))?;
                    if !crate::f2::scope::store::cfg::maps::sift_f2s_maps_of(
                        (&raw mut cfg).cast(),
                        store_p.cast(),
                        (&raw const meta).cast(),
                    ) {
                        return Ok(false);
                    }
                    if !two_cfg_meta_op(
                        (&raw mut cfg).cast(),
                        store_p,
                        (&raw mut meta).cast(),
                        2,
                        err,
                    )? {
                        return Ok(false);
                    }
                    list_copy = *(&raw const meta.list_meas).cast::<CSiftScopeListMeasures>();
                    cfg.list_meas = &raw const list_copy;
                    two_cfg_meta_op(
                        (&raw mut cfg).cast(),
                        store_p,
                        (&raw mut meta).cast(),
                        3,
                        err,
                    )?;
                    storage.summary_gen = meta.hdr.meta_epoch;
                    Ok(true)
                })();
                crate::f2::cube::route_api::object::sift_scope_meta_close(&mut meta);
                step
            })();
            crate::host::sift_horizon_vacuum_read_end(summary);
            if !open_meta_res? {
                return Ok(false);
            }
            let budget = crate::host::sift_mem_raw_bytes(0) / 4;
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
                stage: TwoSpoolBuf::new(budget, tcx.cast()),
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
            let store_ref = &*tp.store;
            if !check_inner_joins_common(inner, store_ref, &cfg_snap, star, Some(&mut tp), err)?
                || !bind_list_and_aggs(&mut tp, err)?
                || !bind_quals_and_dims(&mut tp, heap, keys, nkeys, err)?
            {
                return Ok(false);
            }
            let (outer, ext) = (&*outer_spec, &*ext_p);
            for i in 0..(outer.nkeys.max(0) as usize) {
                let k_oid = (*outer.key.add(i)).typid;
                let Some(kb) = check_key_plan(&mut tp, &ext.keys[i], k_oid, !spine_hash.is_null())
                else {
                    return Ok(false);
                };
                tp.kbind[i] = kb;
            }
            for s in 0..(ext.n_spine_keys.max(0) as usize) {
                let att = i32::from(ext.spine_keys[s].attno);
                let typid = plan_arm_att_typid(arm_desc, att, err)?;
                let Some(kb) = check_key_plan(&mut tp, &ext.spine_keys[s], typid, false) else {
                    return Ok(false);
                };
                tp.skbind[s] = kb;
            }
            let ec_ps = ptr::null_mut::<c_void>();
            let (rk_d, rk_null, rk_typid) = init_and_eval_expr(inner_ps, route.keys, ec_ps, err)?;
            let elem = two_base_type_ex(rk_typid, 1, err)?;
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
                count_single_int_array(rk_d, elem, &mut scope_key, err)?
            };
            if !(0..=1).contains(&n_scope_keys) {
                return Ok(false);
            }
            if n_scope_keys == 0 {
                return Ok(true);
            }
            sc = scope_open_storage(crate::scope::exec::run::pg_ops::ScopeOpenStorageArgs {
                storage: &storage,
                ord: tp.ord,
                snap,
                excl_col: tp.excl_col,
                keys: &scope_key,
                nkeys: 1,
                measures: tp.measures,
                dim_mask: tp.dim_mask,
                need_dist: tp.need_dist_ent,
                need_bins: tp.need_bins,
                err,
            })?;
            if sc.is_null() {
                return Ok(false);
            }
            if !tp.scope_dim.is_null()
                && !scope_members_match(&*tp.scope_dim, sc.cast(), scope_key, err)?
            {
                return Ok(false);
            }
            let mut pe_ok = false;
            crate::check_status(crate::guard::run_ffi(err, || {
                crate::f2::scope::store::over::dv::sift_rs_f2b_prepare_exclusions(
                    sc,
                    crate::f2::scope::store::caches::CSiftScopeSpan {
                        all: true,
                        hi_open: false,
                        pad: [0; 6],
                        lo: 0,
                        hi: 0,
                    },
                    &mut pe_ok,
                )
            }))?;
            if !pe_ok {
                return Ok(false);
            }
            let sv = scope_view(sc);
            for df in &mut tp.dflt {
                let pr = &*tp.preds.add(df.pred_idx);
                if pr.op == SIFT_COL_CMP_IN {
                    df.set = dim_set_init_preds(pr, sc, df.is_str, err)?;
                } else if df.is_str && pr.op == SIFT_COL_CMP_EQ {
                    let pv = &*pr.vals;
                    df.str_code = scope_dict_find(sv.meta, pv.v.s, pv.len, err)?;
                    df.str_missing = df.str_code < 0;
                }
            }
            let meta_flags = (*sv.meta).hdr.flags;
            let q = CSiftScopeQueryNeeds {
                minmax: tp.need_minmax,
                distinct: tp.need_dist_ent,
                dim_bins: tp.dim_mask != 0 && tp.need_bins,
                month: SIFT_SCOPE_NO_MONTH,
                has_need: true,
                need: scope_need(sc),
                unfiltered_excl: tp.excl_col == 0 && (meta_flags & SIFT_SMETA_DUAL_EXCL) != 0,
                ..CSiftScopeQueryNeeds::default()
            };
            *delta_mode_out = crate::f2::scope::store::delta::serve::sift_f2_scope_mode(sc)
                == SIFT_SERVE_DELTA_CUBE;
            let mut rbuf = SiftScopeL2RootC::default();
            let root = scope_l2_find(&*sv.meta, scope_key, &mut rbuf, err)?;
            if tp.has_month_key {
                let mut inex = false;
                tp.months = key_months(sc, root, scope_key, &q, None, &mut inex, err)?;
                let held = tp.months.capacity() * size_of::<i32>();
                #[cfg(feature = "testing")]
                crate::scope::common::note_memory(c"two_scope_months", budget, held);
                if inex || held > budget {
                    return Ok(false);
                }
            }
            tp.scratch = pg_mcxt_create(tcx, c"sift two scope period".as_ptr(), err)?;
            switch_cx(tp.scratch);
            let mut ok = true;
            let col_res = (|| -> Result<bool, SiftStatus> {
                if !tp.rdim.is_null() {
                    let nrng = (*tp.rdim).nrng;
                    for r in 0..nrng {
                        if !ok {
                            break;
                        }
                        let (mut rlo, mut rhi) = (0i64, 0i64);
                        if !crate::host::sift_star_dim_range(tp.rdim, r, &mut rlo, &mut rhi) {
                            continue;
                        }
                        let rspan = DaySpan { lo: rlo, hi: rhi };
                        let Some(isect) = intersect_day_spans(
                            &tp.base_spans,
                            &[rspan],
                            SIFT_PREAGG_VQUAL_MAX_SPANS,
                        ) else {
                            ok = false;
                            break;
                        };
                        if !isect.is_empty() {
                            let prow = *(*tp.rdim).rng_ord.add(r as usize);
                            ok = collect_period(
                                crate::scope::exec::two_scope::exec_collect::CollectPeriodArgs {
                                    tp: &mut tp,
                                    sc,
                                    root,
                                    key: scope_key,
                                    q: &q,
                                    spans: &isect,
                                    period_row: prow,
                                    err,
                                },
                            )?;
                        }
                    }
                } else if !tp.base_spans.is_empty() {
                    let bsp = tp.base_spans.clone();
                    ok = collect_period(
                        crate::scope::exec::two_scope::exec_collect::CollectPeriodArgs {
                            tp: &mut tp,
                            sc,
                            root,
                            key: scope_key,
                            q: &q,
                            spans: &bsp,
                            period_row: 0,
                            err,
                        },
                    )?;
                }
                Ok(ok)
            })();
            switch_cx(tcx);
            pg_mcxt_delete(tp.scratch);
            ok = col_res?;
            if ok && tp.stage.len() > 0 {
                two_scope_emit_groups(&mut tp, sc, outer_group, spine_hash, arm_desc, err)?;
            }
            tp.stage.close();
            Ok(ok)
        })();
        if !sc.is_null() {
            scope_close(sc);
        } else if summary != index {
            rel_close(summary, false, false);
        }
        switch_cx(old_cx.cast());
        pg_mcxt_delete(tcx);
        run_res
    }
}
pub unsafe extern "C" fn sift_agg_two_scope_level(
    outer_spec: *const CSiftAggSpec,
    outer_group: *mut c_void,
    ext: *const CSiftTwoExtPlan,
    inner_spec: *const CSiftAggSpec,
    inner_ps: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
    star: *mut c_void,
    spine_hash: *mut c_void,
    arm_desc: *mut c_void,
    delta_mode_out: *mut bool,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_rs_call(index, |eb| {
            match level_impl(LevelImplArgs {
                outer_spec,
                outer_group,
                ext_p: ext,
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
                delta_mode_out: &mut *(delta_mode_out),
                err: eb,
            }) {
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
