use core::ffi::c_void;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct HostCallback {
    pub function: *const c_void,
    pub argument: *mut c_void,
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
pub static sift_vtbl_f2_storage_storage_root: sift_pg_base::FnTable<14> = sift_pg_base::FnTable([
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

pub(crate) fn root_call(rel: &sift_abi::HostRel, f: impl FnOnce() -> Result<(), sift_host::SiftError>) {
    unsafe { sift_pg_base::pg::frame::pg_result(rel.as_ptr(), f) };
}

pub(crate) fn root_call_out<T>(
    rel: &sift_abi::HostRel,
    default: T,
    f: impl FnOnce() -> Result<T, sift_host::SiftError>,
) -> T {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), default, |out| {
            *out = f()?;
            Ok(())
        })
    }
}

pub(crate) fn root_global_call(f: impl FnOnce() -> Result<(), sift_host::SiftError>) {
    unsafe { sift_pg_base::pg::frame::global::result(f) };
}

pub(crate) fn root_global_call_out<T>(default: T, f: impl FnOnce() -> Result<T, sift_host::SiftError>) -> T {
    unsafe {
        sift_pg_base::pg::frame::global::result_out(default, |out| {
            *out = f()?;
            Ok(())
        })
    }
}

pub(super) fn required_cstr<'a>(
    value: Option<sift_pg_base::pg::borrow::PgRef<'a, core::ffi::c_char>>,
) -> Result<&'a core::ffi::CStr, sift_host::SiftError> {
    let value = value.ok_or_else(|| sift_host::SiftError::invariant("missing storage text"))?;
    Ok(unsafe { core::ffi::CStr::from_ptr(value.as_ptr()) })
}
