use super::directory::IndexDirectory;
use super::host;
use crate::bm25::{
    require_inspect_access, sift_check_inspect, sift_col_is_index, sift_inspect_expect, sift_inspect_require_ready,
};
use crate::index_access::safe_requests::index_info;
use crate::index_access::sqlstate::WRONG_OBJECT_TYPE;
#[cfg(feature = "testing")]
use crate::text_index;
use crate::text_index::TextIndex;
use core::ptr;
use sift_abi::{HostCallInfo, HostRel};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{EXCLUSIVE_LOCK, RELKIND_INDEX, SIFT_MAINT_LOCK_BLKNO};
use sift_pg_base::pg::PgError;
use sift_pg_base::pg::externs::sift_tbl_is_table;
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel, RelFields, guard};
use sift_pg_sys::pg;

/// Opens the index that a function of SQL reports on. `instead` is the function for columnar indexes.
pub(super) fn open_inspected(oid: u32, instead: Option<&str>) -> Result<OpenRel<IndexRel>, SiftError> {
    // SAFETY: the functions take no pointers.
    guard(|| unsafe { require_inspect_access(super::pg_syms::bm25a_rel_must_exist(oid)) })?;
    let index = OpenRel::<IndexRel>::open(oid, LockMode::ACCESS_SHARE)?;
    if TextIndex::of(&index)?.is_some() {
        // SAFETY: the index is open.
        guard(|| unsafe {
            sift_inspect_require_ready(index.as_ptr());
            sift_check_inspect(oid);
        })?;
        return Ok(index);
    }
    // SAFETY: as above.
    let columnar = guard(|| unsafe { sift_col_is_index(index.as_ptr()) })?;
    let hint = instead.filter(|_| columnar).map(|function| format!("Use sift.{function}."));
    let what = if columnar { "is a sift_col index" } else { "is not a sift index" };
    Err(wrong_object(&index, what, hint.as_deref()))
}

pub(super) fn wrong_object(rel: &HostRel, what: &str, hint: Option<&str>) -> SiftError {
    let error = PgError::new(WRONG_OBJECT_TYPE, format!("\"{}\" {what}", rel.name()));
    match hint {
        Some(hint) => error.hint(hint).into(),
        None => error.into(),
    }
}

/// Runs `report` on the text index that the first argument names.
pub(super) fn with_index<T>(
    call: &HostCallInfo,
    instead: Option<&str>,
    report: impl FnOnce(&TextIndex, &IndexDirectory) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let index = open_inspected(host::arg(call, 0) as u32, instead)?;
    let text = TextIndex::of(&index)?.ok_or_else(|| wrong_object(&index, "is not a sift index", None))?;
    report(text, &IndexDirectory::read(text)?)
}

/// Opens an index or a table of this extension, whose maintenance is reported. `None` when it was dropped.
pub(super) fn open_maintained(oid: u32) -> Result<Option<(OpenRel, bool)>, SiftError> {
    // SAFETY: the function takes names that may be null.
    guard(|| unsafe { sift_inspect_expect(oid, ptr::null(), ptr::null()) })?;
    let Some(rel) = OpenRel::existing(oid, LockMode::ACCESS_SHARE)? else { return Ok(None) };
    let info = index_info(&rel)?;
    // SAFETY: the relation is open.
    let known = guard(|| unsafe {
        if info.relkind == RELKIND_INDEX as u8 {
            info.is_sift_am || sift_col_is_index(rel.as_ptr())
        } else {
            sift_tbl_is_table(rel.as_ptr())
        }
    })?;
    if !known {
        return Err(wrong_object(&rel, "is not a sift index", None));
    }
    Ok(Some((rel, info.relkind == RELKIND_INDEX as u8)))
}

pub(super) fn in_recovery() -> bool {
    // SAFETY: reads the state of the server.
    unsafe { pg::RecoveryInProgress() }
}

/// Whether another backend maintains the index now.
pub(crate) fn maintenance_busy(index: &HostRel) -> Result<bool, SiftError> {
    // SAFETY: the index is open.
    let free = guard(|| unsafe {
        let index = index.as_ptr().cast();
        let free = pg::ConditionalLockPage(index, SIFT_MAINT_LOCK_BLKNO, EXCLUSIVE_LOCK);
        if free {
            pg::UnlockPage(index, SIFT_MAINT_LOCK_BLKNO, EXCLUSIVE_LOCK);
        }
        free
    })?;
    Ok(!free)
}

/// Opens the text index that the first argument of a test function names.
#[cfg(feature = "testing")]
pub(super) fn test_index(call: &HostCallInfo, exclusive: bool) -> Result<OpenRel<IndexRel>, SiftError> {
    let lock = if exclusive { LockMode::ROW_EXCLUSIVE } else { LockMode::ACCESS_SHARE };
    let index = text_index::open_named(host::arg(call, 0) as u32, lock)?;
    if TextIndex::of(&index)?.is_none() {
        return Err(wrong_object(&index, "is not a sift index", None));
    }
    Ok(index)
}
