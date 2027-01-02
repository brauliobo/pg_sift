use super::prims::CScopeChunkExtent;
use crate::f2::storage::abi::PartViewRef;
use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::abi::structs::CSiftPart;
use crate::f2::storage::compact::xform::root_cache::CSiftTransformRootView;
use core::ffi::{c_int, c_void};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
pub fn sift_f2s3_tail_xform_root_try(
    rel: &HostRel,
    part: PartViewRef<'_>,
    rv_out: &mut CSiftTransformRootView,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *ok_out = false;
    let hblk = part.header_blk();
    let pgen = part.part_gen();
    if crate::f2::storage::compact::runner::xform_rcache_api::rcache_lookup_part_try(rel, hblk, pgen, rv_out)? {
        *ok_out = true;
        return Ok(());
    }
    let section = crate::f2::storage::part::base::api::sift_r3_part_read_section(
        sift_pg_col::host::types::PartReader { rel, part: part.open() },
        sift_f2_wire::tags::SiftSectionTag::SecTransformEvent as u16,
    )?;
    if let Some(view) = crate::f2::storage::compact::runner::xform_rcache_api::parse_root_bytes_try(section)? {
        *rv_out = view;
        *ok_out = true;
    }
    Ok(())
}
pub(crate) use crate::f2::storage::root::maint::pack::rehome_packed_try as sift_f2s3_tail_rehome_packed_try;
unsafe extern "C" {
    pub fn sift_f2s3_tail_compact_pref_try(
        rel: *mut HostRel,
        store: *const sift_pg_table::types::CSiftF2Store,
        kind: u32,
        part_id: u64,
        key_lo: *const u8,
        r#gen: u64,
        scope_ord: c_int,
        horizon: u64,
        keep_dead: bool,
        ext: *const CExtent,
        next: c_int,
        rewritten_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2s3_tail_write_pref_cb_try(
        rel: *mut HostRel,
        ext: *const CExtent,
        n: c_int,
        guard: *mut c_void,
        write_fn: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
sift_pg_base::pg_try_status_fns! {
    #[cfg(feature = "testing")]
    pub sift_tail_gate(finishing: bool) => sift_pg_base::pg::externs::sift_test_phase_wait(if finishing { 109 } else { 108 });
    pub sift_tail_refresh(rel: *mut HostRel) => { let _ = (crate::host::bindings().scope.sift_f2_scope_request_refresh)(rel); };
}
sift_pg_base::pg_status! {
    pub fn sift_f2s3_tail_scope_extent_open_try(rel: *mut HostRel, ce: *const CScopeChunkExtent, out: *mut *mut CSiftPart);
    pub fn sift_tail_invalidate(rel: *mut HostRel);
    pub fn sift_tail_request_derived(rel: *mut HostRel, compressed: bool);
}
