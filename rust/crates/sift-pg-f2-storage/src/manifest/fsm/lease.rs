//! The metadata pages that a relation holds ready in shared memory.

use sift_abi::HostRel;
use sift_f2_fsm::wire::SIFT_FSM_POOL_SPAN;
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_shm::RelFileLocator;

pub(crate) type Pages = [u32; SIFT_FSM_POOL_SPAN as usize];

pub(crate) fn locator(rel: &HostRel) -> RelFileLocator {
    let at = rel.locator();
    RelFileLocator { spc_oid: at.spc_oid, db_oid: at.db_oid, rel_number: at.rel_number }
}

pub(crate) fn take(rel: &HostRel) -> Result<Option<u32>, SiftError> {
    let mut page = [0];
    Ok((crate::host::bindings().shm.lease_pages_take)(&locator(rel), &mut page)?.then_some(page[0]))
}

/// Takes as many pages as `pages` has room for, or none.
pub(crate) fn take_run(rel: &HostRel, pages: &mut [u32]) -> Result<bool, SiftError> {
    (crate::host::bindings().shm.lease_pages_take)(&locator(rel), pages)
}

/// The first of `n` page generations in a row, when shared memory has as many ready.
pub(crate) fn take_generations(rel: &HostRel, n: usize) -> Result<Option<u64>, SiftError> {
    (crate::host::bindings().shm.lease_generations_take)(&locator(rel), n as u64)
}

/// Empties the pool into `pages`, and returns the pages it held.
pub(crate) fn drain<'a>(rel: &HostRel, pages: &'a mut Pages) -> Result<&'a [u32], SiftError> {
    let n = (crate::host::bindings().shm.sift_lease_page_drain)(&locator(rel), pages)?;
    Ok(&pages[..n])
}

/// The pages of the next pool that another relation pushed out, or `None` without one.
pub(crate) fn drain_retired<'a>(rel: &HostRel, pages: &'a mut Pages) -> Result<Option<&'a [u32]>, SiftError> {
    let n = (crate::host::bindings().shm.sift_lease_retired_drain)(&locator(rel), pages)?;
    Ok(n.map(|n| &pages[..n]))
}

/// Claims the empty pool for a refill. The answer says whether the pool lost pages.
pub(crate) fn claim(rel: &HostRel) -> Result<Option<bool>, SiftError> {
    (crate::host::bindings().shm.sift_lease_page_room)(&locator(rel))
}
