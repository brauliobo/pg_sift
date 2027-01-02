//! PostgreSQL compaction, tiering, curl, and SQL helpers ported from `postgres/buf/tier/compact.c`.

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

pub(crate) mod compact;
pub(crate) mod phase_visit;
pub(crate) mod sql;
pub(crate) mod tier_pg;

pub(super) fn write_status(err: Option<&mut SiftErrBuf>, res: Result<(), SiftError>) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => {
            if let Some(buf) = err {
                e.write_text_to_buf(buf);
            }
            e.status()
        }
    }
}
