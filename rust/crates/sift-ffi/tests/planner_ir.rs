//! Integration tests for planner IR, cost, scope, CTE driver, fuse,
//! JSONB safety, calendar grain, and refusal FFI entrypoints in `sift-ffi`.

use core::ffi::c_char;

use sift_plan_ir::pg_oid;

use sift_pg_agg_plan::plan::cost::scope::{
    SiftRsPartLeafPrice, SiftRsStarDimPassIn, sift_rs_price_partitioned_scan, sift_rs_scope_dim_set_elem_ok,
    sift_rs_scope_readiness_refusal, sift_rs_scope_repair_reason, sift_rs_star_pass_cost, sift_rs_star_str_bytes,
};
use sift_pg_agg_plan::plan::cte::trial::{
    SiftRsRankSortEligibleArgs, sift_rs_cte_copy_cap, sift_rs_rank_sort_eligible,
};
use sift_pg_agg_plan::plan::qual::normalize::{
    SiftRsCalendarGrainStepArgs, sift_rs_calendar_grain_step, sift_rs_calendar_grain_unit, sift_rs_date_trunc_unit,
    sift_rs_json_len_int4_const,
};

#[cfg(feature = "host-pg")]
#[test]
fn single_table_aggregate_needs_one_pass_without_a_star_surcharge() {
    use sift_pg_agg_plan::plan::ir::emit_cost::aggregate_pass_cost;

    let candidate = aggregate_pass_cost(None, |_| panic!("single-table path priced a star join"));
    assert_eq!(candidate.unwrap(), (1.0, 0.0));
}

#[test]
fn rank_sort_fuse_cost_refusal_and_jsonb_ffi() {
    // SAFETY: all pointers are stack-allocated and valid for each call.
    unsafe {
        assert!(sift_rs_rank_sort_eligible(SiftRsRankSortEligibleArgs {
            bound: false,
            parallel: false,
            plan_rows: 5000.0,
            min_rows: 1000.0,
            num_cols: 2,
            max_keys: 16,
            all_keys_ok: true,
            single_int_cmp: true
        }));
        assert!(!sift_rs_rank_sort_eligible(SiftRsRankSortEligibleArgs {
            bound: false,
            parallel: false,
            plan_rows: 5000.0,
            min_rows: 1000.0,
            num_cols: 1,
            max_keys: 16,
            all_keys_ok: true,
            single_int_cmp: true
        }));
        let bc = [2i32];
        let be = [2i32];
        assert_eq!(sift_rs_cte_copy_cap(2, &bc, &be, 8, 8), 4);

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
        let (st_out, tot_out, r_out) = sift_rs_price_partitioned_scan(&leaves, true, None, 0.0025).unwrap();
        assert!((r_out - 2200.0).abs() < 1e-6);
        assert!(tot_out > st_out);

        let kcls = [1u8];
        let pcls = [0u8, 1u8];
        assert!((sift_rs_star_str_bytes(kcls.as_ptr(), 1, pcls.as_ptr(), 2, 24.0, 8.0) - 40.0).abs() < 1e-9);
        let sdims = [SiftRsStarDimPassIn { reads: 1.0, parts: 2.0, bytes: 16384.0, reread_cost: 50.0 }];
        let (mut spasses, mut scost) = (0.0, 0.0);
        assert!(sift_rs_star_pass_cost(sdims.as_ptr(), 1, 200.0, 1.0, &mut spasses, &mut scost,));
        assert_eq!(spasses, 2.0);
        assert!((scost - 204.0).abs() < 1e-9);

        // 5. Scope helpers & refusal trace.
        assert_eq!(sift_rs_scope_readiness_refusal(0), 0);
        assert_ne!(sift_rs_scope_readiness_refusal(1), 0);
        assert!(!sift_rs_scope_repair_reason(true, false, false).is_null());
        assert!(sift_rs_scope_dim_set_elem_ok(0, pg_oid::INT4, false, false));
        assert!(sift_rs_scope_dim_set_elem_ok(1, pg_oid::TEXT, true, true));
        assert!(!sift_rs_scope_dim_set_elem_ok(1, pg_oid::TEXT, true, false));

        // 6. Calendar grain, date_trunc, JSONB const checks.
        let mut stride = 0i64;
        let month_s = b"Month";
        assert!(sift_rs_date_trunc_unit(month_s.as_ptr().cast::<c_char>(), month_s.len(), &mut stride,));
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
        assert!(sift_rs_calendar_grain_step(SiftRsCalendarGrainStepArgs {
            in_clock: 1,
            own_clock: 1,
            own_keep: keep,
            own_stays: stays,
            arg_clock: 1,
            arg_keep: 0,
            arg_stays: 0x7,
            out_clock: &mut oc,
            out_keep: &mut ok,
            out_stays: &mut os
        }));
        assert_eq!((oc, ok, os), (1, 0x3, 0x6));
        let mut narrow = 0i32;
        assert!(sift_rs_json_len_int4_const(pg_oid::INT8, 42, &mut narrow));
        assert_eq!(narrow, 42);
        assert!(!sift_rs_json_len_int4_const(pg_oid::INT8, i64::from(i32::MAX) + 1, &mut narrow,));
    }
}

