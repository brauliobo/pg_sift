use sift_abi::{SiftErrBuf, SiftStatus};
#[inline]
pub unsafe fn sift_pg_f2agg_check_for_interrupts(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_pg_base::pg::externs::check_interrupts_eb(err) }
}
sift_pg_base::pg_status! {
    pub fn sift_pg_f2agg_sift_el_add(u_0: u64, s_0: i32);
    pub fn sift_pg_f2agg_sift_testing(s_0: i32);
    pub fn sift_pg_f2agg_stat_add(u_0: u64, s_0: i32);
    pub fn sift_pg_f2agg_phase_inputs(w_0: *mut u32);
    pub fn sift_pg_f2agg_value(w_0: *mut u32);
    pub fn sift_pg_f2agg_pg_pp_note_stat_impl(s_0: i32);
    #[link_name = "sift_pg_f2agg_pg_pp_note_stat_impl"]
    pub fn sift_pg_f2agg_pg_pp_note_stat_impl_24_7(s_0: i32);
    pub fn sift_pg_f2agg_float_overflow_error();
    pub fn sift_pg_f2agg_sift_fail_corrupt(p_0: *mut core::ffi::c_char);
    pub fn sift_pg_f2agg_ereport(p_0: *mut core::ffi::c_char);
    pub fn sift_pg_f2agg_ereport_25_5();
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
