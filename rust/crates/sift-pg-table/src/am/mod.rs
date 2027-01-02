pub mod col_opts;
pub mod leaf;
pub mod ops_upgrade;
pub mod opts;
pub mod opts_orch;
pub mod router;
pub mod util;
pub mod utility;
pub mod utility_ddl;
pub mod utility_pg;
pub mod vac;
pub mod vm_clear_orphan;
pub mod vm_recycle;
pub mod wal;
#[inline]
pub(crate) fn pg_void(rel: Option<&sift_abi::HostRel>, f: impl FnOnce() -> Result<(), sift_host::SiftError>) {
    unsafe { crate::common::tbl_pg_void(rel.map_or(core::ptr::null_mut(), sift_abi::HostRel::as_ptr), f) }
}
#[inline]
pub(crate) fn pg_val<T: Default>(
    rel: Option<&sift_abi::HostRel>,
    f: impl FnOnce() -> Result<T, sift_host::SiftError>,
) -> T {
    unsafe { crate::common::tbl_pg_val(rel.map_or(core::ptr::null_mut(), sift_abi::HostRel::as_ptr), f) }
}
#[inline]
pub(crate) fn pg_ref<T>(
    rel: Option<&sift_abi::HostRel>,
    f: impl FnOnce() -> Result<*mut T, sift_host::SiftError>,
) -> Option<sift_pg_base::pg::borrow::PgRef<'static, T>> {
    unsafe {
        sift_pg_base::pg::borrow::PgRef::from_raw(crate::common::tbl_pg_ptr(
            rel.map_or(core::ptr::null_mut(), sift_abi::HostRel::as_ptr),
            f,
        ))
    }
}
#[inline]
pub(crate) fn pg_cref<T>(
    rel: Option<&sift_abi::HostRel>,
    f: impl FnOnce() -> Result<*const T, sift_host::SiftError>,
) -> *const T {
    unsafe { crate::common::tbl_pg_cptr(rel.map_or(core::ptr::null_mut(), sift_abi::HostRel::as_ptr), f) }
}
#[inline]
pub(super) fn am_oid_is_derived(am: u32) -> bool {
    unsafe { crate::f2::leaf::sift_am_oid_is_derived(am) }
}
#[inline]
pub(super) fn rel_is_table(rel: &sift_abi::HostRel) -> bool {
    unsafe { crate::f2::leaf::sift_tbl_is_table(rel.as_ptr()) }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_table_am: sift_pg_base::FnTable<17> = sift_pg_base::FnTable([
    leaf::sift_tbl_detoast_slot_tuple as *const (),
    leaf::sift_tbl_read_rows as *const (),
    leaf::sift_tbl_slot_old_key as *const (),
    router::sift_tbl_is_f1_oid as *const (),
    router::sift_tbl_is_f2_oid as *const (),
    router::sift_tbl_open_verifiable as *const (),
    router::sift_tbl_ops_for_new as *const (),
    router::sift_tbl_ops_of_major as *const (),
    router::sift_tbl_require as *const (),
    utility::sift_concurrent_validation_arm as *const (),
    utility::sift_concurrent_validation_remember as *const (),
    utility::sift_concurrent_validation_start as *const (),
    utility::sift_tbl_track_reindex_build as *const (),
    vac::sift_tbl_f2_fold_col_deltas as *const (),
    wal::sift_tbl_check_publication as *const (),
    wal::sift_tbl_log_key as *const (),
    wal::sift_tbl_rmgr_active as *const (),
]);