#[cfg(feature = "host-pg")]
#[test]
fn fuse_unions_keep_only_shared_constraints() {
    use sift_pg_agg_abi::fuse_scope::{CSiftF2TimeWin, CSiftScanSpan, CSiftScanSpans};
    use sift_pg_agg_plan::plan::fuse::planner::{fuse_union_keys_rs, fuse_union_time_rs};
    let mut a = CSiftScanSpans { n: 2, ..Default::default() };
    let mut b = a;
    a.span[..2].copy_from_slice(&[CSiftScanSpan { lo: 10, hi: 20 }, CSiftScanSpan { lo: 50, hi: 60 }]);
    b.span[..2].copy_from_slice(&[CSiftScanSpan { lo: 15, hi: 30 }, CSiftScanSpan { lo: 80, hi: 90 }]);
    let merged = fuse_union_keys_rs(&a, &b).expect("three spans fit");
    assert_eq!(merged.n, 3);
    assert_eq!(merged.span[..3].iter().map(|s| (s.lo, s.hi)).collect::<Vec<_>>(), [(10, 30), (50, 60), (80, 90)]);
    assert_eq!(fuse_union_keys_rs(&a, &CSiftScanSpans::default()).map(|s| s.n), Some(0));
    a.n = a.span.len() as i32;
    for (i, span) in a.span.iter_mut().enumerate() {
        *span = CSiftScanSpan { lo: i as i64 * 4, hi: i as i64 * 4 + 1 };
    }
    b.n = 1;
    b.span[0] = CSiftScanSpan { lo: -5, hi: -3 };
    assert!(fuse_union_keys_rs(&a, &b).is_none());

    let a = CSiftF2TimeWin { use_col: [true, true], lo: [100, 12], hi: [199, 15], ..Default::default() };
    let mut b = CSiftF2TimeWin { use_col: [true, false], lo: [210, 0], hi: [309, 0], ..Default::default() };
    let merged = fuse_union_time_rs(&a, &b).expect("small gap");
    assert_eq!(merged.use_col, [true, false]);
    assert_eq!(merged.lo, [100, 0]);
    assert_eq!(merged.hi, [309, 0]);
    b.lo[0] = 500;
    b.hi[0] = 599;
    assert!(fuse_union_time_rs(&a, &b).is_none());
}

#[test]
fn fuse_arms_respect_cursor_errors() {
    use sift_planner::{FuseArm, arms_may_fuse};
    let arm = FuseArm {
        arm_id: 1,
        index_oid: 99,
        snap_id: 42,
        is_table: false,
        nparts: 0,
        parts_sig: 0,
        parallel: false,
        ordered: false,
        unnest: false,
        param_exec: false,
        cube_served: false,
        dependency: false,
        session_dep: false,
        raise_mask: 0,
        route_sig: 0,
        jsonqual_sig: 0,
        key_spans: Vec::new(),
        time_windows: Vec::new(),
    };
    let mut other = FuseArm { arm_id: 2, ..arm.clone() };
    assert!(arms_may_fuse(&arm, &other, false));
    other.raise_mask = 1;
    assert!(other.is_excluded(true));
    assert!(!arms_may_fuse(&arm, &other, true));
}
