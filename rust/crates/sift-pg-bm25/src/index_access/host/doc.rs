use crate::index_access::host::system::Bm25aDirMeta;
use crate::index_access::requests;
use crate::index_access::requests::Request;
use sift_abi::{HostRel, HostSlot, PgExecutorState};
use sift_host::SiftError;
#[inline]
pub(crate) fn bm25a_attr_datum(typid: u32, d: u64) -> i64 {
    unsafe { crate::planner_maintenance::pg_syms::sift_attr_datum(typid, d as usize) }
}
#[cfg(not(feature = "host-embed"))]
pub(crate) unsafe fn bm25a_doc_slot_values_try(
    heap: &HostRel,
    info: &sift_abi::PgIndexInfo,
    slot: &HostSlot,
    estate: &PgExecutorState,
    values: &mut [u64],
    isnull: &mut [bool],
) -> Result<(), SiftError> {
    unsafe {
        requests::FormKeys {
            slot: slot.as_ptr(),
            info: info.as_ptr(),
            heap: heap.as_ptr(),
            estate: estate.as_ptr().cast(),
            values: values.as_mut_ptr().cast(),
            nulls: isnull.as_mut_ptr().cast(),
        }
        .invoke()
    }?;
    Ok(())
}
/* ---- Unique leaves ---- */
pub(crate) fn bm25a_unique_dir_read_try<'a>(
    _cx: crate::pg::McxtRef<'a>,
    index: &HostRel,
    layout: u32,
    meta_out: &mut Bm25aDirMeta,
) -> Result<&'a sift_abi::handles::SiftDirSnapshot, SiftError> {
    let request = requests::Directory {
        flags: u64::from(layout),
        index: index.as_ptr().cast(),
        meta: core::ptr::from_mut(meta_out).cast(),
        ..Default::default()
    };
    // SAFETY: `index` is open and `meta_out` is a writable `Bm25aDirMeta`.
    let a = unsafe { request.invoke() }?;
    Ok(unsafe { &*a.directory.cast() })
}
