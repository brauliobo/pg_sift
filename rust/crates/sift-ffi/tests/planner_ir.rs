//! Integration tests for planner IR, cost, scope, CTE driver, fuse,
//! JSONB safety, calendar grain, and refusal FFI entrypoints in `sift-ffi`.

use core::ffi::c_char;
use core::ptr;
use sift_pg_base::guard::opt_slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_plan_ir::{QueryFlags, pg_oid};

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta_bytes: i64) {}
use sift_pg_agg_plan::plan::abi::ir::{
    SiftRsPathCost, SiftRsPgCaps, SiftRsPgCostParams, SiftRsPlanDecision, SiftRsPlannerConfig,
};
use sift_pg_agg_plan::plan::cost::scope::{
    SiftRsPartLeafPrice, SiftRsStarDimPassIn, sift_rs_price_partitioned_scan,
    sift_rs_refusal_arm_why, sift_rs_scope_dim_set_elem_ok, sift_rs_scope_readiness_refusal,
    sift_rs_scope_repair_reason, sift_rs_star_pass_cost, sift_rs_star_str_bytes,
};
use sift_pg_agg_plan::plan::cte::trial::{
    SiftRsCteStep, SiftRsPlannedStmtSummary, sift_rs_cte_copy_cap, sift_rs_cte_driver_begin,
    sift_rs_cte_driver_drop, sift_rs_cte_driver_feed, sift_rs_cte_driver_new,
    sift_rs_plan_equiv_cost, sift_rs_plan_no_costlier, sift_rs_plan_no_costlier_plain,
    sift_rs_rank_sort_eligible,
};
use sift_pg_agg_plan::plan::fuse::planner::{
    SiftRsFuseArmDesc, sift_rs_fuse_arm_excluded, sift_rs_fuse_arms_may_fuse,
    sift_rs_fuse_union_keys, sift_rs_fuse_union_time,
};
use sift_pg_agg_plan::plan::ir::builder::{
    SiftRsRelDesc, sift_rs_catalog_add_store, sift_rs_catalog_drop, sift_rs_catalog_new,
    sift_rs_query_ir_add_const_expr, sift_rs_query_ir_add_cte, sift_rs_query_ir_add_existing_path,
    sift_rs_query_ir_add_node_expr, sift_rs_query_ir_add_qual, sift_rs_query_ir_add_rel,
    sift_rs_query_ir_add_sort_group, sift_rs_query_ir_add_target, sift_rs_query_ir_add_var_expr,
    sift_rs_query_ir_drop, sift_rs_query_ir_new,
};
use sift_pg_agg_plan::plan::ir::decision::{sift_rs_plan_query, sift_rs_plan_scope};
use sift_pg_agg_plan::plan::qual::normalize::{
    sift_rs_calendar_grain_step, sift_rs_calendar_grain_unit, sift_rs_date_trunc_unit,
    sift_rs_json_len_int4_const,
};

fn default_caps(major: u16) -> SiftRsPgCaps {
    SiftRsPgCaps {
        pg_major: major,
        json_null_cast_raises: major < 18,
        supports_semi_unique_path: major < 19,
        rowcompare_index_quals: major >= 18,
        tracks_disabled_nodes: major >= 18,
        supports_not_enforced: major >= 18,
        supports_explain_sift: major >= 18,
    }
}

fn default_cost_params() -> SiftRsPgCostParams {
    SiftRsPgCostParams {
        seq_page_cost: 1.0,
        random_page_cost: 4.0,
        cpu_tuple_cost: 0.01,
        cpu_index_tuple_cost: 0.005,
        cpu_operator_cost: 0.0025,
        parallel_setup_cost: 1000.0,
        parallel_tuple_cost: 0.1,
        work_mem_bytes: 4 * 1024 * 1024,
        hash_mem_multiplier: 2.0,
        effective_cache_pages: 524_288.0,
        shared_buffers_pages: 16_384.0,
        max_parallel_workers_per_gather: 2,
        granule_rows: 8192,
        enable_hashagg: true,
        enable_hashjoin: true,
        enable_nestloop: true,
        enable_indexscan: true,
        enable_seqscan: true,
    }
}

fn default_cfg() -> SiftRsPlannerConfig {
    SiftRsPlannerConfig {
        enable_agg: true,
        enable_scope: true,
        enable_star: true,
        enable_unnest: true,
        enable_hybrid: true,
        enable_fuse: true,
        enable_cte_rewrite: true,
        enable_adaptive_keys: true,
        force_agg: false,
    }
}

