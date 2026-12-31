use core::ptr;

use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_l0::rows::Rows;
use sift_host::SiftError;

use super::{CPartAdmission, CPartDesc, slab_write_part};
use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::f2::storage::abi::base::{CExtent, CRelFileLocator, sift_f2d_rel_locator};
use crate::f2::storage::build::compact_hooks::sift_f2d_compact_release_outputs_quiet;
use crate::f2::storage::l0::ops::pg::slab::sift_r3_l0c_manifest_publish_try;
use crate::f2::storage::l0::ops::sift_r3_l0_hot_flush_post_try;
use crate::f2::storage::root::entry::sift_f2_spec_key_sig;

unsafe fn note_orphans(rel: *mut HostRel) {
    let mut locator = CRelFileLocator::default();
    // SAFETY: the caller has the relation open.
    unsafe {
        sift_f2d_rel_locator(rel, &mut locator);
        sift_fsm_note_orphans(&locator);
    }
}

/// Puts a part with the rows of a slab in its place, and gives its `pages` back. A flush that `started` from this count
/// of appends takes place only while nothing was added since. Returns whether it did.
///
/// # Safety
/// `rel` must be open, `key_lo` the lowest key of the partition, `spec` that of its parts and `rows` made for it.
pub(crate) unsafe fn slab_publish(
    rel: &HostRel,
    part_id: u64,
    key_lo: *const u8,
    spec: &CSiftPartSpec,
    rows: &mut Rows,
    gone: bool,
    pages: &[u32],
    started: Option<u64>,
) -> Result<bool, SiftError> {
    let admission =
        started.map(|started| CPartAdmission { before_write: None, arg: ptr::null_mut(), started: started as i64 });
    let host_rel = ptr::from_ref(rel).cast_mut();
    // SAFETY: the caller promises it.
    unsafe {
        let part = slab_write_part(rel, part_id, spec, rows, gone, admission.as_ref());
        let Some(mut part) = part.inspect_err(|_| note_orphans(host_rel))? else {
            return Ok(false);
        };
        let pages: Vec<CExtent> = pages.iter().map(|&start| CExtent { start, nblocks: 1 }).collect();
        let has_part = part.header_blk != INVALID_BLOCK_NUMBER;
        let new_part = if has_part { ptr::from_ref::<CPartDesc>(&part) } else { ptr::null() };
        let (mut committed, mut is_table) = (false, false);
        sift_pg_base::guard::call_host(|err| {
            sift_r3_l0c_manifest_publish_try(
                host_rel,
                part_id,
                key_lo,
                new_part,
                sift_f2_spec_key_sig(spec),
                pages.as_ptr(),
                pages.len() as i32,
                &mut committed,
                &mut is_table,
                err,
            )
        })
        .inspect_err(|_| {
            if !has_part {
                note_orphans(host_rel);
            } else if !committed {
                sift_f2d_compact_release_outputs_quiet(host_rel, part_id, (&raw mut part).cast(), 1);
            }
        })?;
        if has_part {
            crate::host::sift_col_plan_synopsis_refresh(host_rel, is_table, true);
            let _ = sift_r3_l0_hot_flush_post_try(host_rel, part_id, true, (part.level & 0xFF) as u8);
        }
        Ok(true)
    }
}
