use core::ptr;

use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_l0::rows::Rows;
use sift_f2_manifest::BoundBytes;
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;

use super::{CPartAdmission, slab_write_part};
use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::consts::RELKIND_INDEX;
use crate::f2::manifest::fsm::rt_sweep::note_orphans;
use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::build::compact_hooks::sift_f2d_compact_release_outputs_quiet;
use crate::f2::storage::l0::ops::CL0Totals;
use crate::f2::storage::l0::ops::pg::heads::NewSlabHead;
use crate::f2::storage::l0::ops::pg::l0_hot_flush::after_part;
use crate::f2::storage::root::entry::sift_f2_spec_key_sig;

/// Puts a part with the rows of a slab in its place, and gives its `pages` back. A flush that `started` from this count
/// of appends takes place only while nothing was added since. Returns whether it did.
///
/// # Safety
/// `rel` must be open, `spec` that of its parts and `rows` made for it.
pub(crate) unsafe fn slab_publish(
    rel: &HostRel,
    part_id: u64,
    key_lo: &BoundBytes,
    spec: &CSiftPartSpec,
    rows: &mut Rows,
    gone: bool,
    pages: &[u32],
    started: Option<u64>,
) -> Result<bool, SiftError> {
    let admission =
        started.map(|started| CPartAdmission { before_write: None, arg: ptr::null_mut(), started: started as i64 });
    // SAFETY: the caller promises it.
    let part = unsafe { slab_write_part(rel, part_id, spec, rows, gone, admission.as_ref()) };
    let Some(mut part) = part.inspect_err(|_| note_orphans(rel))? else {
        return Ok(false);
    };
    let release: Vec<CExtent> = pages.iter().map(|&start| CExtent { start, nblocks: 1 }).collect();
    let has_part = part.header_blk != INVALID_BLOCK_NUMBER;
    let mut committed = false;
    let head = NewSlabHead {
        part: has_part.then_some(&part),
        // SAFETY: the caller promises that `spec` is complete.
        key_sig: unsafe { sift_f2_spec_key_sig(spec) },
        release: &release,
        ..NewSlabHead::new(part_id, key_lo, INVALID_BLOCK_NUMBER, CL0Totals::default())
    };
    let published = head.commit(rel, &mut committed);
    if published.is_err() && !has_part {
        note_orphans(rel);
    } else if published.is_err() && !committed {
        // SAFETY: the relation is open, and nobody can read the part.
        unsafe {
            sift_f2d_compact_release_outputs_quiet(rel, part_id, core::slice::from_mut(&mut *(&raw mut part).cast()))
        };
    }
    published?;
    if has_part {
        let is_table = i32::from(rel.kind()) != RELKIND_INDEX;
        // SAFETY: the relation is open.
        unsafe { (crate::host::bindings().agg.sift_col_plan_synopsis_refresh)(rel.as_ptr(), is_table, true) };
        after_part(rel, part_id, Some(&part))?;
    }
    Ok(true)
}