#[test]
fn query_ir_plan_single_agg_and_scope_ffi() {
    let caps = default_caps(18);
    let params = default_cost_params();
    let cfg = default_cfg();

    // SAFETY: all pointers are valid for the duration of the FFI calls.
    unsafe {
        let cat = sift_rs_catalog_new();
        let attnos = [1i16, 2i16];
        let typids = [pg_oid::INT4, pg_oid::INT8];
        let idx_id = sift_rs_catalog_add_store(
            cat,
            1001,
            2001,
            false,
            true,
            true,
            true,
            200_000.0,
            25,
            attnos.as_ptr(),
            typids.as_ptr(),
            2,
        );
        assert_eq!(idx_id, 0);

        let ir = sift_rs_query_ir_new(3, 0, 1, QueryFlags::HAS_AGGS.bits(), &caps, &params);
        let rel_desc = SiftRsRelDesc {
            rti: 1,
            rte_kind: 0,
            is_partitioned: false,
            is_inh_parent: false,
            has_sift_source: true,
            sift_is_table: false,
            has_security_barrier: false,
            has_tablesample: false,
            adaptive_branch: 0,
            rel_oid: 2001,
            sift_source_oid: 1001,
            sift_index_id: idx_id,
            pg_rows: 200_000.0,
            pg_tuples: 200_000.0,
            pg_pages: 2_000.0,
            allvis_frac: 1.0,
            reltarget_width: 16,
            cheapest_cost: SiftRsPathCost {
                disabled_nodes: 0,
                startup: 0.0,
                total: 50_000.0,
            },
            cheapest_path_node: 1,
            lateral_relid_mask: 0,
            cte_levelsup: 0,
            has_func_expr: false,
            func_expr_id: 0,
        };
        let rname = b"events";
        let rid = sift_rs_query_ir_add_rel(
            ir,
            &rel_desc,
            rname.as_ptr().cast::<c_char>(),
            rname.len(),
            ptr::null(),
            0,
        );
        assert_eq!(rid, 0);

        let v_key = sift_rs_query_ir_add_var_expr(ir, 10, pg_oid::INT4, -1, 0, 0, 1, 1, 0);
        let agg = sift_rs_query_ir_add_node_expr(
            ir,
            11,
            pg_oid::INT8,
            0,
            0.0,
            6,
            0,
            2803,
            ptr::null(),
            0,
            0,
        );
        sift_rs_query_ir_add_target(ir, 1, v_key, false, 1, ptr::null(), 0);
        sift_rs_query_ir_add_target(ir, 2, agg, false, 0, ptr::null(), 0);
        sift_rs_query_ir_add_sort_group(ir, 0, 1, true, v_key, 96, 97, false, false, true);
        sift_rs_query_ir_add_existing_path(
            ir,
            99,
            false,
            false,
            false,
            SiftRsPathCost {
                disabled_nodes: 0,
                startup: 0.0,
                total: 50_000.0,
            },
            200_000.0,
        );

        let mut dec: *mut SiftRsPlanDecision = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = sift_rs_plan_query(ir, cat, &cfg, &mut dec, &mut eb);
        assert_eq!(st, SiftStatus::Ok);
        assert!(!dec.is_null());

        let mut scope_dec: *mut SiftRsPlanDecision = ptr::null_mut();
        assert_eq!(
            sift_rs_plan_scope(ir, cat, &mut scope_dec, &mut eb),
            SiftStatus::Ok
        );
        assert!(!scope_dec.is_null());

        drop(Box::from_raw(scope_dec));
        drop(Box::from_raw(dec));
        sift_rs_query_ir_drop(ir);
        sift_rs_catalog_drop(cat);
    }
}

