pub mod abi;
pub mod entry;
pub(crate) mod iter;
pub mod journal;
pub mod ops;
pub mod page_access;
pub mod rewrite;
pub(crate) mod runs;
pub mod runtime;
pub mod shims;
pub mod tomb;
pub mod verdict;
pub mod write;
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_tomb: sift_pg_base::FnTable<21> = sift_pg_base::FnTable([
    entry::sift_lane_blocks as *const (),
    entry::sift_lane_extents as *const (),
    entry::sift_lane_rotate as *const (),
    entry::sift_tomb_walk_begin as *const (),
    entry::sift_tomb_walk_end as *const (),
    entry::sift_tomb_walk_next_rec as *const (),
    entry::sift_xid_state as *const (),
    page_access::sift_tomb_append as *const (),
    page_access::sift_tomb_append_many as *const (),
    page_access::sift_tomb_edit as *const (),
    page_access::sift_tomb_entries as *const (),
    page_access::sift_tomb_init as *const (),
    page_access::sift_tomb_new_segment as *const (),
    page_access::sift_tomb_prepare_update as *const (),
    page_access::sift_tomb_release_update as *const (),
    page_access::sift_tomb_set_chan as *const (),
    page_access::sift_tomb_set_keys as *const (),
    runtime::sift_tomb_find_seg as *const (),
    runtime::sift_tomb_forget as *const (),
    write::sift_tomb_rewrite as *const (),
    write::sift_tomb_rewrite_dv as *const (),
]);
