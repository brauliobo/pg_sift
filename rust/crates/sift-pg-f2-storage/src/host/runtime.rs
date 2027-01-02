use core::ffi::{CStr, c_char, c_int, c_void};
use sift_abi::HostMemCtx;
use sift_abi::handles::SiftCc;
use sift_pg_base::abi::shared_types::SiftCacheLru;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg::{StringInfoData, XLogReaderState};
type SiftDsmInitFn = unsafe extern "C" fn(*mut c_void, *mut c_void);
#[derive(Debug)]
pub struct StorageRuntimeHost {
    pub sift_shm_manifest_invalidate: sift_pg_base::host_type!(c_unsafe, (*const sift_shm::RelFileLocator), ()),
    pub sift_cc_close: sift_pg_base::host_type!(c_unsafe, (*mut SiftCc), ()),
    pub sift_cc_rs_handle: unsafe fn(Option<&SiftCc>) -> Option<&crate::storage::codec::core::RsCcHandle>,
    pub sift_dsm_join: sift_pg_base::host_type!(c_unsafe, (*const c_char, usize, SiftDsmInitFn), *mut c_void),
    pub core_tranche_new: fn(&CStr) -> c_int,
    pub core_tranche_register: fn(c_int, &CStr),
    pub sift_cache_lru_context: extern "C" fn(Option<&mut SiftCacheLru>) -> *mut HostMemCtx,
    pub sift_cache_free: sift_pg_base::host_type!(c_unsafe, (*mut c_void), ()),
    pub sift_maint_rel_claimed: extern "C" fn(u32) -> bool,
    pub sift_inspect_lock_busy: sift_pg_base::host_type!(c_unsafe, (*const c_void, c_int), bool),
    pub sift_fsm_struct_reuse_redo: sift_pg_base::host_type!(c_unsafe, (*mut c_void), ()),
    pub sift_col_delta_append_redo: extern "C" fn(Option<PgRef<'_, XLogReaderState>>),
    pub sift_col_delta_append_desc:
        extern "C" fn(Option<PgRef<'_, StringInfoData>>, Option<PgRef<'_, XLogReaderState>>),
}
