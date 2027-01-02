use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLS_VAR};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::SiftColDef;

pub(crate) mod build;
pub(crate) mod pin;
pub(crate) mod relops;
pub(crate) mod track;

#[inline]
pub(super) fn col_def_has_kinds(d: &SiftColDef) -> bool {
    d.store != SIFT_COLS_VAR && !d.path_bytes().is_empty() && d.lane == 0 && (d.flags & SIFT_COLD_DERIVED) == 0
}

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
