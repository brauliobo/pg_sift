use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLS_VAR};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::SiftColDef;

pub(crate) mod build;
pub(crate) mod pin;
pub(crate) mod relops;
pub(crate) mod track;
pub(crate) mod write;

#[inline]
pub(super) fn col_def_has_kinds(d: &SiftColDef) -> bool {
    d.store != SIFT_COLS_VAR && !d.path_bytes().is_empty() && d.lane == 0 && (d.flags & SIFT_COLD_DERIVED) == 0
}

#[inline]
pub(super) fn pack_tid(tid: &CItemPointerData) -> u64 {
    (u64::from(tid.block()) << 16) | u64::from(tid.ip_posid)
}

#[cfg(feature = "testing")]
#[inline]
pub(super) fn bump_visit(id: usize) {
    if id < 4096 {
        // SAFETY: single-backend visit counter array.
        unsafe {
            sift_pg_base::pg::bounds::sift_backend_visits[id] =
                sift_pg_base::pg::bounds::sift_backend_visits[id].wrapping_add(1);
        }
    }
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
