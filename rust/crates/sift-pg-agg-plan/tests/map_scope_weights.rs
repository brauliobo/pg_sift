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
    spec.scope_weights = core::ptr::from_ref(&weights).cast();
    // SAFETY: the calls live unchanged through both decisions.
    spec.calls = unsafe { CountedArray::from_raw(calls.as_ptr(), calls.len()).unwrap() };
    assert!(sift_agg_scope_spec_scalable(&spec, false));
    assert!(!sift_agg_scope_spec_scalable(&spec, true));
}
