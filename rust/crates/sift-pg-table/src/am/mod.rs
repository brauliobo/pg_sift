pub mod col_opts;
#[cfg(feature = "host-pg")]
pub mod dml_leaves;
#[cfg(feature = "host-pg")]
pub mod dml_pg;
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
pub(crate) fn pg_ref<T>(
    rel: Option<&sift_abi::HostRel>,
    f: impl FnOnce() -> Result<*mut T, sift_host::SiftError>,
) -> Option<sift_pg_base::pg::borrow::PgRef<'static, T>> {
    unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::common::tbl_pg_ptr(rel, f)) }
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

crate::pg_safe_fns! {
    pub(crate) pg_void(rel: Option<&sift_abi::HostRel>, f: impl FnOnce() -> Result<(), sift_host::SiftError>) => crate::common::tbl_pg_void(rel, f);
    pub(crate) pg_val<T: Default>(rel: Option<&sift_abi::HostRel>,
    f: impl FnOnce() -> Result<T, sift_host::SiftError>,
) -> T => crate::common::tbl_pg_val(rel, f);
    pub(crate) pg_cref<T>(rel: Option<&sift_abi::HostRel>,
    f: impl FnOnce() -> Result<*const T, sift_host::SiftError>,
) -> *const T => crate::common::tbl_pg_cptr(rel, f);
    pub(super) am_oid_is_derived(am: u32) -> bool => crate::f2::leaf::sift_am_oid_is_derived(am);
    pub(super) rel_is_table(rel: &sift_abi::HostRel) -> bool => crate::f2::leaf::sift_tbl_is_table(rel.as_ptr());
}
pub(crate) fn scan_pg_val<T: Default>(
    scan: &mut sift_abi::HostScan,
    f: impl FnOnce(&mut sift_abi::HostScan) -> Result<T, sift_host::SiftError>,
) -> T {
    let rel = crate::leaf::aux::scan_rel(scan).as_ptr();
    unsafe { crate::common::tbl_pg_val(rel.as_ref(), || f(scan)) }
}
pub(crate) fn scan_pg_void(
    scan: &mut sift_abi::HostScan,
    f: impl FnOnce(&mut sift_abi::HostScan) -> Result<(), sift_host::SiftError>,
) {
    let rel = crate::leaf::aux::scan_rel(scan).as_ptr();
    unsafe { crate::common::tbl_pg_void(rel.as_ref(), || f(scan)) }
}
