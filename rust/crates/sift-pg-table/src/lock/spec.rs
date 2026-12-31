use crate::common::CSiftRowLockPeek;
pub use crate::common::SIFT_SPEC_ACTIVE;
use crate::lock::touched::collect_staged_tids_for;
use core::ffi::c_int;
pub use sift_pg_base::abi::consts::SIFT_SPEC_NONE;
use sift_shm::RelFileLocator;
pub use sift_table_f2::lock::rowlock_range_bounds as sift_rowlock_range_bounds;
use sift_table_f2::lock::{RowLockEntry, SpecProbe, rowlock_peek_entry, spec_probe};
pub const SIFT_SPEC_ENDED: c_int = 2;
pub fn sift_spec_probe(entry: &mut RowLockEntry, inserter_running: bool, xmin: &mut u32, token: &mut u32) -> c_int {
    match spec_probe(entry, inserter_running) {
        SpecProbe::None => SIFT_SPEC_NONE,
        SpecProbe::Ended => SIFT_SPEC_ENDED,
        SpecProbe::Active { xmin: x, token: tok } => {
            (*xmin, *token) = (x, tok);
            SIFT_SPEC_ACTIVE
        }
    }
}
pub fn row_lock_peek(entry: &RowLockEntry) -> CSiftRowLockPeek {
    let p = rowlock_peek_entry(entry);
    CSiftRowLockPeek { locker: p.locker, delta_xid: p.delta_xid, delta_cid: p.delta_cid }
}
pub fn staged_tids_of(loc: &RelFileLocator, out_tids: &mut [u64]) -> u32 {
    if out_tids.is_empty() { 0 } else { collect_staged_tids_for(*loc, out_tids) }
}