#[test]
fn cte_driver_fuse_cost_refusal_and_jsonb_ffi() {
    let caps17 = default_caps(17);
    let params = default_cost_params();
    let cfg = default_cfg();

    // SAFETY: all pointers are stack-allocated and valid for each call.
    unsafe {
        // 1. CTE trial driver end-to-end.
        let cat = sift_rs_catalog_new();
        let ir = sift_rs_query_ir_new(0, 0, 1, 0, &caps17, &params);
        let cte_name = b"filtered";
        sift_rs_query_ir_add_cte(
            ir,
            cte_name.as_ptr().cast::<c_char>(),
            cte_name.len(),
            false,
            1,
            2,
            false,
            false,
            true,
            false,
            false,
            5000.0,
        );

        let drv = sift_rs_cte_driver_new(&cfg);
        let mut step = SiftRsCteStep::default();
        assert!(sift_rs_cte_driver_begin(drv, ir, cat, &mut step));
        assert!(!step.done);
        assert_eq!(step.variant, 0);
        let mut rounds = 0u32;
        while !step.done && rounds < 8 {
            let cost_total = if step.variant == 0 { 1000.0 } else { 250.0 };
            let summ = SiftRsPlannedStmtSummary {
                cost: SiftRsPathCost {
                    disabled_nodes: 0,
                    startup: 10.0,
                    total: cost_total,
                },
                has_equiv_plain_cost: false,
                equiv_plain_cost: 0.0,
                runs_agg_scan: step.variant != 0,
                has_scope: false,
                has_parallel_append: false,
                repeated_lateral_work: false,
                union_scans_safe: true,
                full_join_order_needed: false,
            };
            assert!(sift_rs_cte_driver_feed(drv, &summ, &mut step));
            rounds += 1;
        }
        assert!(step.done);
        assert!(step.runs_agg_scan);
        assert!(step.variants_evaluated >= 2);
        sift_rs_cte_driver_drop(drv);

        // 2. Plan cost comparisons, adaptive breakeven, rank sort, CTE copy cap, partition pruning.
        assert!(sift_rs_plan_no_costlier(0, 100.0, 0, 100.0, 1.01));
        assert!(!sift_rs_plan_no_costlier(1, 10.0, 0, 500.0, 1.01));
        let mut eff_plain = 0.0;
        assert!(sift_rs_plan_no_costlier_plain(
            0,
            80.0,
            0,
            200.0,
            true,
            120.0,
            1.01,
            &mut eff_plain
        ));
        assert!((eff_plain - 120.0).abs() < 1e-9);
        assert!((sift_rs_plan_equiv_cost(200.0, 50.0, 40.0, 2.0) - 140.0).abs() < 1e-9);
        assert!(sift_rs_rank_sort_eligible(
            false, false, 5000.0, 1000.0, 2, 16, true, true
        ));
        assert!(!sift_rs_rank_sort_eligible(
            false, false, 5000.0, 1000.0, 1, 16, true, true
        ));
        let bc = [2i32];
        let be = [2i32];
        assert_eq!(
            sift_rs_cte_copy_cap(2, bc.as_ptr(), be.as_ptr(), 1, 8, 8),
            4
        );

        // 3. Fuse union keys, time windows, arm eligibility, cohort planning.
        let a_lo = [10i64, 50];
        let a_hi = [20i64, 60];
        let b_lo = [15i64, 80];
        let b_hi = [30i64, 90];
        let mut o_lo = [0i64; 32];
        let mut o_hi = [0i64; 32];
        let mut on = 0u32;
        assert!(sift_rs_fuse_union_keys(
            a_lo.as_ptr(),
            a_hi.as_ptr(),
            2,
            b_lo.as_ptr(),
            b_hi.as_ptr(),
            2,
            32,
            o_lo.as_mut_ptr(),
            o_hi.as_mut_ptr(),
            &mut on,
        ));
        assert_eq!(on, 3);
        assert_eq!((o_lo[0], o_hi[0]), (10, 30));

        let au = [true, false];
        let atlo = [100i64, 0];
        let athi = [199i64, 0];
        let bu = [true, false];
        let btlo = [210i64, 0];
        let bthi = [309i64, 0];
        let mut ou = [false; 2];
        let mut otlo = [0i64; 2];
        let mut othi = [0i64; 2];
        assert!(sift_rs_fuse_union_time(
            au.as_ptr(),
            atlo.as_ptr(),
            athi.as_ptr(),
            bu.as_ptr(),
            btlo.as_ptr(),
            bthi.as_ptr(),
            2,
            ou.as_mut_ptr(),
            otlo.as_mut_ptr(),
            othi.as_mut_ptr(),
        ));
        assert!(ou[0] && otlo[0] == 100 && othi[0] == 309);
        assert!(sift_rs_fuse_arm_excluded(
            false, false, false, false, true, 1
        ));

        let arm0 = SiftRsFuseArmDesc {
            arm_id: 1,
            index_oid: 99,
            snap_id: 42,
            ..SiftRsFuseArmDesc::default()
        };
        let arm1 = SiftRsFuseArmDesc {
            arm_id: 2,
            index_oid: 99,
            snap_id: 42,
            ..SiftRsFuseArmDesc::default()
        };
        assert!(sift_rs_fuse_arms_may_fuse(&arm0, &arm1, false));

        // 4. Partitioned scan pricing & star pass costing.
        let leaves = [
            SiftRsPartLeafPrice {
                fixed: 10.0,
                open: 15.0,
                run: 100.0,
                emit: 5.0,
                alone: 100.0,
                rows: 1000.0,
                tuples: 1000.0,
            },
            SiftRsPartLeafPrice {
                fixed: 10.0,
                open: 15.0,
                run: 120.0,
                emit: 5.0,
                alone: 100.0,
                rows: 1200.0,
                tuples: 1200.0,
            },
        ];
        let (mut st_out, mut tot_out, mut r_out) = (0.0, 0.0, 0.0);
        assert!(sift_rs_price_partitioned_scan(
            opt_slice(leaves.as_ptr(), 2),
            2,
            true,
            false,
            1.0,
            0.0025,
            &mut st_out,
            &mut tot_out,
            &mut r_out,
        ));
        assert!((r_out - 2200.0).abs() < 1e-6);
        assert!(tot_out > st_out);

        let kcls = [1u8];
        let pcls = [0u8, 1u8];
        assert!(
            (sift_rs_star_str_bytes(kcls.as_ptr(), 1, pcls.as_ptr(), 2, 24.0, 8.0) - 40.0).abs()
                < 1e-9
        );
        let sdims = [SiftRsStarDimPassIn {
            reads: 1.0,
            parts: 2.0,
            bytes: 16384.0,
            reread_cost: 50.0,
        }];
        let (mut spasses, mut scost) = (0.0, 0.0);
        assert!(sift_rs_star_pass_cost(
            sdims.as_ptr(),
            1,
            200.0,
            1.0,
            &mut spasses,
            &mut scost,
        ));
        assert_eq!(spasses, 2.0);
        assert!((scost - 204.0).abs() < 1e-9);

        // 5. Scope helpers & refusal trace.
        assert_eq!(sift_rs_scope_readiness_refusal(0), 0);
        assert_ne!(sift_rs_scope_readiness_refusal(1), 0);
        assert!(!sift_rs_scope_repair_reason(true, false, false).is_null());
        assert!(sift_rs_scope_dim_set_elem_ok(0, pg_oid::INT4, false, false));
        assert!(sift_rs_scope_dim_set_elem_ok(1, pg_oid::TEXT, true, true));
        assert!(!sift_rs_scope_dim_set_elem_ok(1, pg_oid::TEXT, true, false));
        assert_eq!(
            sift_rs_refusal_arm_why(false, 120.0, 100.0, 30.0, false, 0.0, 0.0, 0),
            25
        );

        // 6. Calendar grain, date_trunc, JSONB const checks.
        let mut stride = 0i64;
        let month_s = b"Month";
        assert!(sift_rs_date_trunc_unit(
            month_s.as_ptr().cast::<c_char>(),
            month_s.len(),
            &mut stride,
        ));
        assert_eq!(stride, -1);
        let (mut keep, mut stays) = (0i32, 0i32);
        assert!(sift_rs_calendar_grain_unit(
            false,
            month_s.as_ptr().cast::<c_char>(),
            month_s.len(),
            &mut keep,
            &mut stays,
        ));
        assert_eq!((keep, stays), (0x3, 0x6));
        let (mut oc, mut ok, mut os) = (0u8, 0i32, 0i32);
        assert!(sift_rs_calendar_grain_step(
            1, 1, keep, stays, 1, 0, 0x7, &mut oc, &mut ok, &mut os
        ));
        assert_eq!((oc, ok, os), (1, 0x3, 0x6));
        let mut narrow = 0i32;
        assert!(sift_rs_json_len_int4_const(pg_oid::INT8, 42, &mut narrow));
        assert_eq!(narrow, 42);
        assert!(!sift_rs_json_len_int4_const(
            pg_oid::INT8,
            i64::from(i32::MAX) + 1,
            &mut narrow,
        ));

        // Time bounds & JSONB safety check via IR.
        let attnos = [1i16];
        let typids = [pg_oid::JSONB];
        let store_id = sift_rs_catalog_add_store(
            cat,
            5001,
            6001,
            false,
            false,
            false,
            false,
            1000.0,
            2,
            attnos.as_ptr(),
            typids.as_ptr(),
            1,
        );
        let qir = sift_rs_query_ir_new(3, 0, 1, 0, &caps17, &params);
        let ts_var = sift_rs_query_ir_add_var_expr(qir, 1, pg_oid::DATE, -1, 0, 0, 1, 2, 0);
        let lo_c =
            sift_rs_query_ir_add_const_expr(qir, 2, pg_oid::DATE, 2, 100, 0.0, ptr::null(), 0);
        let hi_c =
            sift_rs_query_ir_add_const_expr(qir, 3, pg_oid::DATE, 2, 200, 0.0, ptr::null(), 0);
        let ge_args = [ts_var, lo_c];
        let le_args = [ts_var, hi_c];
        let ge_op = sift_rs_query_ir_add_node_expr(
            qir,
            4,
            pg_oid::BOOL,
            0,
            0.0,
            1,
            4,
            1098,
            ge_args.as_ptr(),
            2,
            0,
        );
        let le_op = sift_rs_query_ir_add_node_expr(
            qir,
            5,
            pg_oid::BOOL,
            0,
            0.0,
            1,
            2,
            1096,
            le_args.as_ptr(),
            2,
            0,
        );
        sift_rs_query_ir_add_qual(qir, 4, ge_op, 1 << 1, false, true, 0);
        sift_rs_query_ir_add_qual(qir, 5, le_op, 1 << 1, false, true, 1);

        let _ = store_id;
        sift_rs_query_ir_drop(qir);
        sift_rs_query_ir_drop(ir);
        sift_rs_catalog_drop(cat);
    }
}
