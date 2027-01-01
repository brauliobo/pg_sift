use core::ffi::c_void;
unsafe extern "C" {
    #[cfg(feature = "testing")]
    pub(crate) fn sift_pg_cube_read_debug(p_0: *const core::ffi::c_char);
}
sift_pg_base::pg_extern! {
    pub(crate) fn sift_pg_cube_read_f2a_phase_visit(n_0: u32);
    pub(crate) fn sift_pg_cube_read_internal_rebuild(p_0: *mut c_void, p_1: *mut c_void);
    pub(crate) fn sift_pg_cube_read_limit_or(u_0: *mut u64);
    pub(crate) fn sift_pg_cube_read_spill_block(n_0: *mut u32);
    pub(crate) fn sift_pg_cube_read_limit(u_0: *mut u64);
    pub(crate) fn sift_pg_cube_read_scope_inline_pool_cap(u_0: *mut u64);
    pub(crate) fn sift_pg_cube_read_mem_par_budget(u_0: u64, u_1: u64, u_2: *mut u64, u_3: *mut u64, n_1: u32, n_2: u32);
    pub(crate) fn sift_pg_cube_read_buffile_close_unwind(p_0: *mut c_void);
}
