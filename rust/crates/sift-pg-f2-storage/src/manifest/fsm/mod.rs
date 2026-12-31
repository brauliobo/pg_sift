pub mod alloc;
pub mod check;
pub mod core;
pub mod entry;
pub mod lease;
pub mod rehome_coalesce;
pub mod release_guard;
pub mod repack;
pub mod rt;
pub mod rt_chain;
pub mod rt_lists;
pub mod rt_reclaim;
pub mod rt_release;
pub mod rt_slab;
pub mod rt_struct;
pub mod rt_sweep;
pub mod shrink;
pub mod slab_sweep;
pub mod tree;

/// A limit of the allocator, which a test can lower.
pub(crate) fn test_limit(name: &::core::ffi::CStr, normal: i64) -> i64 {
    // SAFETY: the name is a C string.
    crate::c::limit_of(name, normal)
}
