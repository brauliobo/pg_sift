#![cfg(feature = "host-pg")]

use sift_abi::agg::{SAGG_COUNT_STAR, SAGG_SUM};
use sift_pg_agg_plan::plan::abi::scope::CSiftScopeWeights;
use sift_pg_agg_plan::plan::scope::scan_weights::sift_agg_scope_spec_scalable;
use sift_pg_base::abi::agg_types::{CSiftAggCall, CSiftAggSpec};
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::zero::FromZeros;

#[test]
fn weighted_map_fold_checks_every_aggregate_before_scaling() {
    let weights = CSiftScopeWeights::new_zeroed();
    let mut calls = [CSiftAggCall::new_zeroed(); 2];
    calls[0].kind = SAGG_COUNT_STAR;
    calls[1].kind = SAGG_SUM;
    calls[1].arg.typid = 701;
    let mut spec = CSiftAggSpec::new_zeroed();
    spec.scope_weights = &weights;
    // SAFETY: the calls live unchanged through both decisions.
    spec.calls = unsafe { CountedArray::from_raw(calls.as_ptr(), calls.len()).unwrap() };
    assert!(sift_agg_scope_spec_scalable(&spec, false));
    assert!(!sift_agg_scope_spec_scalable(&spec, true));
}

#[test]
fn weighted_batches_choose_replay_for_frozen_groups_and_exact_sums() {
    use sift_scope_plan::scan::{ScanWeightMode::*, fold_agg_plan};

    for (modes, accepts_cells, expected) in [
        ([Idempotent, Idempotent], false, Idempotent),
        ([Scalable, Idempotent], true, Scalable),
        ([Scalable, Idempotent], false, Loop),
        ([Loop, Scalable], true, Loop),
        ([Scalable, Loop], true, Loop),
    ] {
        assert_eq!(fold_agg_plan(modes, accepts_cells), expected);
    }
}

#[test]
fn sorted_members_respect_selection_and_nulls_across_mask_words() {
    use sift_pg_agg_abi::vector::{CSiftVec, CSiftVecParts, SVEC_I32, SVEC_I64};
    use sift_pg_agg_exec::views::VecView;
    use sift_scope_plan::scan::weigh_rows_sorted;

    let mut values = core::array::from_fn::<_, 67, _>(|row| row as i32 - 64);
    let mut wide = values.map(i64::from);
    let mut validity = [u64::MAX, 0b110];
    for (ty, data) in [(SVEC_I32, values.as_mut_ptr().cast()), (SVEC_I64, wide.as_mut_ptr().cast())] {
        let parts = CSiftVecParts {
            data,
            valid: validity.as_mut_ptr(),
            len: 67,
            r#type: ty,
            dense: true,
            ..Default::default()
        };
        let column = unsafe { CSiftVec::from_parts(parts) }.unwrap();
        let member = unsafe { VecView::with_len(&column, 67) };
        let mut weights = [0; 67];
        let mut mask = [0; 2];
        let members = [-64, -63, -1, 0, 2];
        let rows = (0..67).filter(|&r| r != 1);
        let valid = |r| member.is_valid(r);
        let count = if member.ty() == SVEC_I64 {
            weigh_rows_sorted(&members, rows, valid, member.i64s(), &mut weights, &mut mask)
        } else {
            weigh_rows_sorted(&members, rows, valid, member.i32s(), &mut weights, &mut mask)
        };
        assert_eq!(count, 3);
        assert_eq!(mask, [1 | (1 << 63), 4]);
        assert_eq!(weights, core::array::from_fn(|r| u32::from(matches!(r, 0 | 63 | 66))));
    }
}
