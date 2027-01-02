pub(crate) use crate::host::scope_pg::*;
use sift_abi::HostSnap;

sift_pg_base::pg_extern! {
    #[link_name = "UnregisterSnapshot"]
    pub(super) fn sift_sc_release_snapshot(snap: *mut HostSnap);
}

#[inline]
pub(super) fn sift_sc_index_heap(index: u32, missing_ok: bool) -> Result<u32, sift_host::SiftError> {
    crate::leaves::safe::index_get_relation(index, missing_ok)
}
