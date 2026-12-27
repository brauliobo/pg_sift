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
pub static sift_vtbl_f2_storage_storage_root: sift_pg_base::FnTable<33> = sift_pg_base::FnTable([
    api::sift_alp_put as *const ::core::ffi::c_void,
    api::sift_dyn_builder_add_jsonb as *const ::core::ffi::c_void,
    api::sift_dyn_builder_put_jbv as *const ::core::ffi::c_void,
    api::sift_dyn_builder_put_raw_json as *const ::core::ffi::c_void,
    api::sift_dyn_serialize_zones as *const ::core::ffi::c_void,
    entry::sift_f2_key_trusted_gen as *const ::core::ffi::c_void,
    entry::sift_f2_pending_index_head as *const ::core::ffi::c_void,
    entry::sift_f2_spec_key_sig as *const ::core::ffi::c_void,
    entry::sift_f2_staged_index as *const ::core::ffi::c_void,
    entry::sift_mf_write_image as *const ::core::ffi::c_void,
    scope_api::sift_chunk_put_tids as *const ::core::ffi::c_void,
    scope_api::sift_chunk_tids_head as *const ::core::ffi::c_void,
    scope_api::sift_opt_stream_verify_v2 as *const ::core::ffi::c_void,
    scope_api::sift_prefix_get_head as *const ::core::ffi::c_void,
    scope_api::sift_prefix_put_head as *const ::core::ffi::c_void,
    scope_api::sift_skip_join as *const ::core::ffi::c_void,
    scope_api::sift_slc_read_dict as *const ::core::ffi::c_void,
    scope_api::sift_slc_read_header as *const ::core::ffi::c_void,
    scope_api::sift_slc_read_key as *const ::core::ffi::c_void,
    trampolines::sift_f2_pin_daymask as *const ::core::ffi::c_void,
    trampolines::sift_f2_pin_exc as *const ::core::ffi::c_void,
    trampolines::sift_f2_pin_point as *const ::core::ffi::c_void,
    trampolines::sift_f2_pin_range_zone as *const ::core::ffi::c_void,
    trampolines::sift_f2_pin_zones as *const ::core::ffi::c_void,
    trampolines::sift_f2_scan_pin as *const ::core::ffi::c_void,
    trampolines::sift_part_inserts_visible as *const ::core::ffi::c_void,
    trampolines::sift_part_prefer_extents as *const ::core::ffi::c_void,
    trampolines::sift_part_release_preferred as *const ::core::ffi::c_void,
    trampolines::sift_part_try_seal as *const ::core::ffi::c_void,
    view::sift_f2_decode_keyp as *const ::core::ffi::c_void,
    view::sift_f2_decode_payloads as *const ::core::ffi::c_void,
    view::sift_f2_rowbuf_view as *const ::core::ffi::c_void,
    view::sift_f2_view_numeric_exception as *const ::core::ffi::c_void,
]);
