use core::ffi::c_int;
use sift_agg_two::cohort_exec::{cohort_non_stream_fold_action, cohort_plan_stream};
pub fn sift_rs_two_cohort_plan_stream(
    ok_multi: bool,
    cohort_stream_ok: bool,
    h: &[bool],
    ns: &[bool],
    sp: &mut [c_int],
    nstream_out: &mut c_int,
) -> bool {
    let (any, nstream) = cohort_plan_stream(ok_multi, cohort_stream_ok, h, ns, sp);
    *nstream_out = nstream as c_int;
    any
}
pub fn sift_rs_two_cohort_fold_action(
    fold_was_null: bool,
    fold_non_null: bool,
    any_non_disj_ok: bool,
    n_handled: c_int,
    all_handled_disj: bool,
    any_bailed: bool,
) -> u8 {
    cohort_non_stream_fold_action(
        fold_was_null,
        fold_non_null,
        any_non_disj_ok,
        n_handled,
        all_handled_disj,
        any_bailed,
    ) as u8
}
