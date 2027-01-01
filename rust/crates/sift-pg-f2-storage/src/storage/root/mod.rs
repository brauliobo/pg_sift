use core::ffi::c_void;

#[derive(Debug, Clone, Copy, Default)]
pub struct HostCallback {
    function: *const c_void,
    argument: *mut c_void,
}

impl HostCallback {
    pub unsafe fn from_raw(function: *const c_void, argument: *mut c_void) -> Self {
        Self { function, argument }
    }
}

pub mod api;
pub mod cache;
pub mod check;
pub mod dml;
pub mod entry;
pub mod host;
pub mod journal;
mod leaf;
pub mod maint;
pub mod ops;
pub mod pg_prims;
pub mod plan;
pub mod rel;
pub mod scan;
pub mod scope_api;
pub mod stor;
pub mod tail;
pub mod trampolines;
pub mod view;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_root: sift_pg_base::FnTable<15> = sift_pg_base::FnTable([
    api::sift_alp_put as *const (),
    entry::sift_f2_key_trusted_gen as *const (),
    entry::sift_f2_pending_index_head as *const (),
    entry::sift_f2_spec_key_sig as *const (),
    scope_api::sift_chunk_put_tids as *const (),
    scope_api::sift_chunk_tids_head as *const (),
    scope_api::sift_prefix_get_head as *const (),
    scope_api::sift_prefix_put_head as *const (),
    scope_api::sift_skip_join as *const (),
    trampolines::sift_f2_pin_exc as *const (),
    trampolines::sift_f2_pin_range_zone as *const (),
    trampolines::sift_f2_scan_pin as *const (),
    trampolines::sift_part_prefer_extents as *const (),
    trampolines::sift_part_release_preferred as *const (),
    view::sift_f2_view_numeric_exception as *const (),
]);

pub(super) unsafe fn required_cstr<'a>(
    value: *const core::ffi::c_char,
) -> Result<&'a core::ffi::CStr, sift_host::SiftError> {
    if value.is_null() {
        return Err(sift_host::SiftError::invariant("missing storage text"));
    }
    Ok(unsafe { core::ffi::CStr::from_ptr(value) })
}
