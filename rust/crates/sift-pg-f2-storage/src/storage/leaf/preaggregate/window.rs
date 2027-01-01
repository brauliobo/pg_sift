use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub fn sift_pg_f2store_pin_win_json(p_0: *mut *mut c_void, p_5: *mut sift_abi::HostRel, p_6: *mut sift_abi::HostSnap, p_7: *mut c_void, p_8: *mut c_void, p_9: *mut c_void, s_1: i32);
    pub fn sift_pg_f2store_agg_par_window(p_0: *mut *mut c_void);
    pub fn sift_pg_f2store_agg_pinrun_window(p_0: *mut *mut c_void);
    #[link_name = "sift_pg_f2scan_f2_store_scan_close"]
    pub fn sift_pg_f2store_f2_store_scan_close(p_0: *mut c_void);
    pub fn sift_pg_f2store_struct_epoch_hold(p_0: *mut sift_abi::HostRel, p_2: *mut sift_pg_sys::pg::EState);
    pub fn sift_pg_f2store_tourn_run(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void);
    pub fn sift_pg_f2store_part_has_col_delta(p_0: *mut sift_abi::HostRel, p_1: *mut c_void, b_0: *mut bool);
    pub fn sift_pg_f2store_tourn_page_frontier(p_0: *mut c_void, w_1: u32);
    pub fn sift_pg_f2store_tourn_push(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void, w_1: u32, w_2: u32, w_3: u32, s_1: i32, b_0: *mut bool);
    pub fn sift_pg_f2store_tourn_offer(p_0: *mut c_void, p_1: *mut c_void, b_0: *mut bool);
}
leaf_try!(PlanCardPut, |r| crate::storage::root::cache::views::sift_plan_card_put(
    &mut *r.arg0.cast(),
    r.arg1.as_ref(),
    r.arg2.as_ref(),
    r.oid1,
    crate::guard::opt_slice(r.arg3.cast(), r.index1.max(0) as usize)
));
leaf_try!(PlanTailStats, |r| r.flag0 = crate::manifest::mf::rt_tail::sift_plan_tail_stats(
    &*r.arg0,
    r.arg1.cast(),
    <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(r.arg2)
)
.has_l0);
leaf_try!(PlanCacheGetPlan, |r| r.arg0 = crate::storage::root::cache::sift_plan_cache_get_plan(&*(r.arg0))
    .map_or(core::ptr::null(), core::ptr::from_ref)
    .cast::<sift_abi::HostRel>()
    .cast_mut());
