#[cfg(feature = "host-pg")]
use crate::{
    abi::{spec::CSiftAggExt, vec::CSiftBatchSel},
    shared::{exec_abi_vec::CSiftVec, plan::join_series::CSiftSeriesIn},
};
#[cfg(feature = "host-pg")]
use sift_abi::handles::SiftAggResid;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::{McxtRef, borrow::PgRef};
#[cfg(feature = "host-pg")]
use sift_vec::{VEC_LEN, VEC_WORDS};
crate::agg_exec_hooks! {
    plan_join: PlanJoinHooks;
    #[cfg(feature = "host-pg")] [unsafe] safe_raw fn sift_agg_resid_filter(resid: PgRef<'_, SiftAggResid>, dim: i32, limit: Option<i32>, cols: &[Option<PgRef<'_, CSiftVec>>], batch: &mut CSiftBatchSel);
    #[cfg(feature = "host-pg")] [unsafe] safe_raw fn sift_series_expand(input: &CSiftSeriesIn, cur: &mut sift_planner::join::exec::CSiftSeriesCursor, row: &mut [u32; VEC_LEN], val: &mut [i64; VEC_LEN], valid: &mut [u64; VEC_WORDS]) -> u32;
    #[cfg(feature = "host-pg")] [] safe fn sift_series_in(typid: u32, step: i64, left: bool) -> crate::shared::plan::join_series::CSiftSeriesIn;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_resid_free(resid: PgRef<'_, SiftAggResid>);
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_resid_new<'a>(cx: McxtRef<'a>, ext: &CSiftAggExt) -> Option<PgRef<'a, SiftAggResid>>;
}
