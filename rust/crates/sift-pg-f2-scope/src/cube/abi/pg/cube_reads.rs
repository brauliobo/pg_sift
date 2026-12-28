use core::ffi::c_void;
unsafe extern "C" {
    #[cfg(feature = "testing")]
    pub(crate) fn sift_pg_cube_read_debug(p_0: *mut core::ffi::c_char);
    #[cfg(feature = "testing")]
    pub(crate) fn sift_pg_cube_read_pool_usage(p_0: *mut c_void, i_0: *mut i64, u_0: *mut u64);
    #[cfg(feature = "testing")]
    pub(crate) fn sift_pg_cube_read_emit_usage(
        p_0: *mut c_void,
        i_0: *mut i64,
        u_0: *mut u64,
        u_1: *mut u64,
        u_2: *mut u64,
        b_0: *mut bool,
        b_1: *mut bool,
    );
}
sift_pg_base::pg_extern! {
    pub(crate) fn sift_pg_cube_read_f2a_phase_visit(n_0: u32);
    pub(crate) fn sift_pg_cube_read_quiet(p_0: *mut c_void, i_0: *mut i64, n_0: *mut u32, n_1: *mut u32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool, b_3: bool);
    pub(crate) fn sift_pg_cube_read_hdr(p_0: *mut c_void, p_1: *mut *mut c_void, n_1: *mut u32);
    pub(crate) fn sift_pg_cube_read_meta_excl_covered(p_0: *mut c_void, b_0: *mut bool);
    pub(crate) fn sift_pg_cube_read_sparse_drop();
    pub(crate) fn sift_pg_cube_read_slot_hit();
    pub(crate) fn sift_pg_cube_read_fanout_folds(u_0: u64);
    pub(crate) fn sift_pg_cube_read_membership_spills(u_0: u64);
    pub(crate) fn sift_pg_cube_read_internal_rebuild(p_0: *mut c_void, p_1: *mut c_void);
    pub(crate) fn sift_pg_cube_read_posting_stats(p_0: *mut c_void, u_0: u64, u_1: u64, u_2: u64, u_3: u64);
    pub(crate) fn sift_pg_cube_read_before_evict(p_0: *mut c_void, u_0: u64);
    pub(crate) fn sift_pg_cube_read_rebuild_reason(p_0: *mut c_void, p_1: *mut c_void);
    pub(crate) fn sift_pg_cube_read_scope_spill_init_blk(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void, n_1: u32, n_2: u32);
    pub(crate) fn sift_pg_cube_read_scope_spill_free(p_0: *mut c_void);
    pub(crate) fn sift_pg_cube_read_fn(p_0: *mut c_void, p_1: *mut c_void);
    pub(crate) fn sift_pg_cube_read_limit_or(u_0: *mut u64);
    pub(crate) fn sift_pg_cube_read_limit(u_0: *mut u64);
    pub(crate) fn sift_pg_cube_read_scope_inline_pool_cap(u_0: *mut u64);
    pub(crate) fn sift_pg_cube_read_mem_par_budget(u_0: u64, u_1: u64, u_2: *mut u64, u_3: *mut u64, n_1: u32, n_2: u32);
    pub(crate) fn sift_pg_cube_read_memory_context_get_parent(p_0: *mut c_void, p_1: *mut *mut c_void);
    pub(crate) fn sift_pg_cube_read_lengthof(p_0: *mut *mut c_void, n_0: u32);
    pub(crate) fn sift_pg_cube_read_buffile_close_unwind(p_0: *mut c_void);
}
