use crate::cube::abi::pg::SiftF2aPgArgs;
use core::ffi::c_void;
unsafe extern "C" {
    fn sift_pg_cube_read_f2a_phase_visit(n_0: u32);
    fn sift_pg_cube_read_memory_context_switch_to(p_0: *mut c_void, p_1: *mut *mut c_void);
    fn sift_pg_cube_read_quiet(
        p_0: *mut c_void,
        i_0: *mut i64,
        n_0: *mut u32,
        n_1: *mut u32,
        b_0: *mut bool,
        b_1: *mut bool,
        b_2: *mut bool,
        b_3: bool,
    );
    fn sift_pg_cube_read_hdr(p_0: *mut c_void, p_1: *mut *mut c_void, n_1: *mut u32);
    fn sift_pg_cube_read_meta_excl_covered(p_0: *mut c_void, b_0: *mut bool);
    fn sift_pg_cube_read_debug(p_0: *mut c_void);
    fn sift_pg_cube_read_pool_usage(p_0: *mut c_void, i_0: *mut i64, u_0: *mut u64);
    fn sift_pg_cube_read_emit_usage(
        p_0: *mut c_void,
        i_0: *mut i64,
        u_0: *mut u64,
        u_1: *mut u64,
        u_2: *mut u64,
        b_0: *mut bool,
        b_1: *mut bool,
    );
    fn sift_pg_cube_read_sparse_drop();
    fn sift_pg_cube_read_slot_hit();
    fn sift_pg_cube_read_fanout_folds(u_0: u64);
    fn sift_pg_cube_read_membership_spills(u_0: u64);
    fn sift_pg_cube_read_internal_rebuild(p_0: *mut c_void, p_1: *mut c_void);
    fn sift_pg_cube_read_posting_stats(p_0: *mut c_void, u_0: u64, u_1: u64, u_2: u64, u_3: u64);
    fn sift_pg_cube_read_before_evict(p_0: *mut c_void, u_0: u64);
    fn sift_pg_cube_read_rebuild_reason(p_0: *mut c_void, p_1: *mut c_void);
    fn sift_pg_cube_read_scope_spill_init_blk(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        n_1: u32,
        n_2: u32,
    );
    fn sift_pg_cube_read_scope_spill_free(p_0: *mut c_void);
    fn sift_pg_cube_read_fn(p_0: *mut c_void, p_1: *mut c_void);
    fn sift_pg_cube_read_limit_or(u_0: *mut u64);
    fn sift_pg_cube_read_limit(u_0: *mut u64);
    fn sift_pg_cube_read_scope_inline_pool_cap(u_0: *mut u64);
    fn sift_pg_cube_read_mem_par_budget(
        u_0: u64,
        u_1: u64,
        u_2: *mut u64,
        u_3: *mut u64,
        n_1: u32,
        n_2: u32,
    );
    fn sift_pg_cube_read_memory_context_get_parent(p_0: *mut c_void, p_1: *mut *mut c_void);
    fn sift_pg_cube_read_lengthof(p_0: *mut *mut c_void, n_0: u32);
    fn sift_pg_cube_read_buffile_close_unwind(p_0: *mut c_void);
}
#[inline]
pub(super) fn invoke(op: u32, a: &mut SiftF2aPgArgs) {
    // SAFETY: each host call borrows only the indicated fields for its duration.
    unsafe {
        match op {
            0 => sift_pg_cube_read_f2a_phase_visit(a.n[0]),
            1 => sift_pg_cube_read_memory_context_switch_to(a.p[0], &raw mut a.p[1]),
            3 => sift_pg_cube_read_quiet(
                a.p[0],
                &raw mut a.i[0],
                &raw mut a.n[0],
                &raw mut a.n[1],
                &raw mut a.b[0],
                &raw mut a.b[1],
                &raw mut a.b[2],
                a.b[3],
            ),
            5 => match a.n[0] {
                0 => sift_pg_cube_read_hdr(a.p[0], &raw mut a.p[1], &raw mut a.n[1]),
                _ => sift_pg_cube_read_meta_excl_covered(a.p[0], &raw mut a.b[0]),
            },
            6 => match a.n[0] {
                0 => sift_pg_cube_read_debug(a.p[0]),
                1 => sift_pg_cube_read_pool_usage(a.p[0], &raw mut a.i[0], &raw mut a.u[0]),
                2 => sift_pg_cube_read_emit_usage(
                    a.p[0],
                    &raw mut a.i[0],
                    &raw mut a.u[0],
                    &raw mut a.u[1],
                    &raw mut a.u[2],
                    &raw mut a.b[0],
                    &raw mut a.b[1],
                ),
                3 => sift_pg_cube_read_sparse_drop(),
                4 => sift_pg_cube_read_slot_hit(),
                5 => sift_pg_cube_read_fanout_folds(a.u[0]),
                6 => sift_pg_cube_read_membership_spills(a.u[0]),
                9 => sift_pg_cube_read_internal_rebuild(a.p[0], a.p[1]),
                10 => sift_pg_cube_read_posting_stats(a.p[0], a.u[0], a.u[1], a.u[2], a.u[3]),
                11 => sift_pg_cube_read_before_evict(a.p[0], a.u[0]),
                12 => sift_pg_cube_read_rebuild_reason(a.p[0], a.p[1]),
                _ => (),
            },
            7 => match a.n[0] {
                0 => sift_pg_cube_read_scope_spill_init_blk(a.p[0], a.p[1], a.p[2], a.n[1], a.n[2]),
                1 => sift_pg_cube_read_scope_spill_free(a.p[0]),
                _ => sift_pg_cube_read_fn(a.p[0], a.p[1]),
            },
            8 => match a.n[0] {
                0 => sift_pg_cube_read_limit_or(&raw mut a.u[0]),
                1 => sift_pg_cube_read_limit(&raw mut a.u[0]),
                2 => sift_pg_cube_read_scope_inline_pool_cap(&raw mut a.u[0]),
                3 => sift_pg_cube_read_mem_par_budget(
                    a.u[0],
                    a.u[1],
                    &raw mut a.u[2],
                    &raw mut a.u[3],
                    a.n[1],
                    a.n[2],
                ),
                5 => sift_pg_cube_read_memory_context_get_parent(a.p[0], &raw mut a.p[1]),
                _ => (),
            },
            11 => sift_pg_cube_read_lengthof(&raw mut a.p[0], a.n[0]),
            12 => sift_pg_cube_read_buffile_close_unwind(a.p[0]),
            _ => (),
        }
    }
}
