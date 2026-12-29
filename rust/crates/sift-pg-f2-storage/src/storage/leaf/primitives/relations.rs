use core::ffi::c_void;
use sift_abi::handles::{ArrayIteratorData, FmgrInfo, Jsonb, SiftF2Store};
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub(super) fn sift_pg_f2agg_f2_rel_has_embedded_preagg(p_0: *mut sift_abi::HostRel, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_f2_store_attr_leaves(p_0: *mut SiftF2Store, s_0: *mut i32);
    pub(super) fn sift_pg_f2agg_f2_store_open_22_3(p_0: *mut *mut sift_abi::HostRel);
    pub(super) fn sift_pg_f2agg_catalog_23_0(u_0: *mut u64, u_1: *mut u64, u_2: *mut u64, u_3: *mut u64, u_4: *mut u64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, w_3: *mut u32, w_4: *mut u32, w_5: *mut u32, s_0: *mut i32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool, b_3: *mut bool, b_4: *mut bool, b_5: *mut bool);
    pub(super) fn sift_pg_f2agg_catalog_23_1(w_0: *mut u32, b_0: *mut bool, b_1: *mut bool);
    pub(super) fn sift_pg_f2agg_leaf_a_phase_visit(s_0: i32);
    pub fn sift_pg_f2agg_sift_el_add(u_0: u64, s_0: i32);
    pub fn sift_pg_f2agg_sift_testing(s_0: i32);
    pub fn sift_pg_f2agg_stat_add(u_0: u64, s_0: i32);
    pub(super) fn sift_pg_f2agg_lengthof(u_0: u64, s_0: i32);
    pub(super) fn sift_pg_f2agg_sift_preagg_stat_add(u_0: u64);
    pub fn sift_pg_f2agg_phase_inputs(w_0: *mut u32);
    pub fn sift_pg_f2agg_value(w_0: *mut u32);
    pub fn sift_pg_f2agg_pg_pp_note_stat_impl(s_0: i32);
    #[link_name = "sift_pg_f2agg_pg_pp_note_stat_impl"]
    pub fn sift_pg_f2agg_pg_pp_note_stat_impl_24_7(s_0: i32);
    #[link_name = "sift_pg_check_interrupts"]
    pub fn sift_pg_f2agg_check_for_interrupts();
    pub fn sift_pg_f2agg_float_overflow_error();
    pub fn sift_pg_f2agg_sift_fail_corrupt(p_0: *mut core::ffi::c_char);
    pub fn sift_pg_f2agg_err_rethrow(p_0: *mut sift_abi::HostRel, p_1: *mut c_void);
    pub fn sift_pg_f2agg_ereport(p_0: *mut core::ffi::c_char);
    pub fn sift_pg_f2agg_ereport_25_5();
    pub fn sift_pg_f2agg_sift_invariant(p_0: *mut core::ffi::c_char);
    pub(super) fn sift_pg_f2agg_get_base_type(w_0: *mut u32, w_1: u32);
    pub(super) fn sift_pg_f2agg_get_array_type(w_0: *mut u32, w_1: u32);
    pub(super) fn sift_pg_f2agg_get_typlenbyvalalign(w_1: *mut u32, s_0: *mut i32, s_1: *mut i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_lookup_type_cache(p_0: *mut *mut FmgrInfo, p_1: *mut *mut FmgrInfo, w_0: *mut u32, w_1: *mut u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_lookup_type_cache_30_6(p_0: *mut *mut FmgrInfo, w_0: *mut u32, w_1: *mut u32);
    pub(super) fn sift_pg_f2agg_default_btree_opfamily(w_0: *mut u32, w_1: u32, b_0: bool);
    pub(super) fn sift_pg_f2agg_get_opcode(w_0: *mut u32, w_1: u32);
    pub(super) fn sift_pg_f2agg_agg_qual_private_strategy(w_0: *mut u32, w_1: u32, w_2: u32, s_0: *mut i32, b_0: bool, b_1: bool, b_2: bool);
    pub(super) fn sift_pg_f2agg_agg_qual_private_strategy_30_11(w_0: *mut u32, w_1: *mut u32, w_2: u32, s_0: *mut i32, b_0: *mut bool, b_1: bool);
    pub(super) fn sift_pg_f2agg_op_strategies(p_0: *mut *mut sift_abi::PgList, w_1: u32);
    pub(super) fn sift_pg_f2agg_oid_is_valid_30_13(p_0: *mut sift_abi::HostRel, p_1: *mut SiftF2Store, w_0: *mut u32, w_1: u32, s_0: i32, s_1: *mut i32);
    pub(super) fn sift_pg_f2agg_get_opcode_30_14(p_0: *mut sift_abi::HostRel, w_0: *mut u32, w_1: *mut u32);
    pub(super) fn sift_pg_f2agg_datum_get_size(u_0: *mut u64, u_1: *mut u64, s_0: i32, b_0: bool);
    pub(super) fn sift_pg_f2agg_datum_image_eq(u_0: u64, u_1: u64, s_0: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_cstring_to_text(p_0: *mut core::ffi::c_char, u_0: *mut u64, s_0: i32, b_0: bool);
    pub(super) fn sift_pg_f2agg_pg_detoast_datum_packed(p_0: *mut *mut core::ffi::c_char, u_0: *mut u64, w_0: *mut u32);
    pub(super) fn sift_pg_f2agg_agg_json_text_unambiguous(p_0: *mut *mut core::ffi::c_char, u_0: *mut u64, w_0: *mut u32, b_0: *mut bool, b_1: *mut bool);
    pub(super) fn sift_pg_f2agg_datum_get_interval_p(i_0: *mut i64, u_0: *mut u64, s_0: *mut i32, s_1: *mut i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_datum_get_jsonb_p(p_0: *mut *mut Jsonb, u_0: *mut u64, w_0: *mut u32);
    pub(super) fn sift_pg_f2agg_datum_get_array_type_p(p_0: *mut *mut u64, p_1: *mut *mut bool, u_0: u64, w_0: *mut u32, s_0: *mut i32);
    pub(super) fn sift_pg_f2agg_store_deconstruct_array(p_0: *mut *mut u64, p_1: *mut *mut bool, u_0: u64, w_1: u32, s_0: *mut i32);
    pub(super) fn sift_pg_f2agg_get_typlenbyvalalign_32_2(p_0: *mut u64, u_0: *mut u64, w_1: u32, s_0: i32);
    pub(super) fn sift_pg_f2agg_array_get_nitems(u_0: u64, s_0: *mut i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_array_create_iterator(p_0: *mut *mut ArrayIteratorData, u_0: u64, w_1: u32, s_0: i32, s_1: i32, b_0: bool);
    pub(super) fn sift_pg_f2agg_array_iterate(p_0: *mut ArrayIteratorData, u_0: *mut u64, b_0: *mut bool, b_1: *mut bool);
    pub(super) fn sift_pg_f2agg_datum_get_uint32(p_0: *mut FmgrInfo, u_0: u64, w_0: *mut u32, w_1: u32);
    pub(super) fn sift_pg_f2agg_datum_get_bool(p_0: *mut FmgrInfo, u_0: u64, u_1: u64, w_1: u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_datum_get_int32(p_0: *mut FmgrInfo, u_0: u64, u_1: u64, w_1: u32, s_0: *mut i32);
    pub(super) fn sift_pg_f2agg_cstring_to_text_with_len(p_0: *mut *mut core::ffi::c_char, u_0: *mut u64, w_1: u32, w_2: u32, s_0: i32, b_0: *mut bool);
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
    pub(super) fn sift_pg_f2agg_direct_function_call1_33_4_5(u_0: *mut u64);
    pub(super) fn sift_pg_f2agg_direct_function_call2_33_4_3(i_0: i64, i_1: i64, u_0: *mut u64, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2agg_date_to_tz(i_0: *mut i64, s_0: *mut i32);
    pub(super) fn sift_pg_f2agg_date_to_ts(i_0: *mut i64, s_0: *mut i32);
    pub(super) fn sift_pg_f2agg_ts_to_tz(i_0: *mut i64, s_0: *mut i32);
    pub(super) fn sift_pg_f2agg_datum_get_date_adt(i_0: *mut i64, s_0: *mut i32);
}
#[inline]
unsafe fn pg_try_status(err: *mut SiftErrBuf, f: impl FnOnce()) -> SiftStatus {
    match unsafe { sift_pg_base::pg::pg_try_call(f) } {
        Ok(()) => SiftStatus::Ok,
        Err(e) => crate::guard::write_err_buf(err, &e),
    }
}
pub(super) unsafe fn sift_pg_f2agg_get_element_type(
    w_0: *mut u32,
    w_1: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *w_0 = sift_pg_base::pg::externs::get_element_type(w_1);
        })
    }
}
pub(super) unsafe fn sift_pg_f2agg_get_commutator(
    w_0: *mut u32,
    w_1: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *w_0 = sift_pg_base::pg::server::get_commutator(w_1);
        })
    }
}
pub unsafe fn sift_pg_f2agg_get_typlenbyval(
    w_1: *mut u32,
    s_0: *mut i32,
    s_1: *mut i32,
    b_0: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            let mut length = 0i16;
            sift_pg_base::pg::server::get_typlenbyval(*w_1, &mut length, b_0);
            *s_0 = i32::from(length);
            *s_1 = 0;
            *w_1 = 0;
        })
    }
}
