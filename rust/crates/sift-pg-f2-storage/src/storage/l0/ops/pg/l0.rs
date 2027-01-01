use crate::guard::call_host;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_l0::rows::RowKey;
use sift_f2_l0::staged::PartRange;
use sift_f2_manifest::SiftPartitionEntry;
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, PartLock, RelFields as _, guard, xact};
use sift_pg_sys::pg;
use sift_pg_table::types::CSiftManifestRoute;

use crate::f2::manifest::mf::rt_read::route_inner;
use crate::f2::storage::l0::del::route_slab::sift_r3_pend_del_request_ready;
use crate::f2::storage::l0::ops::pg::calls::{L0Event, L0Gate, gate, note, note_flushes, test_fails};
use crate::f2::storage::l0::ops::{CXlL0Append, SIFT_STAGE_HEAP_REFS, SIFT_STAGE_HEAP_VALUES, SIFT_STAGE_VALUES};
use crate::f2::storage::root::rel::meta::maybe_upgrade_24;

sift_pg_base::pg_status! {
    fn sift_l0_log_append(
        rel: *mut HostRel,
        buf: c_int,
        rec: *const c_void,
        rec_len: u32,
        is_new: bool,
        batch: *const c_char,
        batch_len: u32,
    );
}
/// Adds `batch` to the slab in `buf` and logs that.
///
/// # Safety
/// The buffer is locked exclusively, and `rec` and `batch` were checked against its page.
pub unsafe fn log_append(rel: &HostRel, buf: c_int, rec: &CXlL0Append, batch: &[u8]) -> Result<(), SiftError> {
    // SAFETY: as the caller promises.
    call_host(|err| unsafe {
        sift_l0_log_append(
            rel.as_ptr(),
            buf,
            ptr::from_ref(rec).cast(),
            size_of::<CXlL0Append>() as u32,
            rec.is_new != 0,
            batch.as_ptr().cast(),
            batch.len() as u32,
            err,
        )
    })
}
/// What a transaction keeps of the rows of an index: their values, or references to rows of a heap table.
pub fn stage_row_source(rel: &HostRel) -> Result<c_int, SiftError> {
    let Some(index) = rel.index() else {
        return Ok(SIFT_STAGE_VALUES);
    };
    // SAFETY: reads the catalog cache on the backend thread.
    let table_am = guard(|| unsafe { pg::get_rel_relam(index.table) })?;
    Ok(match index.valid {
        _ if !rel.is_index() || table_am != pg::HEAP_TABLE_AM_OID => SIFT_STAGE_VALUES,
        true => SIFT_STAGE_HEAP_REFS,
        false => SIFT_STAGE_HEAP_VALUES,
    })
}
/// The partition of `key`, which is often the one that `route` has from the key before.
pub fn route_key(rel: &HostRel, route: &mut CSiftManifestRoute, key: &RowKey) -> Result<PartRange, SiftError> {
    route_inner(rel, route, key).map(range_of)
}
pub fn range_of(entry: &SiftPartitionEntry) -> PartRange {
    PartRange { part_id: entry.part_id, key_lo: entry.key_lo, key_hi: entry.key_hi }
}
/// Whether a flush of the partition has to wait for another time, and how many bytes the maintenance step had written,
/// when there is one.
pub fn slab_flush_prepare(rel: &HostRel, part_id: u64) -> Result<(bool, Option<u64>), SiftError> {
    if xact::recovery_in_progress() {
        return Err(SiftError::invariant(
            "sift: a micro-slab is flushed on a primary, a standby reads it in memory (col/f2/f2_slab_view.h)",
        ));
    }
    gate(L0Gate::SlabFlush)?;
    maybe_upgrade_24(rel)?;
    let written = (crate::host::bindings().maint.sift_maint_step_active)()
        .then(|| (crate::host::bindings().maint.sift_maint_step_bytes)());
    let is_held = PartLock::Change.of(rel, part_id).held(LockMode::EXCLUSIVE);
    let must_wait = is_held
        || (crate::host::bindings().maint.sift_maint_step_spent)((crate::host::bindings().maint.sift_f2_step_budget)())
        || test_fails(c"l0_slab_flush_skip");
    Ok((must_wait, written))
}
pub fn note_slab_flush(refs: bool) {
    note(L0Event::SlabFlush);
    if refs {
        note(L0Event::HrefFlush);
    }
}
pub unsafe fn sift_r3_l0_pace_pay_try(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, pace_pay) }
}
pub(crate) fn pace_pay() -> Result<(), SiftError> {
    Ok(guard(|| (crate::host::bindings().maint.sift_f2_pace_pay)())?)
}
/// Asks for the folds and the maintenance that a flush of the partition makes due.
pub fn after_slab_flush(rel: &HostRel, entry: &SiftPartitionEntry) -> Result<(), SiftError> {
    sift_r3_pend_del_request_ready(rel, entry.part_id, Some(&entry.key_lo))?;
    note_flushes(rel, core::slice::from_ref(entry))
}
