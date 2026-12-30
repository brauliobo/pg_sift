//! Integration tests for planner IR, cost, scope, CTE driver, fuse,
//! JSONB safety, calendar grain, and refusal FFI entrypoints in `sift-ffi`.

use core::ffi::c_char;
use sift_pg_base::guard::opt_slice;

use sift_plan_ir::pg_oid;

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta_bytes: i64) {}
use sift_pg_agg_plan::plan::cost::scope::{
    SiftRsPartLeafPrice, SiftRsPricePartitionedScanArgs, SiftRsStarDimPassIn, sift_rs_price_partitioned_scan,
    sift_rs_scope_dim_set_elem_ok, sift_rs_scope_readiness_refusal, sift_rs_scope_repair_reason,
    sift_rs_star_pass_cost, sift_rs_star_str_bytes,
};
use sift_pg_agg_plan::plan::cte::trial::{
    SiftRsRankSortEligibleArgs, sift_rs_cte_copy_cap, sift_rs_rank_sort_eligible,
};
use sift_pg_agg_plan::plan::fuse::planner::{
    SiftRsFuseArmDesc, SiftRsFuseUnionKeysArgs, SiftRsFuseUnionTimeArgs, sift_rs_fuse_arm_excluded,
    sift_rs_fuse_arms_may_fuse, sift_rs_fuse_union_keys, sift_rs_fuse_union_time,
};

use sift_pg_agg_plan::plan::qual::normalize::{
    SiftRsCalendarGrainStepArgs, sift_rs_calendar_grain_step, sift_rs_calendar_grain_unit, sift_rs_date_trunc_unit,
    sift_rs_json_len_int4_const,
};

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
        assert_eq!(sift_rs_cte_copy_cap(2, bc.as_ptr(), be.as_ptr(), 1, 8, 8), 4);

        // 3. Fuse union keys, time windows, arm eligibility, cohort planning.
        let a_lo = [10i64, 50];
        let a_hi = [20i64, 60];
        let b_lo = [15i64, 80];
        let b_hi = [30i64, 90];
        let mut o_lo = [0i64; 32];
        let mut o_hi = [0i64; 32];
        let mut on = 0u32;
        assert!(sift_rs_fuse_union_keys(SiftRsFuseUnionKeysArgs {
            a_lo: a_lo.as_ptr(),
            a_hi: a_hi.as_ptr(),
            na: 2,
            b_lo: b_lo.as_ptr(),
            b_hi: b_hi.as_ptr(),
            nb: 2,
            max_spans: 32,
            out_lo: o_lo.as_mut_ptr(),
            out_hi: o_hi.as_mut_ptr(),
            out_n: &mut on
        }));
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
        assert!(sift_rs_fuse_union_time(SiftRsFuseUnionTimeArgs {
            a_use: au.as_ptr(),
            a_lo: atlo.as_ptr(),
            a_hi: athi.as_ptr(),
            b_use: bu.as_ptr(),
            b_lo: btlo.as_ptr(),
            b_hi: bthi.as_ptr(),
            ncols: 2,
            out_use: ou.as_mut_ptr(),
            out_lo: otlo.as_mut_ptr(),
            out_hi: othi.as_mut_ptr()
        }));
        assert!(ou[0] && otlo[0] == 100 && othi[0] == 309);
        assert!(sift_rs_fuse_arm_excluded(false, false, false, false, true, 1));

        let arm0 = SiftRsFuseArmDesc { arm_id: 1, index_oid: 99, snap_id: 42, ..SiftRsFuseArmDesc::default() };
        let arm1 = SiftRsFuseArmDesc { arm_id: 2, index_oid: 99, snap_id: 42, ..SiftRsFuseArmDesc::default() };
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
        assert!(sift_rs_price_partitioned_scan(SiftRsPricePartitionedScanArgs {
            leaves: opt_slice(leaves.as_ptr(), 2),
            nleaves: 2,
            all_alike: true,
            has_start_prune: false,
            start_prune_share: 1.0,
            cpu_operator_cost: 0.0025,
            startup_out: &mut st_out,
            total_out: &mut tot_out,
            rows_out: &mut r_out
        }));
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
