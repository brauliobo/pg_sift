//! Values too wide for a part: their pages belong to the rows until these are written.

use core::ptr;

use sift_abi::HostRel;
use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
use sift_f2_l0::rows::Rows;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::guard;
use sift_pg_table::leaf::wide_spill::spill_wide_values;
use sift_pg_table::leaf::{CExtVec, CSiftF2HostOps};
use sift_pg_table::types::CSiftF2Store;

use crate::c::sift_host_free;
use crate::f2::consts::SIFT_F2_HOST_TABLE;
use crate::f2::manifest::fsm::rt_release::release_inner;
use crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::f2::storage::l0::uniq::sift_r3_uniq_rel_locator;
use crate::f2::storage::store::store_open_impl;

/// The store of a relation and what its access method does for it.
///
/// # Safety
/// `rel` is an open relation of this extension; its store stays open as long as it does.
pub unsafe fn host_of<'a>(rel: *mut HostRel) -> Result<(*mut CSiftF2Store, &'a CSiftF2HostOps), SiftError> {
    let store = store_open_impl(rel)?.cast::<CSiftF2Store>();
    // SAFETY: an open store has a table of functions, which is static.
    Ok((store, unsafe { &*(*store).host }))
}

pub fn has_wide(rows: &Rows) -> bool {
    rows.payloads_of(SIFT_COLTAG_WIDE_BLOB).next().is_some()
}

/// Whether a row of subtransaction `sub` has wide values.
pub fn has_wide_of(rows: &Rows, sub: u32) -> bool {
    rows.payloads_of(SIFT_COLTAG_WIDE_BLOB).any(|(row, _)| rows.subxids()[row] == sub)
}

/// Moves the wide values of new rows to pages of their own.
///
/// # Safety
/// As for [`host_of`].
pub unsafe fn spill_wide(rel: *mut HostRel, rows: &mut Rows) -> Result<(), SiftError> {
    // SAFETY: the caller promises it.
    unsafe {
        let (_, host) = host_of(rel)?;
        if host.host_kind == SIFT_F2_HOST_TABLE { spill_wide_values(rel, rows) } else { Ok(()) }
    }
}

/// Leaves the pages of the wide values to whoever has the rows now.
pub fn disown_wide(rows: &mut Rows) {
    rows.clear_tag(SIFT_COLTAG_WIDE_BLOB, 0..rows.len());
}

/// Frees the pages of the wide values of rows that are not written; those that cannot be freed now are left for the
/// next sweep.
///
/// # Safety
/// As for [`host_of`].
pub unsafe fn release_wide(rel: *mut HostRel, rows: &mut Rows) {
    if !has_wide(rows) {
        return;
    }
    // SAFETY: the caller promises it.
    unsafe {
        if release_pages(rel, rows).is_err() {
            note_orphans(rel);
        }
    }
    disown_wide(rows);
}

unsafe fn release_pages(rel: *mut HostRel, rows: &Rows) -> Result<(), SiftError> {
    let mut extents = CExtVec { ext: ptr::null_mut(), n: 0, cap: 0 };
    // SAFETY: `rel` is open, and the host fills `extents` with memory of the current context.
    unsafe {
        let Some(release) = host_of(rel)?.1.release_wide_ref else {
            return Ok(());
        };
        let to = &raw mut extents;
        let found = rows
            .payloads_of(SIFT_COLTAG_WIDE_BLOB)
            .try_for_each(|(_, value)| guard(|| release(rel, value.as_ptr().cast(), value.len() as u32, to)));
        let released = found
            .map_err(SiftError::from)
            .and_then(|()| release_inner(rel, opt_slice(extents.ext, extents.n.max(0) as usize), 0));
        if !extents.ext.is_null() {
            sift_host_free(extents.ext);
        }
        released
    }
}

/// Lets the next sweep look for pages of `rel` that nothing refers to.
///
/// # Safety
/// `rel` is an open relation.
pub unsafe fn note_orphans(rel: *mut HostRel) {
    // SAFETY: the caller promises it.
    unsafe { sift_fsm_note_orphans(&sift_r3_uniq_rel_locator(rel)) };
}
