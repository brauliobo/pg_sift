use core::ffi::c_void;
use core::ptr;
use sift_pg_base::pg_try_status_fns;

unsafe extern "C" {
    fn sift_f2_unnest_open(
        u: *mut sift_abi::handles::UnRun,
        sp: *mut sift_abi::handles::SiftAggSpec,
        g: *mut sift_abi::handles::SiftAggGroup,
        h: *mut sift_abi::HostRel,
        i: *mut sift_abi::HostRel,
        k: *mut sift_pg_sys::pg::ScanKeyData,
        nk: core::ffi::c_int,
        sn: *mut sift_abi::HostSnap,
        st: *mut sift_abi::handles::SiftAggScanStats,
        star: *mut sift_abi::handles::SiftAggStarRun,
    );
    fn sift_f2_unnest_batch(u: *mut sift_abi::handles::UnRun, b: *mut sift_abi::handles::SiftF2ExtBatch);
}

#[repr(C)]
struct CAggFuseOps {
    arm_mask: unsafe extern "C" fn(*mut u8, core::ffi::c_int, *const u64, *mut u64) -> u16,
    consume: unsafe extern "C" fn(*mut u8, core::ffi::c_int, *const u64, u16),
}

pg_try_status_fns! {
    pub(crate) sift_pg_f2scan_preagg_record_unit(p_0: *mut sift_abi::handles::SiftPreaggStored, p_1: *mut sift_pg_base::abi::CSiftPartDesc, i32_1: *mut i32) => {
        let rec = crate::preagg::core::source_ledger::sift_preagg_stored_part(p_0.cast(), p_1.cast());
        *i32_1 = crate::preagg::core::source::preagg_record_unit(
            &*p_0.cast(),
            rec.as_ref(),
            p_1.cast::<sift_pg_f2_storage::storage::abi::SiftPartDesc>().as_ref(),
        ) as i32;
    };
    pub(crate) sift_pg_f2scan_mem_end(p_0: *mut sift_abi::HostMemTracker) => (sift_pg_f2_storage::host::bindings().crt.sift_mem_end)(p_0.cast());
    pub(crate) sift_pg_f2scan_tbl_f2_vis_begin(p_0: *mut sift_abi::handles::SiftTblVis, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostSnap) => sift_pg_table::f2::api_cache::sift_tbl_f2_vis_begin(p_0, p_1, p_2);
    pub(crate) sift_pg_f2scan_f2_deletes_heard(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostSnap, b_0: *mut bool) => *b_0 = sift_pg_f2_storage::storage::root::dml::track::sift_f2_deletes_heard(p_0, p_1, p_2);
    pub(crate) sift_pg_f2scan_agg_par_begin(p_0: *mut sift_abi::handles::SiftAggSpec, p_1: *mut sift_abi::handles::SiftAggGroup, p_2: *mut sift_abi::handles::SiftAggRows, p_3: *mut sift_abi::handles::SiftAggScanStats, p_4: *mut i32, p_5: *mut sift_abi::HostRel, p_6: *mut sift_abi::HostSnap, p_7: *mut *mut sift_abi::handles::SiftAggParScan) => *p_7 = sift_pg_agg_exec::par::threads_run::sift_agg_par_begin(p_0.cast(), p_1.cast(), p_2, p_3.cast(), p_4, p_5, p_6, ptr::null(), ptr::null_mut()).cast();
    pub(crate) sift_pg_f2scan_clause_eval(p_0: *mut sift_abi::handles::SiftClause, p_1: *mut sift_abi::handles::SiftVec, p_2: *mut u64, i32_1: i32) => sift_pg_agg_exec::filter::eval::sift_clause_eval(p_0.cast(), p_1.cast(), i32_1 as u32, ptr::null(), p_2);
    pub(crate) sift_pg_f2scan_agg_scope_router(p_0: *mut sift_abi::handles::SiftAggSpec, p_1: *mut *mut sift_abi::handles::SiftScopeRouter) => *p_1 = crate::common::host_arg(sift_pg_f2_scope::scope::unnest::run::host::sift_agg_scope_router(p_0.cast()));
    pub(crate) sift_pg_f2scan_f2_unnest_close(p_0: *mut sift_abi::handles::UnRun) => sift_pg_f2_scope::scope::unnest::run::cols::sift_f2_unnest_close(p_0.cast());
    pub(crate) sift_pg_f2scan_agg_rdim_shift_interval(p_0: *mut sift_abi::handles::SiftStarDim, p_1: *mut sift_pg_sys::pg::Interval, b_0: *mut bool, u32_0: u32, i32_1: i32) => *b_0 = sift_pg_agg_exec::unnest::tail::sift_agg_rdim_shift_interval(p_0.cast(), i32_1, u32_0, p_1.cast());
    pub(crate) sift_pg_f2scan_agg_shift_date(p_0: *mut sift_pg_sys::pg::Interval, b_0: *mut bool, i32_1: i32, i32_2: *mut i32) => *b_0 = sift_pg_agg_exec::unnest::leaf::sift_agg_shift_date(i32_1, p_0.cast(), i32_2);
    pub(crate) sift_pg_f2scan_agg_pgexpr_open(p_0: *mut sift_abi::HostMemCtx, p_1: *mut sift_pg_sys::pg::PlanState, p_2: *mut sift_pg_sys::pg::Expr, p_3: *mut sift_abi::PgList, p_4: *mut *mut sift_abi::handles::SiftAggPgExpr, p_5: *mut sift_abi::handles::SiftAggPgIn, i32_2: i32) => {
        let ren = sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_renumber(p_2.cast(), 1, 0, p_3);
        *p_4 = sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_open(p_0.cast(), p_1.cast(), ren, i32_2, p_5.cast()).cast();
    };
    pub(crate) sift_pg_f2scan_agg_pgexpr_vars(p_0: *mut sift_pg_sys::pg::Expr, p_1: *mut sift_abi::PgList, b_0: *mut bool) => *b_0 = sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_vars(p_0.cast(), 1, 0, p_1.cast());
    pub(crate) sift_pg_f2scan_agg_pgexpr_eval(p_0: *mut sift_abi::handles::SiftAggPgExpr, p_1: *mut sift_abi::handles::SiftVec, p_2: *mut sift_abi::handles::SiftBatchSel) => sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_eval(p_0.cast(), p_1.cast(), p_2.cast());
    pub(crate) sift_pg_f2scan_agg_star_scan_end(p_0: *mut sift_abi::handles::SiftAggStarRun, p_1: *mut sift_abi::handles::SiftAggPipe) => sift_pg_agg_plan::plan::star::run_exports::sift_agg_star_scan_end(p_0.cast(), p_1.cast());
    pub(crate) sift_pg_f2scan_agg_preagg_attach(p_0: *mut sift_abi::handles::SiftAggPreagg, p_1: &sift_abi::HostRel, p_2: &sift_abi::HostRel) => crate::preagg::core::stored::sift_agg_preagg_attach(p_0.cast::<crate::preagg::core::abi::CSiftAggPreagg>().as_mut(), p_1, p_2);
    pub(crate) sift_pg_f2scan_agg_pgexpr_item(p_0: *mut sift_abi::handles::SiftAggSpec, p_1: *mut sift_abi::handles::SiftAggDerive, p_2: *mut sift_abi::handles::SiftAggPgItem) => sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_item(p_0.cast(), p_1.cast(), p_2.cast());
    pub(crate) sift_pg_f2scan_un_emit_pg_pairs(p_0: *mut sift_abi::handles::SiftUnEmit, i32_2: i32) => sift_pg_agg_plan::plan::unnest::pairs_emit::sift_un_emit_pg_pairs(p_0.cast(), i32_2);
    pub(crate) sift_pg_f2scan_un_emit_arith_pairs(p_0: *mut sift_abi::handles::SiftUnEmit, u32_0: u32, i32_2: i32) => sift_pg_agg_plan::plan::unnest::pairs_emit::sift_un_emit_arith_pairs(p_0.cast(), i32_2, u32_0);
    pub(crate) sift_pg_f2scan_value_11_13(p_0: *mut sift_abi::PgExecutorState, p_1: *mut sift_abi::handles::SiftAggInput, p_2: *mut sift_abi::handles::SiftAggVexpr, p_3: *mut *mut sift_abi::handles::SiftAggSource, b_0: bool, b_1: bool) => {
        let inp = p_1.cast::<sift_pg_agg_plan::plan::expr::lower::CSiftAggInput>().as_ref();
        let quals = p_2.cast::<crate::scan::batch::bridge::F2ScanQuals>().as_ref();
        *p_3 = if b_0 {
            crate::scan::batch::source::sift_f2_agg_source_open(p_0.as_mut(), inp, quals, b_1)
        } else {
            crate::scan::batch::bridge::sift_f2_agg_index_open(p_0.as_mut(), inp, quals, b_1)
        }.cast();
    };
    pub(crate) sift_pg_f2scan_agg_preagg_base_scan_rows(p_0: *mut sift_abi::HostPlannerInfo, p_1: *mut sift_abi::HostRelOptInfo, p_2: *mut sift_abi::handles::SiftAggSpec, p_3: *mut sift_abi::handles::SiftAggAggPrice, p_4: *mut sift_pg_sys::pg::Path, b_0: *mut bool, u32_0: u32, u64_0: *mut u64, f64_0: *mut f64, f64_1: *mut f64, f64_2: *mut f64, f64_3: *mut f64) => {
        let path = &*p_4;
        let normal = path.total_cost;
        let emit = (path.total_cost - path.startup_cost).max(0.0);
        let spec = &mut *p_2.cast::<sift_pg_base::abi::agg_types::CSiftAggSpec>();
        *f64_1 = crate::preagg::core::plan::sift_agg_preagg_base_scan_rows(&*p_0, p_1.as_ref(), u32_0, spec, p_3.cast::<crate::preagg::core::plan_lookup::CSiftAggAggPrice>().as_ref());
        *f64_0 = crate::preagg::core::plan::sift_agg_preagg_choose(&*p_0, p_1.as_ref(), u32_0, spec, *f64_0, *f64_1, normal, emit);
        *f64_2 = path.startup_cost;
        *f64_3 = emit;
        *b_0 = spec.derived_preagg != 0;
        if *b_0 {
            let oc = sift_pg_agg_plan::plan::pb::exports::card::sift_agg_open_cost(
                sift_pg_base::pg::borrow::PgRef::from_raw(p_0.cast()),
                sift_pg_base::pg::borrow::PgRef::from_raw(p_1.cast()),
                spec,
                u32_0,
                spec.is_table,
            ).min(path.startup_cost);
            *u64_0 = oc.to_bits();
        }
    };
    pub(crate) sift_pg_f2scan_agg_elem_eval(p_0: *mut sift_abi::handles::SiftAggElemEval, p_1: *mut sift_abi::handles::SiftVec, p_2: *mut u64, u32_0: u32) => {
        let mut ev: [sift_pg_col::host::types::agg::CSiftVec; 16] = sift_pg_base::zero::FromZeros::new_zeroed();
        ev[0] = *p_1.cast();
        sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_elem_eval(
            sift_pg_base::pg::borrow::PgRef::from_raw(p_0.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(ev.as_mut_ptr()),
            0,
            u32_0,
            None,
            sift_pg_base::pg::borrow::PgRef::from_raw(p_2),
        );
    };
    pub(crate) sift_pg_f2scan_agg_fuse_dispatch(p_0: *mut sift_abi::handles::SiftAggFuseCohort, p_1: *mut c_void, p_2: *mut u64, u32_0: u32) => {
        let ops = CAggFuseOps { arm_mask: super::super::f2as_arms_mask_cb, consume: super::super::f2as_arms_consume_cb };
        let _ = sift_pg_agg_plan::plan::fuse::scope::sift_agg_fuse_dispatch(&mut *p_0.cast(), (&raw const ops).cast(), p_1.cast(), p_2, u32_0 as u16);
    };
    pub(crate) sift_pg_f2scan_f2_scope_member_router(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostSnap, p_2: *mut sift_abi::handles::SiftColPred, p_3: *mut sift_abi::HostMemCtx, p_4: *mut *mut sift_abi::handles::SiftScopeRouter, i32_1: i32) => {
        *p_4 = (crate::host().sift_f2_scope_member_router)(p_0, p_1, p_2, i32_1, p_3).cast_mut();
    };
    pub(crate) sift_pg_f2scan_f2_unnest_open(p_0: *mut sift_abi::handles::UnRun, p_1: *mut sift_abi::handles::SiftAggSpec, p_2: *mut sift_abi::handles::SiftAggGroup, p_3: *mut sift_abi::HostRel, p_4: *mut sift_abi::HostRel, p_5: *mut sift_pg_sys::pg::ScanKeyData, p_6: *mut sift_abi::HostSnap, p_7: *mut sift_abi::handles::SiftAggScanStats, p_8: *mut sift_abi::handles::SiftAggStarRun, i32_1: i32) => {
        sift_f2_unnest_open(p_0, p_1, p_2, p_3, p_4, p_5, i32_1, p_6, p_7, p_8);
    };
    pub(crate) sift_pg_f2scan_f2_unnest_batch(p_0: *mut sift_abi::handles::UnRun, p_1: *mut sift_abi::handles::SiftF2ExtBatch) => {
        sift_f2_unnest_batch(p_0, p_1);
    };
    pub(crate) sift_pg_f2scan_derived_list_mvcc_ok(p_0: *mut sift_abi::handles::SiftDerivedListPart, p_1: *mut sift_abi::HostSnap, b_0: *mut bool) => {
        *b_0 = (crate::host().sift_derived_list_mvcc_ok)(p_0, p_1);
    };
    pub(crate) sift_pg_f2scan_derived_list_unlock(p_0: *mut sift_abi::handles::SiftDerivedListPart) => {
        (crate::host().sift_derived_list_unlock)(p_0);
    };
}
