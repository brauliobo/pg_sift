use crate::index_access::host::system::Bm25aDirMeta;
use crate::index_access::requests;
use crate::index_access::requests::Request;
use sift_abi::{HostRel, HostSlot, PgExecutorState};
use sift_host::SiftError;
crate::pg_safe_fns! {
#[inline]
pub(crate) fn bm25a_attr_datum(typid: u32, d: u64) -> i64 { crate::planner_maintenance::pg_syms::sift_attr_datum(typid, d as usize) }
}
#[cfg(not(feature = "host-embed"))]
pub(crate) fn bm25a_doc_slot_values_try(
    heap: &HostRel,
    info: &sift_abi::PgIndexInfo,
    slot: &HostSlot,
    estate: &PgExecutorState,
    values: &mut [u64],
    isnull: &mut [bool],
) -> Result<(), SiftError> {
    {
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
    let dir = crate::bm25_try! { crate::bm25::sift_dir_read_memo(index.as_ptr()) }?;
    let snap = unsafe { &*dir.cast::<sift_pg_base::abi::engine::CSiftDirSnapshot>() };
    let meta = unsafe { &*snap.meta.as_ptr().cast::<sift_f1_store::store_abi_types::CSiftF1MetaPage>() };
    let segs = crate::dispatch::live::pg_dir_segs(unsafe { &*dir });
    let has_layout = segs.iter().any(|s| s.kind == 1 || (s.kind == 2 && s.ndocs > 0));
    if meta.analyzer_hash != layout && has_layout {
        let name = unsafe {
            sift_pg_base::cstr::cstr_lossy(
                (*(*index.as_ptr().cast::<sift_pg_sys::pg::RelationData>()).rd_rel).relname.data.as_ptr(),
            )
        };
        let msg = format!("index \"{name}\" was built with other analyzer options");
        return Err(
            SiftError::new(sift_host::SiftErrorKind::Prereq { msg }).with_hint("Use REINDEX to apply the new options.")
        );
    }
    *meta_out =
        Bm25aDirMeta { version: snap.version, nsegs: snap.nsegs, meta_flags: meta.flags, layout_differs: false };
    Ok(unsafe { &*dir })
}
