use core::ffi::c_void;
use sift_abi::handles::{
    ExprState, IndexFetchTableData, PathKey, PathTarget, PlanState, ScanKeyData, ScopeSpec,
    SiftKeyMap, SiftScopeExecStats, SiftScopeInputLayout, SiftScopeShape, Tuplesortstate,
    Tuplestorestate,
};
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub(super) fn sift_pg_f2exec_limit_or(p_0: *mut *mut sift_abi::HostPlannerInfo, p_1: *mut *mut c_void, p_2: *mut *mut c_void, p_3: *mut *mut sift_abi::PgList, p_4: *mut *mut PathTarget, p_5: *mut *mut sift_abi::PgList, u_0: *mut u64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, w_3: *mut u32, w_4: *mut u32, s_0: *mut i32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool, b_3: *mut bool, b_4: *mut bool, f_0: *mut f64, f_1: *mut f64, f_2: *mut f64, f_3: *mut f64);
    pub(super) fn sift_pg_f2exec_pathkey_sortop(p_0: *mut *mut c_void, p_1: *mut *mut sift_abi::HostRelOptInfo, p_2: *mut *mut PathKey, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, s_0: *mut i32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool);
    pub(super) fn sift_pg_f2exec_make_node(p_0: *mut sift_abi::HostPlannerInfo, p_1: *mut sift_abi::HostRelOptInfo, p_2: *mut sift_abi::PgList, f_0: f64, f_1: f64, f_2: f64);
    pub(super) fn sift_pg_f2exec_scan_key_entry_initialize(p_0: *mut ScanKeyData, u_0: u64, w_1: u32, w_2: u32, w_3: u32, s_0: i32, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2exec_min(p_0: *mut sift_abi::HostPlannerInfo, p_1: *mut sift_abi::HostRelOptInfo, p_2: *mut sift_abi::HostIndexOptInfo, f_0: *mut f64, f_1: *mut f64);
    pub(super) fn sift_pg_f2exec_contain_volatile_functions(p_0: *mut *mut c_void, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_planner_rt_fetch(p_0: *mut *mut c_void, p_1: *mut *mut sift_abi::HostRelOptInfo, p_2: *mut *mut c_void, p_3: *mut *mut sift_abi::PgList, w_0: *mut u32, s_0: *mut i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_custom_private(p_0: *mut *mut c_void, p_1: *mut *mut sift_abi::HostSlot, p_2: *mut *mut sift_abi::HostSnap, p_3: *mut *mut sift_abi::HostRel, p_4: *mut *mut sift_abi::PgExprContext, p_5: *mut *mut sift_abi::HostMemCtx, p_6: *mut *mut sift_abi::HostMemCtx, p_7: *mut *mut ExprState, p_8: *mut *mut c_void);
    pub(super) fn sift_pg_f2exec_table_beginscan(p_0: *mut *mut sift_abi::HostRel, p_1: *mut sift_abi::HostSnap);
    pub fn sift_pg_f2exec_table_scan_getnextslot(p_0: *mut c_void, p_1: *mut sift_abi::HostSlot, b_0: *mut bool);
    pub fn sift_pg_f2exec_table_endscan(p_0: *mut c_void);
    pub(super) fn sift_pg_f2exec_table_index_fetch_begin(p_0: *mut *mut sift_abi::HostRel);
    pub fn sift_pg_f2exec_table_index_fetch_end(p_0: *mut c_void);
    pub(super) fn sift_pg_f2exec_agg_vet_fetch_tid(p_0: *mut IndexFetchTableData, p_1: *mut sift_abi::HostSnap, p_2: *mut sift_abi::HostSlot, u_0: u64, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_agg_source_enter(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostSnap, b_0: bool);
    pub fn sift_pg_f2exec_cscan_rescan(p_0: *mut c_void);
    pub(super) fn sift_pg_f2exec_tuplesort_begin_heap(p_0: *mut *mut sift_abi::PgTupleDesc, p_1: *mut i16, p_2: *mut u32, p_3: *mut u32, p_4: *mut bool, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2exec_tuplesort_set_bound(p_0: *mut Tuplesortstate, i_0: i64);
    #[link_name = "sift_pg_tuplesort_perform"]
    pub(super) fn sift_pg_f2exec_tuplesort_performsort(p_0: *mut Tuplesortstate);
    #[link_name = "sift_pg_tuplesort_end"]
    pub fn sift_pg_f2exec_tuplesort_end(p_0: *mut sift_abi::handles::Tuplesortstate);
    pub(super) fn sift_pg_f2exec_make_single_tuple_table_slot(p_0: *mut *mut sift_abi::PgTupleDesc, b_0: bool);
    #[link_name = "sift_pg_exec_drop_slot"]
    pub fn sift_pg_f2exec_exec_drop_single_tuple_table_slot(p_0: *mut sift_abi::HostSlot);
    pub(super) fn sift_pg_f2exec_exec_copy_slot(p_0: *mut sift_abi::HostSlot, p_1: *mut sift_abi::HostSlot, b_0: bool);
    pub(super) fn sift_pg_f2exec_reset_expr_context(p_0: *mut sift_abi::PgExprContext);
    pub(super) fn sift_pg_f2exec_ecxt_scantuple(p_0: *mut sift_abi::PgExprContext, p_1: *mut sift_abi::HostSlot);
    #[link_name = "sift_pg_exec_clear_tuple"]
    pub(super) fn sift_pg_f2exec_exec_clear_tuple(p_0: *mut sift_abi::HostSlot);
    pub(super) fn sift_pg_f2exec_exec_store_virtual_tuple(p_0: *mut *mut sift_abi::HostSlot);
    pub(super) fn sift_pg_f2exec_exec_store_all_null_tuple(p_0: *mut *mut sift_abi::HostSlot);
    pub(super) fn sift_pg_f2exec_agg_proj_am_explain(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::PgExplainState, s_1: i32);
    pub(super) fn sift_pg_f2exec_explain_property_uinteger(p_0: *mut sift_abi::PgExplainState, p_1: *mut core::ffi::c_char, u_0: u64);
    pub(super) fn sift_pg_f2exec_analyze(p_0: *mut sift_abi::PgExplainState, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_spec(p_0: *mut *mut c_void, p_1: *mut *mut sift_abi::PgList, p_2: *mut *mut sift_abi::PgList, p_3: *mut *mut sift_abi::PgList, p_4: *mut *mut sift_abi::PgExprContext, p_5: *mut *mut sift_abi::HostSnap, p_6: *mut *mut PlanState, p_7: *mut *mut sift_abi::PgList, p_8: *mut *mut sift_abi::HostSlot, p_9: *mut *mut sift_abi::HostSlot, u_0: *mut u64, u_1: *mut u64, s_0: *mut i32, s_1: *mut i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_entity(p_0: *mut sift_abi::HostScope, p_1: *mut c_void, p_2: *mut *mut SiftScopeShape, p_3: *mut i32);
    pub(super) fn sift_pg_f2exec_pg_try(p_0: *mut *mut c_void, p_1: *mut sift_abi::PgExecutorState, s_1: i32, b_0: bool);
    pub(super) fn sift_pg_f2exec_exec_proc_node(p_0: *mut *mut sift_abi::handles::PlanState, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_exec_re_scan(p_0: *mut PlanState);
    pub(super) fn sift_pg_f2exec_exec_init_expr(p_0: *mut *mut sift_abi::handles::Expr, p_1: *mut PlanState);
    pub(super) fn sift_pg_f2exec_exec_eval_expr_switch_context(p_0: *mut ExprState, p_1: *mut sift_abi::PgExprContext, p_2: *mut PlanState, u_0: *mut u64, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_exec_get_result_type(p_0: *mut *mut sift_abi::handles::PlanState, s_1: *mut i32);
    pub(super) fn sift_pg_f2exec_slot_getattr(p_0: *mut sift_abi::HostSlot, p_1: *mut *mut sift_abi::PgTupleDesc, u_0: *mut u64, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_slot_getallattrs(p_0: *mut sift_abi::HostSlot);
    pub(super) fn sift_pg_f2exec_tuple_desc_init_entry_collation(p_0: *mut sift_abi::PgTupleDesc, w_1: u32, s_1: i32);
    pub(super) fn sift_pg_f2exec_tupdesc_finalize(p_0: *mut sift_abi::PgTupleDesc);
    pub(super) fn sift_pg_f2exec_free_tuple_desc(p_0: *mut sift_abi::PgTupleDesc);
    pub(super) fn sift_pg_f2exec_create_standalone_expr_context(p_0: *mut *mut sift_abi::handles::EState, b_0: bool);
    pub(super) fn sift_pg_f2exec_tuplestore_gettupleslot(p_0: *mut Tuplestorestate, p_1: *mut sift_abi::HostSlot, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_exec_scan(p_0: *mut *mut c_void, p_1: *mut c_void);
    pub(super) fn sift_pg_f2exec_tts_values(p_0: *mut *mut sift_abi::HostSlot, p_1: *mut *mut bool, p_2: *mut *mut sift_abi::PgTupleDesc, s_0: *mut i32);
    pub(super) fn sift_pg_f2exec_agg_scope_parts_kept(p_0: *mut *mut c_void, p_1: *mut PlanState, s_1: i32);
    pub(super) fn sift_pg_f2exec_agg_scope_spec_unpack(p_0: *mut *mut sift_abi::PgList);
    pub(super) fn sift_pg_f2exec_agg_scope_expr_grain(p_0: *mut sift_abi::PgNode, w_0: *mut u32);
    pub(super) fn sift_pg_f2exec_agg_scope_input_layout(p_0: *mut ScopeSpec, p_1: *mut SiftScopeInputLayout, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2exec_agg_spec_unpack(p_0: *mut *mut sift_abi::PgList, p_1: *mut sift_abi::PgExecutorState);
    pub(super) fn sift_pg_f2exec_f2_scope_plan_keymap(p_0: *mut *mut sift_abi::HostRel, w_1: u32, s_1: i32);
    pub(super) fn sift_pg_f2exec_keymap_type(w_1: u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_keymap_forget(p_0: *mut SiftKeyMap);
    pub(super) fn sift_pg_f2exec_scope_xs_count(p_0: *mut c_void, p_1: *mut SiftScopeExecStats);
}
#[inline]
unsafe fn pg_try_status(err: *mut SiftErrBuf, f: impl FnOnce()) -> SiftStatus {
    match unsafe { sift_pg_base::pg::pg_try_call(f) } {
        Ok(()) => SiftStatus::Ok,
        Err(e) => crate::guard::write_err_buf(err, &e),
    }
}
pub(super) unsafe fn sift_pg_f2exec_clauselist_selectivity(
    p_0: *mut sift_abi::HostPlannerInfo,
    p_1: *mut sift_abi::PgList,
    p_2: *mut sift_abi::HostRelOptInfo,
    f_0: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            let relid = sift_pg_base::sys::pg_relopt_relid(p_2.cast()) as i32;
            *f_0 = sift_pg_base::pg::server::clauselist_selectivity(
                p_0,
                p_1,
                relid,
                0,
                core::ptr::null_mut(),
            );
        })
    }
}
pub(super) unsafe fn sift_pg_f2exec_tuplesort_puttupleslot(
    p_0: *mut Tuplesortstate,
    p_1: *mut sift_abi::HostSlot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            sift_pg_base::pg::server::tuplesort_puttupleslot(p_0, p_1);
        })
    }
}
pub unsafe fn sift_pg_f2exec_tuplesort_gettupleslot(
    p_0: *mut sift_abi::handles::Tuplesortstate,
    p_1: *mut sift_abi::HostSlot,
    b_0: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *b_0 = sift_pg_base::pg::server::tuplesort_gettupleslot(
                p_0,
                true,
                false,
                p_1,
                core::ptr::null_mut(),
            );
        })
    }
}
pub(super) unsafe fn sift_pg_f2exec_table_slot_create(
    p_0: *mut *mut sift_abi::HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::server::table_slot_create(*p_0, core::ptr::null_mut()).cast();
        })
    }
}
pub(super) unsafe fn sift_pg_f2exec_buffer_is_valid(s_1: i32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            if s_1 != sift_abi::pg::INVALID_BUFFER {
                sift_pg_base::pg::externs::ReleaseBuffer(s_1);
            }
        })
    }
}
pub unsafe fn sift_pg_f2exec_explain_property_text(
    p_0: *mut c_void,
    p_1: *mut core::ffi::c_char,
    p_2: *mut core::ffi::c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            sift_pg_base::pg::server::ExplainPropertyText(p_1, p_2, p_0.cast());
        })
    }
}
pub(super) unsafe fn sift_pg_f2exec_explain_property_bool(
    p_0: *mut sift_abi::PgExplainState,
    p_1: *mut core::ffi::c_char,
    b_0: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            sift_pg_base::pg::server::ExplainPropertyBool(p_1, b_0, p_0);
        })
    }
}
pub(super) unsafe fn sift_pg_f2exec_explain_property_integer(
    p_0: *mut sift_abi::PgExplainState,
    p_1: *mut core::ffi::c_char,
    i_0: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            sift_pg_base::pg::server::ExplainPropertyInteger(p_1, core::ptr::null(), i_0, p_0);
        })
    }
}
pub(super) unsafe fn sift_pg_f2exec_exec_end_node(
    p_0: *mut PlanState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            sift_pg_base::pg::server::ExecEndNode(p_0.cast());
        })
    }
}
pub(super) unsafe fn sift_pg_f2exec_create_template_tuple_desc(
    p_0: *mut *mut sift_abi::PgTupleDesc,
    s_1: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::server::CreateTemplateTupleDesc(s_1);
        })
    }
}
pub(super) unsafe fn sift_pg_f2exec_tuple_desc_init_entry(
    p_0: *mut sift_abi::PgTupleDesc,
    p_1: *mut core::ffi::c_char,
    w_1: u32,
    s_1: i32,
    s_2: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            sift_pg_base::pg::server::TupleDescInitEntry(p_0, s_1 as i16, p_1, w_1, s_2, 0);
        })
    }
}
pub(super) unsafe fn sift_pg_f2exec_free_expr_context(
    p_0: *mut sift_abi::PgExprContext,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            sift_pg_base::pg::server::FreeExprContext(p_0, true);
        })
    }
}
pub(super) unsafe fn sift_pg_f2exec_tuplestore_begin_heap(
    p_0: *mut *mut Tuplestorestate,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            let kb = (sift_pg_base::pg::externs::work_mem / 2).max(64);
            *p_0 = sift_pg_base::pg::server::tuplestore_begin_heap(false, false, kb);
        })
    }
}
pub(super) unsafe fn sift_pg_f2exec_tuplestore_putvalues(
    p_0: *mut Tuplestorestate,
    p_1: *mut sift_abi::PgTupleDesc,
    p_2: *mut u64,
    p_3: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            sift_pg_base::pg::server::tuplestore_putvalues(p_0, p_1, p_2.cast(), p_3);
        })
    }
}
pub(super) unsafe fn sift_pg_f2exec_tuplestore_end(
    p_0: *mut Tuplestorestate,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            sift_pg_base::pg::server::tuplestore_end(p_0);
        })
    }
}
