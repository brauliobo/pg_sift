pub mod abi;
pub mod entry;
pub mod iter;
pub mod journal;
pub mod ops;
pub mod page_access;
pub mod rewrite;
pub mod runtime;
pub mod shims;
pub mod tomb;
pub mod verdict;
pub mod write;
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_tomb: sift_pg_base::FnTable<34> = sift_pg_base::FnTable([
    entry::sift_lane_blocks as *const ::core::ffi::c_void,
    entry::sift_lane_bulkdelete as *const ::core::ffi::c_void,
    entry::sift_lane_extents as *const ::core::ffi::c_void,
    entry::sift_lane_iter_init as *const ::core::ffi::c_void,
    entry::sift_lane_iter_next as *const ::core::ffi::c_void,
    entry::sift_lane_rotate as *const ::core::ffi::c_void,
    entry::sift_tomb_each_begin as *const ::core::ffi::c_void,
    entry::sift_tomb_each_next as *const ::core::ffi::c_void,
    entry::sift_tomb_key_begin as *const ::core::ffi::c_void,
    entry::sift_tomb_key_next as *const ::core::ffi::c_void,
    entry::sift_tomb_sync_all as *const ::core::ffi::c_void,
    entry::sift_tomb_verdict as *const ::core::ffi::c_void,
    entry::sift_tomb_walk_begin as *const ::core::ffi::c_void,
    entry::sift_tomb_walk_next as *const ::core::ffi::c_void,
    entry::sift_tomb_walk_next_rec as *const ::core::ffi::c_void,
    entry::sift_xid_state as *const ::core::ffi::c_void,
    iter::sift_tomb_each_end as *const ::core::ffi::c_void,
    iter::sift_tomb_key_end as *const ::core::ffi::c_void,
    iter::sift_tomb_walk_end as *const ::core::ffi::c_void,
    page_access::sift_tomb_append as *const ::core::ffi::c_void,
    page_access::sift_tomb_append_many as *const ::core::ffi::c_void,
    page_access::sift_tomb_edit as *const ::core::ffi::c_void,
    page_access::sift_tomb_entries as *const ::core::ffi::c_void,
    page_access::sift_tomb_init as *const ::core::ffi::c_void,
    page_access::sift_tomb_new_segment as *const ::core::ffi::c_void,
    page_access::sift_tomb_prepare_update as *const ::core::ffi::c_void,
    page_access::sift_tomb_release_update as *const ::core::ffi::c_void,
    page_access::sift_tomb_set_chan as *const ::core::ffi::c_void,
    page_access::sift_tomb_set_format as *const ::core::ffi::c_void,
    page_access::sift_tomb_set_keys as *const ::core::ffi::c_void,
    runtime::sift_tomb_find_seg as *const ::core::ffi::c_void,
    runtime::sift_tomb_forget as *const ::core::ffi::c_void,
    write::sift_tomb_rewrite as *const ::core::ffi::c_void,
    write::sift_tomb_rewrite_dv as *const ::core::ffi::c_void,
]);
