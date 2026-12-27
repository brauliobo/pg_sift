pub mod decl;
pub mod declaration;
mod ffi;
pub mod host_a2;
pub mod host_a3;
pub mod host_b2;
pub mod journal;
pub mod journal_guard;
pub mod journal_helpers;
pub mod make;
pub mod stale;
pub mod tramps;
#[unsafe(no_mangle)]
pub static sift_vtbl_col_scope: sift_pg_base::FnTable<26> = sift_pg_base::FnTable([
    journal::sift_rs_scope_probe_arm as *const ::core::ffi::c_void,
    journal::sift_rs_scope_probe_open_close as *const ::core::ffi::c_void,
    journal::sift_rs_sj_groups_evict_all as *const ::core::ffi::c_void,
    journal::sift_rs_sj_groups_evict_one as *const ::core::ffi::c_void,
    journal::sift_rs_sj_groups_fill as *const ::core::ffi::c_void,
    journal::sift_rs_sj_groups_oldest as *const ::core::ffi::c_void,
    tramps::sift_scope_changed as *const ::core::ffi::c_void,
    tramps::sift_scope_fact_oid as *const ::core::ffi::c_void,
    tramps::sift_scope_floor_stale as *const ::core::ffi::c_void,
    tramps::sift_scope_has_journal as *const ::core::ffi::c_void,
    tramps::sift_scope_hop_index as *const ::core::ffi::c_void,
    tramps::sift_scope_is_journal as *const ::core::ffi::c_void,
    tramps::sift_scope_journal_managed as *const ::core::ffi::c_void,
    tramps::sift_scope_journals_validate as *const ::core::ffi::c_void,
    tramps::sift_scope_relation_index as *const ::core::ffi::c_void,
    tramps::sift_scope_resolve as *const ::core::ffi::c_void,
    tramps::sift_scope_stale as *const ::core::ffi::c_void,
    tramps::sift_scope_stale_begin as *const ::core::ffi::c_void,
    tramps::sift_scope_stale_end as *const ::core::ffi::c_void,
    tramps::sift_scope_stamp_key as *const ::core::ffi::c_void,
    tramps::sift_scope_stamp_key_of as *const ::core::ffi::c_void,
    tramps::sift_scope_start as *const ::core::ffi::c_void,
    tramps::sift_scope_take as *const ::core::ffi::c_void,
    tramps::sift_scope_time_leaf as *const ::core::ffi::c_void,
    tramps::sift_scope_users as *const ::core::ffi::c_void,
    tramps::sift_scope_vouch as *const ::core::ffi::c_void,
]);
