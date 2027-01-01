use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub fn sift_pg_f2agg_sift_el_add(u_0: u64, s_0: i32);
    pub fn sift_pg_f2agg_sift_testing(s_0: i32);
    pub fn sift_pg_f2agg_stat_add(u_0: u64, s_0: i32);
    pub fn sift_pg_f2agg_phase_inputs(w_0: *mut u32);
    pub fn sift_pg_f2agg_value(w_0: *mut u32);
    pub fn sift_pg_f2agg_pg_pp_note_stat_impl(s_0: i32);
    #[link_name = "sift_pg_f2agg_pg_pp_note_stat_impl"]
    pub fn sift_pg_f2agg_pg_pp_note_stat_impl_24_7(s_0: i32);
    #[link_name = "sift_pg_check_interrupts"]
    pub fn sift_pg_f2agg_check_for_interrupts();
    pub fn sift_pg_f2agg_float_overflow_error();
    pub fn sift_pg_f2agg_sift_fail_corrupt(p_0: *mut core::ffi::c_char);
    pub fn sift_pg_f2agg_ereport(p_0: *mut core::ffi::c_char);
    pub fn sift_pg_f2agg_ereport_25_5();
    pub(super) fn sift_pg_f2agg_direct_function_call1(u_0: *mut u64, f_0: f64);
    pub(super) fn sift_pg_f2agg_f4_datum(u_0: *mut u64, f_0: f64);
    pub(super) fn sift_pg_f2agg_direct_function_call1_33_4(u_0: *mut u64, f_0: f64);
    pub(super) fn sift_pg_f2agg_direct_function_call2(i_1: i64, u_0: *mut u64, f_0: f64);
    pub(super) fn sift_pg_f2agg_agg_scaled_numeric(i_0: i64, u_0: *mut u64, s_1: i32);
    pub(super) fn sift_pg_f2agg_agg_scaled_numeric_33_4(i_0: i64, i_1: i64, u_0: *mut u64, s_1: i32);
    pub(super) fn sift_pg_f2agg_direct_function_call1_33_4_2(i_0: i64, u_0: *mut u64);
    pub(super) fn sift_pg_f2agg_direct_function_call1_33_4_3(i_0: i64, i_1: i64, u_0: *mut u64, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2agg_direct_function_call1_33_4_4(i_0: i64, i_1: i64, u_0: *mut u64, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2agg_direct_function_call2_33_4(i_0: i64, i_1: i64, u_0: *mut u64, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2agg_direct_function_call2_33_4_2(i_0: i64, i_1: i64, u_0: *mut u64, s_1: i32, s_2: i32);
    pub(in crate::storage::leaf) fn sift_pg_f2agg_direct_function_call1_33_4_5(u_0: *mut u64);
    pub(super) fn sift_pg_f2agg_direct_function_call2_33_4_3(i_0: i64, i_1: i64, u_0: *mut u64, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2agg_date_to_tz(i_0: *mut i64, s_0: *mut i32);
    pub(super) fn sift_pg_f2agg_date_to_ts(i_0: *mut i64, s_0: *mut i32);
    pub(super) fn sift_pg_f2agg_ts_to_tz(i_0: *mut i64, s_0: *mut i32);
    pub(super) fn sift_pg_f2agg_datum_get_date_adt(i_0: *mut i64, s_0: *mut i32);
}
leaf_try!(GetTyplenbyval, |r| {
    let mut length = 0;
    sift_pg_sys::pg::get_typlenbyval(r.oid1, &mut length, &mut r.flag0);
    (r.index0, r.index1, r.oid1) = (i32::from(length), 0, 0);
});
leaf_try!(F2StoreOpen223, |r| {
    let rel = r.arg0;
    r.arg0 = crate::storage::store::sift_f2_store_open(rel).cast();
});
leaf_try!(GetCommutator, |r| r.oid0 = sift_pg_base::pg::server::get_commutator(r.oid1));
leaf_try!(GetElementType, |r| r.oid0 = sift_pg_sys::pg::get_element_type(r.oid1));
