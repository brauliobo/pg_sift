use core::ffi::c_void;
use sift_abi::handles::{
    SiftAggBatch, SiftAggInput, SiftAggRangeSet, SiftAggScan, SiftAggSpec, SiftAggStarRun, SiftAggVexpr,
    SiftCardStatsView, SiftColPred, SiftColSchema, SiftF2Store, SiftPart, SiftPlanCardPart, SiftPlanSnapshot,
    SiftStarPush, SiftVexprCtx,
};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_sys::pg::ParamListInfoData;
sift_pg_base::pg_status! {
    pub fn sift_pg_f2store_pin_win_json(p_0: *mut *mut c_void, p_5: *mut sift_abi::HostRel, p_6: *mut sift_abi::HostSnap, p_7: *mut c_void, p_8: *mut c_void, p_9: *mut c_void, s_1: i32);
    pub fn sift_pg_f2store_agg_par_window(p_0: *mut *mut c_void);
    pub fn sift_pg_f2store_agg_pinrun_window(p_0: *mut *mut c_void);
    pub(super) fn sift_pg_f2store_stage_has_pending(p_0: *mut SiftAggScan, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostRel, p_3: *mut sift_abi::HostSnap, p_4: *mut *mut SiftPlanSnapshot, p_5: *mut *mut sift_abi::HostIndexScan, s_1: i32);
    pub(super) fn sift_pg_f2store_col_key_preds(p_0: *mut SiftColSchema, p_1: *mut i32, p_2: *mut sift_abi::PgTupleDesc, p_3: *mut SiftColPred, u_0: u64, w_1: u32, w_2: u32, s_1: i32, s_2: i32, s_3: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_col_or_consts(p_0: *mut *mut sift_abi::PgNode, p_1: *mut *mut u64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, s_0: *mut i32, s_1: *mut i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_ranges_of(p_0: *mut sift_abi::PgNode, p_1: *mut ParamListInfoData, p_2: *mut SiftAggInput, p_3: *mut SiftAggRangeSet, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_star_attr_pushes(p_0: *mut SiftAggStarRun, p_1: *mut i32, p_2: *mut *const sift_abi::handles::SiftAggXDim, p_3: *mut *const sift_abi::handles::SiftStarDim, p_4: *mut i32, p_5: *mut SiftStarPush, s_1: *mut i32);
    pub(super) fn sift_pg_f2store_f2_agg_eval_const_or_runtime(p_0: *mut SiftAggSpec, p_1: *mut sift_abi::PgNode, u_0: *mut u64, b_0: *mut bool, b_1: *mut bool);
    pub(super) fn sift_pg_f2store_f2_store_part_phys(p_0: *mut *mut sift_abi::HostRel, p_1: *mut SiftF2Store, p_2: *mut SiftPart);
    pub(super) fn sift_pg_f2store_part_set_read_page(p_0: *mut SiftPart, p_1: *mut sift_abi::HostMemCtx);
    #[link_name = "sift_pg_f2scan_f2_store_scan_close"]
    pub fn sift_pg_f2store_f2_store_scan_close(p_0: *mut c_void);
    pub fn sift_pg_f2store_struct_epoch_hold(p_0: *mut sift_abi::HostRel, p_2: *mut sift_pg_sys::pg::EState);
    pub(super) fn sift_pg_f2store_agg_vexpr_filter(p_0: *mut SiftVexprCtx, p_1: *mut SiftAggVexpr, p_2: *mut SiftAggBatch, p_3: *mut u64, u_0: *mut u64);
    pub(super) fn sift_pg_f2store_es_query_cxt(p_0: *mut *mut sift_pg_sys::pg::EState, p_1: *mut *mut sift_abi::HostSnap, p_2: *mut *mut ParamListInfoData);
    pub(super) fn sift_pg_f2store_f2_tid_set(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostSnap, p_2: *mut sift_abi::HostSlot, u_0: u64, b_0: *mut bool);
    pub fn sift_pg_f2store_tourn_run(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void);
    pub fn sift_pg_f2store_part_has_col_delta(p_0: *mut sift_abi::HostRel, p_1: *mut c_void, b_0: *mut bool);
    pub fn sift_pg_f2store_tourn_page_frontier(p_0: *mut c_void, w_1: u32);
    pub fn sift_pg_f2store_tourn_push(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void, w_1: u32, w_2: u32, w_3: u32, s_1: i32, b_0: *mut bool);
    pub fn sift_pg_f2store_tourn_offer(p_0: *mut c_void, p_1: *mut c_void, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_input_bind(p_0: *mut SiftAggInput, p_1: *mut sift_abi::PgExecutorState);
}
sift_pg_base::pg_try_status_fns! {
    pub(super) sift_pg_f2store_plan_cache_get_plan(p_0: *mut *mut sift_abi::HostRel) => *p_0 = crate::storage::root::cache::sift_plan_cache_get_plan(&*(*p_0)).cast::<sift_abi::HostRel>().cast_mut();
    pub(super) sift_pg_f2store_plan_tail_stats(p_0: *mut sift_abi::HostRel, p_1: *mut *const sift_abi::handles::SiftPlanSnapshot, p_2: *mut sift_abi::HostMemCtx, b_0: *mut bool) => *b_0 = crate::manifest::mf::rt_tail::sift_plan_tail_stats(&*p_0, p_1.cast(), p_2).has_l0;
    pub sift_pg_f2store_plan_card_built(p_0: *mut c_void, w_1: u32, b_0: *mut bool) => *b_0 = crate::storage::root::cache::views::sift_plan_card_built(&*p_0.cast(), w_1);
    pub sift_pg_f2store_plan_card_get(p_0: *mut *mut c_void) => { let p = *p_0; *p_0 = crate::storage::root::cache::views::sift_plan_card_get(&*p.cast()).cast::<c_void>().cast_mut(); };
    pub(super) sift_pg_f2store_plan_card_put(p_0: *mut SiftPlanSnapshot, p_1: *mut SiftCardStatsView, p_2: *mut sift_abi::HostMemCtx, p_3: *mut SiftPlanCardPart, w_1: u32, s_1: i32) => crate::storage::root::cache::views::sift_plan_card_put(&mut *p_0.cast(), p_1.as_ref(), p_2.as_ref(), w_1, crate::guard::opt_slice(p_3.cast(), s_1.max(0) as usize));
    pub sift_pg_f2store_f2_store_scan_open(p_0: *mut *mut c_void) => { let p = *p_0; *p_0 = crate::storage::store::scan::sift_f2_store_scan_open(p.cast()).cast(); };
    pub sift_pg_f2store_f2_store_scan_next_run(p_0: *mut *mut c_void, b_0: bool) => { let p = *p_0; *p_0 = crate::storage::store::scan::sift_f2_store_scan_next_run(p.cast(), b_0).cast(); };
    pub sift_pg_f2store_f2_store_part_next(p_0: *mut c_void, p_1: *mut c_void, b_0: *mut bool) => *b_0 = crate::storage::store::scan::sift_f2_store_part_next(p_0.cast(), p_1.cast());
    pub sift_pg_f2store_f2_store_scan_morsel_begin(p_0: *mut c_void, p_1: *mut u64) => crate::storage::store::scan::sift_f2_store_scan_morsel_begin(p_0.cast(), p_1);
    pub sift_pg_f2store_f2_store_scan_morsel(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut c_void, w_1: u32, w_2: u32) => crate::storage::store::scan::sift_f2_store_scan_morsel(p_0.cast(), p_1.cast(), w_1, w_2, p_2, p_3);
    pub sift_pg_f2store_part_tail_read(p_0: *mut sift_abi::HostRel, p_1: *mut c_void, p_2: *mut c_void) => crate::manifest::mf::rt_tail::sift_part_tail_read(p_0, p_1.cast(), p_2.cast());
}
