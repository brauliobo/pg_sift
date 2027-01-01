//! Decides what a refresh of a derived index reads again, and does it with several workers.
use crate::preagg::derived::abi::SiftDerivedLedger;
use sift_f2_preagg::merge_plan::{LinkedPayload, payloads_need_repack};
use sift_host::SiftError;

mod deletes;
pub(crate) mod freshness;
pub mod par_refresh;
pub(crate) mod planner;
pub mod sched_exec;

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_test_dirty_plan_builds: u64;
    #[cfg(feature = "testing")]
    static sift_test_derived_change_audit: bool;
}

/// C-ABI mirror of `SiftRefreshTelemetry` (`src/core/f2/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRefreshTelemetry {
    pub candidate_granules: u32,
    pub decoded_granules: u32,
    pub candidate_rows: u64,
    pub candidate_bytes: u64,
    pub decoded_bytes: u64,
    pub unique_written_bytes: u64,
    pub rebuild_reasons: u16,
    pub defer_reasons: u16,
    pub _pad0: u32,
}

/// Whether the payloads of a part hold so little that is still in use that they are better written again.
fn derived_part_needs_repack(previous: &SiftDerivedLedger, part_gen: u64) -> Result<bool, SiftError> {
    let mut at = previous.lower(part_gen)?;
    let records = core::iter::from_fn(|| previous.next_of(part_gen, &mut at).transpose());
    let payloads: Vec<LinkedPayload> = records
        .map(|record| {
            record.map(|record| LinkedPayload {
                derived_gen: record.link.derived_gen,
                granules: record.part.ngranules.into(),
                live_granules: record.granule_span().into(),
                bytes: record.part.nbytes,
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(payloads_need_repack(payloads))
}
