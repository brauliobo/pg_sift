//! Hooks into `sift-ffi`'s plan side.

crate::agg_exec_hooks! {
    plan_order: PlanOrderHooks;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_bsort_bytes_cmp(a: *const u8, alen: u32, ak0: u64, b: *const u8, blen: u32, bk0: u64, _arg: *mut core::ffi::c_void) -> core::ffi::c_int;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_bsort_end(s: *mut crate::shared::plan::order_bsort::CSiftBlockSort);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_bsort_set_bound(s: *mut crate::shared::plan::order_bsort::CSiftBlockSort, bound: i64);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_bsort_spilled_bytes(s: *const crate::shared::plan::order_bsort::CSiftBlockSort) -> u64;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_rs_bsort_begin_raw(parent: *mut core::ffi::c_void, budget: u64, bound: i64, random_access: bool, parallel_safe: bool, cmp: Option<crate::shared::plan::order_bsort::SiftBsRawCmp>, cmp_arg: *mut core::ffi::c_void, out: *mut *mut crate::shared::plan::order_bsort::CSiftBlockSort, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_rs_bsort_finish(s: *mut crate::shared::plan::order_bsort::CSiftBlockSort, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_rs_bsort_put_bytes(s: *mut crate::shared::plan::order_bsort::CSiftBlockSort, data: *const u8, len: u32, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_rs_bsort_put_raw(s: *mut crate::shared::plan::order_bsort::CSiftBlockSort, k0: u64, data: *const u8, len: u32, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_bsort_begin_raw(parent: *mut sift_abi::HostMemCtx, budget: u64, bound: i64, random_access: bool, parallel_safe: bool, cmp: Option<crate::shared::plan::order_bsort::SiftBsRawCmp>, cmp_arg: *mut core::ffi::c_void) -> *mut crate::shared::plan::order_bsort::CSiftBlockSort;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_bsort_begin_tuple(parent: *mut sift_abi::HostMemCtx, desc: *mut sift_abi::PgTupleDesc, nkeys: core::ffi::c_int, attnos: *const i16, sortops: *const u32, collations: *const u32, nulls_first: *const bool, budget: u64, bound: i64, random_access: bool) -> *mut crate::shared::plan::order_bsort::CSiftBlockSort;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_bsort_finish(s: *mut crate::shared::plan::order_bsort::CSiftBlockSort);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_bsort_get_slot(s: *mut crate::shared::plan::order_bsort::CSiftBlockSort, forward: bool, slot: *mut sift_abi::HostSlot) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_bsort_next_raw(s: *mut crate::shared::plan::order_bsort::CSiftBlockSort, out: *mut *const u8, out_len: *mut u32) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_bsort_put_raw(s: *mut crate::shared::plan::order_bsort::CSiftBlockSort, k0: u64, data: *const u8, len: u32);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_bsort_put_slot(s: *mut crate::shared::plan::order_bsort::CSiftBlockSort, slot: *mut sift_abi::HostSlot);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_bsort_rescan(s: *mut crate::shared::plan::order_bsort::CSiftBlockSort);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_bsort_skip(s: *mut crate::shared::plan::order_bsort::CSiftBlockSort, n: i64) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_rs_bsort_next_raw(s: *mut crate::shared::plan::order_bsort::CSiftBlockSort, out: *mut *const u8, out_len: *mut u32, has_row_out: *mut bool, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_tourn_create(sp: &sift_planner::tourn_sched::SiftTournSpec, max_bytes: u64) -> Result<Box<crate::shared::plan::order_tournament::SiftRsTournament>, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_rs_tourn_drop(t: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_tourn_expand_end(tr: &mut crate::shared::plan::order_tournament::SiftRsTournament, saved_base: u32);
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_tourn_finish(tr: &mut crate::shared::plan::order_tournament::SiftRsTournament) -> Result<(), sift_host::SiftError>;
    #[cfg(all(feature = "host-pg", feature = "testing"))] [] safe fn sift_rs_tourn_merge(d: &mut crate::shared::plan::order_tournament::SiftRsTournament, s: &crate::shared::plan::order_tournament::SiftRsTournament) -> Result<u64, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_tourn_next(tr: &mut crate::shared::plan::order_tournament::SiftRsTournament) -> Result<Option<sift_planner::tourn_sched::SiftTopNWinRow>, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_tourn_offer(tr: &mut crate::shared::plan::order_tournament::SiftRsTournament, row: &sift_planner::tourn_sched::SiftTopNWinRow) -> Result<(bool,u64,bool), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_tourn_page_frontier(tr: &mut crate::shared::plan::order_tournament::SiftRsTournament, capacity: u32) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_tourn_pop_step(tr: &mut crate::shared::plan::order_tournament::SiftRsTournament, shared_theta: u64, tok_slot: &mut sift_planner::tourn_sched::SiftTopNSchedTok, base_slot: &mut u32) -> i32;
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_tourn_progress(tr: &crate::shared::plan::order_tournament::SiftRsTournament) -> (u32,u32);
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_tourn_push(tr: &mut crate::shared::plan::order_tournament::SiftRsTournament, kind: u8, part_slot: u32, local_g: u32, part_idx: u32, k0_ref: Option<&sift_planner::tourn_sched::SiftTournBound>, k1_ref: Option<&sift_planner::tourn_sched::SiftTournBound>, shared_theta: u64) -> Result<Option<u32>, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_tourn_rewind(tr: &mut crate::shared::plan::order_tournament::SiftRsTournament, skip: u64) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_tourn_theta(tr: &crate::shared::plan::order_tournament::SiftRsTournament) -> Option<(i64,bool)>;
    #[cfg(feature = "host-pg")] [] safe fn sift_tourn_fits(rows: u64, budget: u64) -> bool;
}
