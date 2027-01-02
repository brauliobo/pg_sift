#[cfg(feature = "host-pg")]
use sift_abi::handles::{SiftAggFoundStats, SiftAggStarRun};
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::PgRef;
crate::agg_exec_hooks! {
    plan_star: PlanStarHooks;
    #[cfg(feature = "host-pg")] [unsafe] safe_raw fn sift_agg_star_map(r: PgRef<'_, SiftAggStarRun>, src: &[core::mem::MaybeUninit<u8>]);
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_star_passes(r: PgRef<'_, SiftAggStarRun>) -> (u32, u32);
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_star_metrics(r: PgRef<'_, SiftAggStarRun>) -> (u32, u64, Option<(u32, u32)>);
    #[cfg(feature = "host-pg")] [unsafe] safe_raw fn sift_star_gather_bits(dim: &crate::shared::plan::abi_star::CSiftStarDim, pay: i32, rows: &[u32], dst: &mut [core::mem::MaybeUninit<u64>], valid: &mut [u64], datum: bool);
    #[cfg(feature = "host-pg")] [unsafe] safe_raw fn sift_star_gather_str(dim: &crate::shared::plan::abi_star::CSiftStarDim, pay: i32, rows: &[u32], dst: &mut [core::mem::MaybeUninit<crate::abi::vec::CSiftStrView>], valid: &mut [u64]);
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_star_close(r: PgRef<'_, SiftAggStarRun>);
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_star_found_stats(r: PgRef<'_, SiftAggStarRun>) -> Option<PgRef<'_, SiftAggFoundStats>>;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_star_immutable(r: PgRef<'_, SiftAggStarRun>) -> bool;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_star_next_raw(r: PgRef<'_, SiftAggStarRun>) -> bool;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_star_one_pass(r: PgRef<'_, SiftAggStarRun>) -> bool;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_star_open(r: PgRef<'_, SiftAggStarRun>, pass: u32, scans: u32) -> u32;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_star_open_deferred(r: PgRef<'_, SiftAggStarRun>, scans: u32, d: i32) -> u32;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_star_open_raw(r: PgRef<'_, SiftAggStarRun>);
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_star_reusable(r: PgRef<'_, SiftAggStarRun>) -> bool;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_star_flat_bytes(r: PgRef<'_, SiftAggStarRun>) -> u64;
    #[cfg(feature = "host-pg")] [unsafe] safe_raw fn sift_agg_star_flat_write(r: PgRef<'_, SiftAggStarRun>, dst: &mut [core::mem::MaybeUninit<u8>]) -> u64;
}
