use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub fn sift_pg_f2store_preagg_v2_subtract(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut c_void, u_0: u64, u_1: u64, b_0: *mut bool);
    pub fn sift_pg_f2store_derived_base_of(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostRel, p_3: *mut *mut c_void, u_0: u64);
    pub fn sift_pg_f2store_derived_bound_107_0(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostRel, p_3: *mut *mut c_void);
    pub fn sift_pg_f2store_preagg_index_prepare(p_0: *mut *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut c_void);
    pub fn sift_pg_f2store_derived_identity(p_0: *mut c_void, p_1: *mut sift_abi::HostRel, p_3: *mut *mut c_void);
    pub fn sift_pg_f2store_preagg_index_granularity(p_0: *mut sift_abi::HostRel, w_0: *mut u32);
    pub fn sift_pg_f2store_derived_note_unusable(p_0: *mut sift_abi::HostRel, p_1: *mut c_void, p_2: *mut c_void);
    pub fn sift_pg_f2store_rel_unique_bound(p_0: *mut sift_abi::HostPlannerInfo, p_1: *mut c_void, b_0: *mut bool);
    pub fn sift_pg_f2store_derived_bind(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut *mut c_void);
    pub fn sift_pg_f2store_derived_base_close(p_0: *mut c_void, p_1: *mut sift_abi::HostRel);
    pub fn sift_pg_f2store_preagg_veto_append(p_0: *mut *mut sift_abi::PgList, p_1: *mut core::ffi::c_char, w_1: u32);
    pub fn sift_pg_f2store_preagg_stored_oid_allowed(p_0: *mut sift_abi::PgList, w_1: u32, b_0: *mut bool);
    pub fn sift_pg_f2store_indexkeys(p_0: *mut *mut c_void, p_2: *mut *mut c_void, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, s_0: *mut i32);
    pub fn sift_pg_f2store_agg_arm_candidate_priced(p_1: *mut c_void, p_2: *mut c_void, f_0: f64, f_1: f64);
    pub fn sift_pg_f2store_agg_arm_candidate_refused(p_1: *mut c_void, p_2: *mut c_void, p_3: *mut c_void, p_4: *mut core::ffi::c_char, f_0: f64);
    pub fn sift_pg_f2store_derived_predicate_begin(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::PgList, p_2: *mut *mut c_void);
    pub fn sift_pg_f2store_derived_scalar_datum(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut c_void, p_4: *mut c_void, s_1: i32, b_0: *mut bool);
    #[link_name = "sift_pg_f2exec_agg_bq_filter"]
    pub fn sift_pg_f2store_agg_bq_filter(p_0: *mut c_void, p_1: *mut c_void);
    pub fn sift_pg_f2store_agg_derived_eval(p_0: *mut c_void, p_1: *mut c_void);
    pub fn sift_pg_f2store_agg_refuse_nan(p_0: *mut c_void, p_1: *mut c_void);
    pub fn sift_pg_f2store_agg_pipe_filter_raising(p_0: *mut *mut c_void, p_1: *mut c_void, p_2: *mut c_void);
    pub fn sift_pg_f2store_agg_pipe_run_gated(p_0: *mut c_void, p_1: *mut *mut sift_abi::handles::SiftVec, p_2: *mut c_void, p_3: *mut c_void);
    pub fn sift_pg_f2store_star_probe(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut u32, u_0: *mut u64);
    pub fn sift_pg_f2store_agg_pgexpr_bind(p_0: *mut *mut c_void, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut c_void, p_4: *mut *const sift_abi::handles::SiftVec);
    pub fn sift_pg_f2store_agg_datebin(p_0: *mut c_void, p_1: *mut *mut c_void);
    pub fn sift_pg_f2store_datebin_raise(s_1: i32);
    pub fn sift_pg_f2store_agg_pipe_new(p_0: *mut *mut c_void, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut c_void, p_4: *mut c_void, s_1: i32);
    pub fn sift_pg_f2store_agg_preagg_finish(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut sift_abi::HostRel, u_0: u64, s_1: i32);
    pub fn sift_pg_f2store_agg_preagg_try_granule(p_0: *mut *mut c_void, s_1: i32);
    pub fn sift_pg_f2store_agg_bq_open(p_0: *mut *mut sift_abi::PgList, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut c_void, p_4: *mut c_void, b_0: bool);
    pub fn sift_pg_f2store_agg_bq_open_uncast(p_0: *mut *mut sift_abi::PgList, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut c_void, p_4: *mut c_void, b_0: bool);
    pub fn sift_pg_f2store_agg_star_joins_none(p_0: *mut c_void, b_0: *mut bool);
    pub fn sift_pg_f2store_agg_preagg_star_ok(p_0: *mut c_void, b_0: *mut bool);
    pub fn sift_pg_f2store_agg_pgexpr_sourceless(p_0: *mut c_void, p_1: *mut c_void, b_0: *mut bool);
    pub fn sift_pg_f2store_agg_preagg_try_part(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void, b_0: *mut bool);
    pub fn sift_pg_f2store_ntids(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut *const sift_abi::handles::SiftTidBridge, u_0: *mut u64, b_0: *mut bool);
    pub fn sift_pg_f2store_agg_derive_batch(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut *mut sift_abi::handles::SiftVec, s_1: i32);
    #[link_name = "sift_pg_f2scan_agg_vet_end"]
    pub fn sift_pg_f2store_agg_vet_end(p_0: *mut c_void);
    pub fn sift_pg_f2store_agg_group_update(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut *mut sift_abi::handles::SiftVec, p_3: *mut *mut sift_abi::handles::SiftVec);
    pub fn sift_pg_f2store_agg_pipe_run(p_0: *mut c_void, p_1: *mut *mut sift_abi::handles::SiftVec, p_2: *mut c_void);
    pub fn sift_pg_f2store_sift_agg_batch_fn(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut *mut sift_abi::handles::SiftVec, p_4: *mut *mut sift_abi::handles::SiftVec);
    #[link_name = "sift_pg_f2scan_agg_star_scan_end"]
    pub fn sift_pg_f2store_agg_star_scan_end(p_0: *mut c_void, p_1: *mut c_void);
    pub fn sift_pg_f2store_agg_test_wait();
    #[link_name = "sift_pg_f2scan_agg_preagg_attach"]
    pub fn sift_pg_f2store_agg_preagg_attach(p_0: *mut c_void, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostRel);
    pub fn sift_pg_f2store_agg_preagg_set_group(p_0: *mut c_void, p_1: *mut c_void);
    pub fn sift_pg_f2store_agg_par_end(p_0: *mut c_void);
    pub fn sift_pg_f2store_agg_pinrun_end(p_0: *mut c_void);
    pub fn sift_pg_f2store_f2_scan_sink(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void, s_1: i32);
    pub fn sift_pg_f2store_vx_affine_check(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void);
    pub fn sift_pg_f2store_agg_preagg_begin(p_0: *mut *mut c_void, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut c_void, p_4: *mut c_void, p_5: *mut c_void, p_6: *mut c_void);
    pub fn sift_pg_f2store_agg_preagg_index_cover(p_0: *mut *mut c_void, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostRel, p_3: *mut sift_abi::HostSnap, p_4: *mut c_void, p_5: *mut c_void, p_6: *mut *const u64, p_7: *mut c_void, s_1: i32);
    pub fn sift_pg_f2store_agg_par_begin(p_0: *mut *mut c_void, p_1: *mut sift_abi::handles::SiftAggGroup, p_2: *mut sift_abi::handles::SiftAggRows, p_3: *mut sift_abi::handles::SiftAggScanStats, p_4: *const i32, p_5: *mut sift_abi::HostRel, p_6: *mut sift_abi::HostSnap, p_7: *mut c_void, p_8: *mut c_void);
    pub fn sift_pg_f2store_agg_pin_begin(p_0: *mut *mut c_void, p_1: *mut sift_abi::handles::SiftAggGroup, p_2: *mut sift_abi::handles::SiftAggPipe, p_3: *mut sift_abi::handles::SiftAggScanStats, p_4: *const i32, p_5: *mut sift_abi::HostRel, p_6: *mut sift_abi::HostSnap, p_7: *mut c_void, p_8: *mut c_void, p_9: *const sift_abi::handles::SiftAggPinCol, s_1: i32);
}
sift_pg_base::pg_try_status_fns! {
    pub sift_pg_f2store_index_rescan(p_0: *mut c_void, p_1: *mut c_void, s_1: i32) =>
        sift_pg_sys::pg::index_rescan(p_0.cast(), p_1.cast(), s_1, core::ptr::null_mut(), 0);
}
