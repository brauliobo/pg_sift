use super::SiftF2aPgArgs;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    fn sift_pg_cube_scope_bytes_read(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_bytes_view(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut *mut c_void,
        u_0: u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_write(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_write_pad(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_cube_value(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_palloc0(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut *mut c_void,
        u_0: u64,
        n_0: u32,
        n_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_member_at(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        n_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_ordinal_at(
        p_0: *mut c_void,
        u_0: u64,
        n_2: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_key_at(
        p_0: *mut c_void,
        i_0: *mut i64,
        n_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_lower_bound(
        p_0: *mut c_void,
        i_0: i64,
        n_2: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_lookup_member(
        p_0: *mut c_void,
        i_0: i64,
        u_0: *mut u64,
        u_1: *mut u64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_range_hits(
        p_0: *mut c_void,
        i_0: i64,
        i_1: i64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_close(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_cube_write_pck2(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_materialize(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scan_range(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_0: i64,
        i_1: i64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_index_check(n_0: u32, n_1: u32, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_cube_scope_root_at(
        p_0: *mut c_void,
        p_1: *mut c_void,
        n_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_node_at(
        p_0: *mut c_void,
        p_1: *mut c_void,
        n_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_part_at(
        p_0: *mut c_void,
        p_1: *mut c_void,
        n_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_mem_allocset_create(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_mem_allocset_exact_create(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_slab_context_create(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_opt_dir_read_footer(
        p_0: *mut c_void,
        p_1: *mut c_void,
        n_1: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_opt_stream_verify_ranges(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        u_1: *mut u64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_v3_key_is_part_local(
        p_0: *mut c_void,
        n_1: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_meta_fit(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_memory_context_switch_to(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        n_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_memory_context_switch_to_12_1(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        n_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_memory_context_switch_to_12_2(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        n_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_memory_context_switch_to_12_3(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        n_1: u32,
        n_2: *mut u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_memory_context_switch_to_12_4(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        n_1: u32,
        n_2: *mut u32,
        n_3: u32,
        n_4: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_memory_context_switch_to_12_5(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        n_1: u32,
        n_2: u32,
        n_3: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_memory_context_switch_to_12_6(
        p_0: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        n_1: u32,
        n_2: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_added_cube(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        i_0: i64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_dead_count(
        p_0: *mut c_void,
        p_1: *mut c_void,
        n_1: u32,
        n_2: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_granule_rows(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        n_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_members_cubes(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        n_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_old_owns(
        p_0: *mut c_void,
        i_0: i64,
        i_1: i64,
        b_0: *mut bool,
        b_1: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_owns(
        p_0: *mut c_void,
        i_0: i64,
        i_1: i64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_part_dirty(
        p_0: *mut c_void,
        u_0: u64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_strides(
        p_0: *mut c_void,
        p_1: *mut c_void,
        n_1: u32,
        n_2: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_live(
        p_0: *mut c_void,
        n_1: u32,
        n_2: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_ring_zone(
        p_0: *mut c_void,
        i_0: *mut i64,
        i_1: *mut i64,
        n_1: u32,
        n_2: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scan_ring(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_0: i64,
        i_1: i64,
        i_2: i64,
        n_1: u32,
        n_2: u32,
        n_3: *mut u32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scan_stride(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_0: i64,
        n_1: u32,
        n_2: u32,
        n_3: *mut u32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_dead_rows(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        n_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_granule_cube(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        i_0: i64,
        n_1: u32,
        b_0: *mut bool,
        b_1: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_gone_cube(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_0: i64,
        i_1: i64,
        n_2: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_any_dirty(
        p_0: *mut c_void,
        b_0: *mut bool,
        b_1: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_added_months(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_0: i64,
        n_2: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_spill_append(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_spill_read(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_spill_seek(
        p_0: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_spill_seal(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_cube_scope_spill_window(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        n_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_spill_read_block(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        n_1: u32,
        n_2: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_read(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_nblks(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        u_0: *mut u64,
        n_1: *mut u32,
        n_2: *mut u32,
        n_3: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_check_for_interrupts(err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_cube_value_15_0(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_fn(
        p_0: *mut c_void,
        i_0: i64,
        i_1: i64,
        u_0: u64,
        n_1: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_sift_scope_gran_ref(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_sift_mpost_hit_cb(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_0: i64,
        n_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_sift_pair_diff_cb(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_0: i64,
        i_1: i64,
        u_0: u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_value_15_5(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_0: i64,
        i_1: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_sift_f2_gate(err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_cube_colz_require(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_cube_sift_scope_merge_keys_fn(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_sift_scope_merge_months_fn(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_range_done(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_cube_await_ranges(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_cube_borrow(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        u_1: u64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_write(p_0: *mut c_void, p_1: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_cube_write_owners(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_rebuild_cost(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        u_1: u64,
        n_1: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_par_merge_stitch_hook(
        p_0: *mut c_void,
        n_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_map_meas_read(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_base_bins_read(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_list_meas_read(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_map_meas_write(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_mm_any(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_list_meas_write(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_opt_writers_emit_v2(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_slc_merge(
        p_0: *mut c_void,
        p_1: *mut c_void,
        n_1: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_pair_iter_next(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_pair_iter_close(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_cube_pck2_walk_touched(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        n_1: u32,
        n_2: u32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_handoff_finish(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_handoff_reader_open(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_handoff_read(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_buf_file_delete_file_set(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_api_check_desc(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut *mut c_void,
        p_3: *mut *mut c_void,
        n_1: *mut u32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_rel_must_exist(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut *mut c_void,
        p_3: *mut *mut c_void,
        p_4: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_col_meta_read(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        n_1: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_part_open(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        u_1: *mut u64,
        u_2: *mut u64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_scope_specs(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        i_0: i64,
        u_0: u64,
        u_1: u64,
        u_2: u64,
        b_0: bool,
        b_1: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_cube_horizon_vacuum_read_end(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
sift_pg_base::pg_leaf_calls! {
    fn invoke(op, a: SiftF2aPgArgs, err) match (op, a.n[0]);
        (1, _) => sift_pg_cube_scope_bytes_read(p[0], p[1], u[0], u[1]),
        (2, _) => sift_pg_cube_scope_bytes_view(p[0], p[1], p[2] out, u[0], u[1]),
        (3, _) => sift_pg_cube_scope_write(p[0], p[1], u[0]),
        (4, _) => sift_pg_cube_scope_write_pad(p[0]),
        (5, _) => sift_pg_cube_value(p[0], p[1], u[0], b[0] out),
        (6, _) => sift_pg_cube_palloc0(p[0], p[1], p[2] out, u[0], n[0], n[1]),
        (7, 0) => sift_pg_cube_member_at(p[0], p[1] out, n[1]),
        (7, 1) => sift_pg_cube_ordinal_at(p[0], u[0], n[2] out),
        (7, 2) => sift_pg_cube_key_at(p[0], i[0] out, n[1]),
        (7, 3) => sift_pg_cube_lower_bound(p[0], i[0], n[2] out),
        (7, 4) => sift_pg_cube_lookup_member(p[0], i[0], u[0] out, u[1] out, b[0] out),
        (7, 5) => sift_pg_cube_range_hits(p[0], i[0], i[1], b[0] out),
        (7, 6) => sift_pg_cube_close(p[0]),
        (7, 7) => sift_pg_cube_write_pck2(p[0], p[1], b[0] out),
        (7, 8) => sift_pg_cube_materialize(p[0], p[1] out),
        (7, 9) => sift_pg_cube_scan_range(p[0], p[1], i[0], i[1], b[0] out),
        (8, _) => sift_pg_cube_scope_index_check(n[0], n[1]),
        (9, 0) => sift_pg_cube_scope_root_at(p[0], p[1], n[1]),
        (9, 1) => sift_pg_cube_scope_node_at(p[0], p[1], n[1]),
        (9, _) => sift_pg_cube_scope_part_at(p[0], p[1], n[1]),
        (10, 0) => sift_pg_cube_mem_allocset_create(p[0], p[1], p[2] out),
        (10, 1) => sift_pg_cube_mem_allocset_exact_create(p[0], p[1], p[2] out),
        (10, _) => sift_pg_cube_slab_context_create(p[0], p[1], p[2] out, u[0]),
        (11, 0) => sift_pg_cube_opt_dir_read_footer(p[0], p[1], n[1], b[0] out),
        (11, 1) => sift_pg_cube_opt_stream_verify_ranges(p[0], p[1], u[0], u[1] out, b[0] out),
        (11, 2) => sift_pg_cube_v3_key_is_part_local(p[0], n[1], b[0] out),
        (11, 9) => sift_pg_cube_scope_meta_fit(p[0], p[1]),
        (12, 0) => sift_pg_cube_memory_context_switch_to(p[0], p[1], p[2], n[1]),
        (12, 1) => sift_pg_cube_memory_context_switch_to_12_1(p[0], p[1], p[2], n[1]),
        (12, 2) => sift_pg_cube_memory_context_switch_to_12_2(p[0], p[1], p[2], p[3], n[1]),
        (12, 3) => sift_pg_cube_memory_context_switch_to_12_3(p[0], p[1], p[2], n[1], n[2] out, b[0] out),
        (12, 4) => sift_pg_cube_memory_context_switch_to_12_4(p[0], p[1], p[2], n[1], n[2] out, n[3], n[4]),
        (12, 5) => sift_pg_cube_memory_context_switch_to_12_5(p[0], p[1], p[2], p[3], n[1], n[2], n[3], b[0] out),
        (12, 6) => sift_pg_cube_memory_context_switch_to_12_6(p[0], p[2], p[3], n[1], n[2], b[0] out),
        (13, 0) => sift_pg_cube_added_cube(p[0], p[1], p[2], i[0], b[0] out),
        (13, 1) => sift_pg_cube_dead_count(p[0], p[1], n[1], n[2] out),
        (13, 2) => sift_pg_cube_granule_rows(p[0], p[1], p[2], p[3], n[1]),
        (13, 3) => sift_pg_cube_members_cubes(p[0], p[1], p[2], p[3], p[4], n[1]),
        (13, 4) => sift_pg_cube_old_owns(p[0], i[0], i[1], b[0] out, b[1] out),
        (13, 5) => sift_pg_cube_owns(p[0], i[0], i[1], b[0] out),
        (13, 6) => sift_pg_cube_part_dirty(p[0], u[0], b[0] out),
        (13, 7) => sift_pg_cube_strides(p[0], p[1], n[1], n[2] out),
        (13, 8) => sift_pg_cube_live(p[0], n[1], n[2], b[0] out),
        (13, 9) => sift_pg_cube_ring_zone(p[0], i[0] out, i[1] out, n[1], n[2], b[0] out),
        (13, 10) => sift_pg_cube_scan_ring(p[0], p[1], i[0], i[1], i[2], n[1], n[2], n[3] out, b[0]),
        (13, 11) => sift_pg_cube_scan_stride(p[0], p[1], i[0], n[1], n[2], n[3] out, b[0]),
        (13, 12) => sift_pg_cube_dead_rows(p[0], p[1], p[2], n[1]),
        (13, 13) => sift_pg_cube_granule_cube(p[0], p[1], p[2], i[0], n[1], b[0] out, b[1] out),
        (13, 14) => sift_pg_cube_gone_cube(p[0], p[1], i[0], i[1], n[2] out),
        (13, 15) => sift_pg_cube_any_dirty(p[0], b[0] out, b[1] out),
        (13, 16) => sift_pg_cube_added_months(p[0], p[1], i[0], n[2] out),
        (14, 0) => sift_pg_cube_scope_spill_append(p[0], p[1], u[0]),
        (14, 1) => sift_pg_cube_scope_spill_read(p[0], p[1], u[0], u[1]),
        (14, 2) => sift_pg_cube_scope_spill_seek(p[0], u[0]),
        (14, 3) => sift_pg_cube_scope_spill_seal(p[0]),
        (14, 4) => sift_pg_cube_scope_spill_window(p[0], p[1], p[2], n[1]),
        (14, 5) => sift_pg_cube_scope_spill_read_block(p[0], p[1], p[2], p[3], n[1], n[2]),
        (14, 6) => sift_pg_cube_read(p[0], p[1], u[0], u[1]),
        (14, 7) => sift_pg_cube_nblks(p[0], p[1] out, u[0] out, n[1] out, n[2] out, n[3] out),
        (14, 8) => sift_pg_cube_check_for_interrupts(),
        (15, 0) => sift_pg_cube_value_15_0(p[0], p[1]),
        (15, 1) => sift_pg_cube_fn(p[0], i[0], i[1], u[0], n[1], b[0] out),
        (15, 2) => sift_pg_cube_sift_scope_gran_ref(p[0], p[1], p[2], p[3] out),
        (15, 3) => sift_pg_cube_sift_mpost_hit_cb(p[0], p[1], i[0], n[1]),
        (15, 4) => sift_pg_cube_sift_pair_diff_cb(p[0], p[1], i[0], i[1], u[0], u[1]),
        (15, 5) => sift_pg_cube_value_15_5(p[0], p[1], i[0], i[1]),
        (15, 6) => sift_pg_cube_sift_f2_gate(),
        (15, 7) => sift_pg_cube_colz_require(p[0]),
        (15, 8) => sift_pg_cube_sift_scope_merge_keys_fn(p[0], p[1], p[2], p[3], p[4], p[5], b[0]),
        (15, 9) => sift_pg_cube_sift_scope_merge_months_fn(p[0], p[1], p[2]),
        (15, 10) => sift_pg_cube_range_done(p[0]),
        (15, 11) => sift_pg_cube_await_ranges(p[0]),
        (15, 12) => sift_pg_cube_borrow(p[0], p[1], u[0], u[1], b[0] out),
        (15, 13) => sift_pg_cube_write(p[0], p[1]),
        (15, 14) => sift_pg_cube_write_owners(p[0], p[1]),
        (15, 15) => sift_pg_cube_rebuild_cost(p[0], p[1], u[0], u[1], n[1], b[0] out),
        (15, 16) => sift_pg_cube_scope_par_merge_stitch_hook(p[0], n[1]),
        (16, 0) => sift_pg_cube_scope_map_meas_read(p[0], p[1], b[0] out),
        (16, 1) => sift_pg_cube_scope_base_bins_read(p[0], p[1], p[2], b[0] out),
        (16, 2) => sift_pg_cube_scope_list_meas_read(p[0], p[1], b[0] out),
        (16, 3) => sift_pg_cube_scope_map_meas_write(p[0], p[1], b[0] out),
        (16, 4) => sift_pg_cube_mm_any(p[0], p[1], b[0] out),
        (16, 5) => sift_pg_cube_scope_list_meas_write(p[0], p[1], b[0] out),
        (16, 6) => sift_pg_cube_opt_writers_emit_v2(p[0], p[1], p[2], p[3]),
        (16, 7) => sift_pg_cube_slc_merge(p[0], p[1], n[1], b[0] out),
        (16, 8) => sift_pg_cube_pair_iter_next(p[0], p[1], b[0] out),
        (16, 9) => sift_pg_cube_pair_iter_close(p[0]),
        (16, 10) => sift_pg_cube_pck2_walk_touched(p[0], p[1], p[2], n[1], n[2], b[0]),
        (16, 12) => sift_pg_cube_handoff_finish(p[0], p[1] out),
        (16, 13) => sift_pg_cube_handoff_reader_open(p[0], p[1], p[2], p[3], p[4]),
        (16, 14) => sift_pg_cube_handoff_read(p[0], p[1], u[0], u[1]),
        (16, 15) => sift_pg_cube_buf_file_delete_file_set(p[0], p[1]),
        (17, 0) => sift_pg_cube_api_check_desc(p[0], p[1], p[2] out, p[3] out, n[1] out, b[0]),
        (17, 1) => sift_pg_cube_rel_must_exist(p[0], p[1], p[2] out, p[3] out, p[4], b[0] out),
        (17, 2) => sift_pg_cube_col_meta_read(p[0], p[1] out, n[1] out),
        (17, 3) => sift_pg_cube_part_open(p[0], p[1], p[2], u[0] out, u[1] out, u[2] out, b[0] out),
        (17, 4) => sift_pg_cube_scope_specs(p[0], p[1], p[2], p[3], p[4], i[0], u[0], u[1], u[2], b[0], b[1]),
        (17, 5) => sift_pg_cube_horizon_vacuum_read_end(p[0], p[1], p[2], b[0]),
}
