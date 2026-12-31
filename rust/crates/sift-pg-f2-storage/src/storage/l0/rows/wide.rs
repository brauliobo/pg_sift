//! Values too wide for a part: their pages belong to the rows until these are written.

use core::ffi::c_char;
use core::ptr;

use sift_abi::HostRel;
use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
use sift_f2_l0::rows::Rows;
use sift_f2_l0::rows::batch::Pick;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::guard;
use sift_pg_table::leaf::wide_spill::spill_wide_values;
use sift_pg_table::leaf::{CExtVec, CSiftF2HostOps};
use sift_pg_table::rows::new_rows;
use sift_pg_table::types::CSiftF2Store;

use crate::c::sift_host_free;
use crate::f2::consts::SIFT_F2_HOST_TABLE;
use crate::f2::manifest::CSiftExtent;
use crate::f2::manifest::fsm::rt_release::release_inner;
use crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::f2::storage::l0::ops::slab::read_slab;
use crate::f2::storage::l0::uniq::sift_r3_uniq_rel_locator;
use crate::f2::storage::store::store_open_impl;

type ReleaseWideRef = unsafe extern "C" fn(*mut HostRel, *const c_char, u32, *mut CExtVec);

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

/// Frees the pages of the wide values of the rows that `is_dead` tells, which are not written; those that cannot be
/// freed now are left for the next sweep.
///
/// # Safety
/// As for [`host_of`].
pub unsafe fn release_wide(rel: *mut HostRel, rows: &mut Rows, is_dead: impl Fn(&Rows, usize) -> bool) {
    if !rows.payloads_of(SIFT_COLTAG_WIDE_BLOB).any(|(row, _)| is_dead(rows, row)) {
        return;
    }
    // SAFETY: the caller promises it.
    unsafe {
        if release_pages(rel, rows, &is_dead).is_err() {
            note_orphans(&*rel);
        }
    }
    for row in 0..rows.len() {
        if is_dead(rows, row) {
            rows.clear_tag(SIFT_COLTAG_WIDE_BLOB, row..row + 1);
        }
    }
}

unsafe fn release_pages(
    rel: *mut HostRel,
    rows: &Rows,
    is_dead: impl Fn(&Rows, usize) -> bool,
) -> Result<(), SiftError> {
    // SAFETY: the caller promises it.
    unsafe {
        let Some(release) = host_of(rel)?.1.release_wide_ref else {
            return Ok(());
        };
        release_inner(rel, &extents_of(rel, release, rows, is_dead)?, 0)
    }
}

/// The pages that the wide values of the rows that `is_of` tells take.
///
/// # Safety
/// `rel` must be open, and `release` the function of its access method.
unsafe fn extents_of(
    rel: *mut HostRel,
    release: ReleaseWideRef,
    rows: &Rows,
    is_of: impl Fn(&Rows, usize) -> bool,
) -> Result<Vec<CSiftExtent>, SiftError> {
    let mut extents = CExtVec { ext: ptr::null_mut(), n: 0, cap: 0 };
    // SAFETY: the caller promises it; the host fills `extents` with memory of the current context.
    unsafe {
        let to = &raw mut extents;
        let found = rows
            .payloads_of(SIFT_COLTAG_WIDE_BLOB)
            .filter(|&(row, _)| is_of(rows, row))
            .try_for_each(|(_, value)| guard(|| release(rel, value.as_ptr().cast(), value.len() as u32, to)));
        let list = opt_slice(extents.ext, extents.n.max(0) as usize).to_vec();
        if !extents.ext.is_null() {
            sift_host_free(extents.ext);
        }
        found?;
        Ok(list)
    }
}

/// The pages that the wide values in the slab at `head` take.
///
/// # Safety
/// As for [`host_of`].
pub unsafe fn slab_wide_extents(rel: &HostRel, part_id: u64, head: u32) -> Result<Vec<CSiftExtent>, SiftError> {
    let host_rel = ptr::from_ref(rel).cast_mut();
    // SAFETY: the caller promises it.
    unsafe {
        let (store, host) = host_of(host_rel)?;
        let (Some(_), Some(release)) = (host.reclaim_dead_blobs, host.release_wide_ref) else {
            return Ok(Vec::new());
        };
        let (spec, mut rows) = (&(*store).spec, new_rows(&(*store).spec)?);
        read_slab(rel, part_id, head, spec, ptr::null_mut(), &Pick::default(), Some(&mut rows))?;
        extents_of(host_rel, release, &rows, |_, _| true)
    }
}

/// Lets the next sweep look for pages of `rel` that nothing refers to.
pub fn note_orphans(rel: &HostRel) {
    // SAFETY: this reads the relation.
    unsafe { sift_fsm_note_orphans(&sift_r3_uniq_rel_locator(ptr::from_ref(rel).cast_mut())) };
}
