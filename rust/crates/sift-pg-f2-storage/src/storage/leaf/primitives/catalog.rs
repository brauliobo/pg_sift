use core::ffi::c_void;
use sift_abi::handles::{Const, RelabelType, SiftColRel, SiftColSchema};
use sift_abi::{HostMemCtx, HostRel, PgBitmapset, PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::{externs, list_nth_oid, server};
use sift_pg_base::sys;

sift_pg_base::pg_status! {
    pub fn sift_pg_f2agg_mem_allocset_exact_create(p_0: *mut *mut HostMemCtx, p_1: *mut core::ffi::c_char);
    pub(super) fn sift_pg_f2agg_alloc_set_context_create_internal(p_0: *mut *mut HostMemCtx, p_1: *mut core::ffi::c_char);
    pub(super) fn sift_pg_f2agg_mem_init(p_0: *mut sift_abi::HostMemTracker, p_1: *mut core::ffi::c_char, p_2: *mut HostMemCtx, s_0: i32, s_1: i32, s_2: i32, b_0: bool);
    pub(super) fn sift_pg_f2agg_mem_end(p_0: *mut sift_abi::HostMemTracker);
    pub(super) fn sift_pg_f2agg_mem_would_exceed(p_0: *mut sift_abi::HostMemTracker, u_0: u64, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_mem_alloc(p_0: *mut *mut sift_abi::HostMemTracker, u_0: u64);
    pub(super) fn sift_pg_f2agg_mem_pressure(p_0: *mut sift_abi::HostMemTracker, w_0: *mut u32, b_0: bool);
    pub(super) fn sift_pg_f2agg_mem_used(p_0: *mut sift_abi::HostMemTracker, u_0: *mut u64);
    pub(super) fn sift_pg_f2agg_mem_budget_bytes(u_0: *mut u64, s_0: i32, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2agg_mem_init_sub(p_0: *mut sift_abi::HostMemTracker, p_1: *mut core::ffi::c_char, p_2: *mut HostMemCtx, u_0: u64, b_0: bool);
    pub(super) fn sift_pg_f2agg_mem_init_3_8(p_0: *mut *mut sift_abi::HostMemTracker);
    pub(super) fn sift_pg_f2agg_mem_end_3_9(p_0: *mut sift_abi::HostMemTracker);
    pub fn sift_pg_f2agg_list_append_unique_ptr(p_0: *mut *mut PgList, p_1: *mut c_void);
    pub(super) fn sift_pg_f2agg_oid_is_valid(p_0: *mut *mut PgList, w_1: u32);
    pub(super) fn sift_pg_f2agg_list_make1(p_0: *mut *mut PgList, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut c_void, p_4: *mut c_void, s_0: i32);
    pub(super) fn sift_pg_f2agg_lappend_int_10_14(p_0: *mut *mut PgList, i_0: i64, i_1: i64, s_0: i32, s_1: i32, s_2: i32, s_3: i32);
    pub(super) fn sift_pg_f2agg_bms_copy(p_0: *mut *mut PgBitmapset);
    pub(super) fn sift_pg_f2agg_bms_del_member(p_0: *mut *mut PgBitmapset, s_0: i32);
    pub(super) fn sift_pg_f2agg_bms_equal(p_0: *mut PgBitmapset, p_1: *mut PgBitmapset, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_pull_varattnos(p_0: *mut *mut PgBitmapset, p_1: *mut PgNode, w_1: u32);
    pub fn sift_pg_f2agg_pstrdup(p_0: *mut *mut core::ffi::c_char);
    pub(super) fn sift_pg_f2agg_make_string(p_0: *mut *mut core::ffi::c_char, b_0: bool);
    pub(super) fn sift_pg_f2agg_make_bool_const(p_0: *mut *mut PgNode, b_0: bool, b_1: bool);
    pub fn sift_pg_f2agg_try_index_open_nowait(p_0: *mut *mut c_void, w_1: u32, s_0: i32, b_0: *mut bool);
    #[link_name = "sift_pg_table_close"]
    pub fn sift_pg_f2agg_table_close(p_0: *mut HostRel, s_0: i32);
    #[link_name = "sift_pg_index_close"]
    pub fn sift_pg_f2agg_index_close(p_0: *mut HostRel, s_0: i32);
    #[link_name = "sift_pg_relation_close"]
    pub fn sift_pg_f2agg_relation_close(p_0: *mut HostRel, s_0: i32);
    pub(super) fn sift_pg_f2agg_relation_get_descr(p_0: *mut *mut HostRel, p_1: *mut *mut sift_abi::PgTupleDesc, p_2: *mut *mut core::ffi::c_char, p_3: *mut *mut i16, u_0: *mut u64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, w_3: *mut u32, w_4: *mut u32, w_5: *mut u32, s_0: *mut i32, s_1: *mut i32, s_2: *mut i32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool, b_3: *mut bool, b_4: *mut bool, f_0: *mut f64);
    pub(super) fn sift_pg_f2agg_catalog(p_0: *mut *mut HostRel, p_1: *mut *mut PgList, p_2: *mut *mut core::ffi::c_char, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool);
    pub(super) fn sift_pg_f2agg_relation_get_descr_21_2(p_0: *mut HostRel, s_0: i32, s_1: *mut i32);
    pub(super) fn sift_pg_f2agg_rd_index(p_0: *mut HostRel, s_0: i32, s_1: *mut i32);
    pub fn sift_pg_f2agg_relid_relam(w_0: *mut u32, w_1: u32);
    pub(super) fn sift_pg_f2agg_oid_is_valid_21_6(p_0: *mut core::ffi::c_char, p_1: *mut core::ffi::c_char, w_0: *mut u32);
    pub(super) fn sift_pg_f2agg_pgstat_count_index_scan(p_0: *mut HostRel);
    pub(super) fn sift_pg_f2agg_tuple_desc_attr(p_0: *mut *mut sift_abi::PgTupleDesc, w_0: *mut u32, s_0: *mut i32, s_1: *mut i32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool);
    pub(super) fn sift_pg_f2agg_f2_store_open(p_0: *mut *mut HostRel, p_1: *mut *mut SiftColSchema, p_2: *mut *mut i32, p_3: *mut *mut c_void, p_4: *mut *mut bool, p_5: *mut *mut u16, p_6: *mut *mut SiftColRel, w_0: *mut u32, s_0: *mut i32, s_1: *mut i32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool);
}

unsafe extern "C" {
    fn makeNullConst(consttype: u32, consttypmod: i32, constcollid: u32) -> *mut Const;
}

#[inline]
unsafe fn or_cur(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    if cx.is_null() {
        unsafe { externs::CurrentMemoryContext }
    } else {
        cx
    }
}

sift_pg_base::pg_try_status_fns! {
    pub(super) sift_pg_f2agg_mem_allocset_create(p_0: *mut *mut HostMemCtx, p_1: *mut core::ffi::c_char) => *p_0 = crate::host::sift_mem_allocset_create(or_cur(*p_0), p_1);
    pub(super) sift_pg_f2agg_cache_create_context(p_0: *mut *mut HostMemCtx, p_1: *mut core::ffi::c_char) => *p_0 = crate::host::sift_cache_create_context(p_1);
    pub(super) sift_pg_f2agg_cache_create_context_in(p_0: *mut *mut HostMemCtx, p_1: *mut core::ffi::c_char) => *p_0 = crate::host::sift_cache_create_context_in(or_cur(*p_0), p_1);
    pub sift_pg_f2agg_lappend(p_0: *mut *mut PgList, p_1: *mut c_void) => *p_0 = server::lappend(*p_0, p_1);
    pub sift_pg_f2agg_lappend_oid(p_0: *mut *mut PgList, w_1: u32) => *p_0 = server::lappend_oid(*p_0, w_1);
    pub(super) sift_pg_f2agg_lappend_int(p_0: *mut *mut PgList, s_0: i32) => *p_0 = server::lappend_int(*p_0, s_0);
    pub(super) sift_pg_f2agg_list_concat_copy(p_0: *mut *mut PgList, p_1: *mut PgList) => *p_0 = server::list_concat_copy(*p_0, p_1);
    pub(super) sift_pg_f2agg_list_member(p_0: *mut PgList, p_1: *mut c_void, b_0: *mut bool) => *b_0 = server::list_member(p_0, p_1);
    pub(super) sift_pg_f2agg_pull_var_clause(p_0: *mut *mut PgNode) => *p_0 = server::pull_var_clause(*p_0, sys::pg_layout().pvc_recurse_placeholders).cast();
    pub sift_pg_f2agg_copy_object(p_0: *mut *mut c_void) => { let p = *p_0; *p_0 = server::copyObjectImpl(p.cast()).cast(); };
    pub(super) sift_pg_f2agg_make_const(p_0: *mut *mut Const, u_0: u64, w_1: u32, w_2: u32, s_0: i32, s_1: i32, b_0: bool, b_1: bool) => *p_0 = server::makeConst(w_1, s_0, w_2, s_1, u_0, b_0, b_1);
    pub(super) sift_pg_f2agg_make_func_expr(p_0: *mut *mut PgList, w_1: u32, w_2: u32) => *p_0 = server::makeFuncExpr(w_1, w_2, *p_0, 0, 0, 0).cast();
    pub(super) sift_pg_f2agg_make_relabel_type(p_0: *mut *mut sift_abi::handles::Expr, p_1: *mut RelabelType) => {
        let (e, r) = (*p_0, p_1.cast::<sys::RelabelType>());
        *p_0 = externs::makeRelabelType(e.cast(), sys::pg_relabel_resulttype(r), sys::pg_relabel_resulttypmod(r), sys::pg_relabel_resultcollid(r), sys::pg_relabel_format(r)).cast();
    };
    pub sift_pg_f2agg_table_open(p_0: *mut *mut c_void, w_1: u32, s_0: i32) => *p_0 = server::table_open(w_1, s_0).cast();
    pub sift_pg_f2agg_index_open(p_0: *mut *mut c_void, w_1: u32, s_0: i32) => *p_0 = server::index_open(w_1, s_0).cast();
    pub sift_pg_f2agg_relation_open(p_0: *mut *mut c_void, w_1: u32, s_0: i32) => *p_0 = server::relation_open(w_1, s_0).cast();
    pub(super) sift_pg_f2agg_try_relation_open(p_0: *mut *mut HostRel, w_1: u32, s_0: i32) => *p_0 = externs::try_relation_open(w_1, s_0);
    pub(super) sift_pg_f2agg_try_index_open(p_0: *mut *mut HostRel, w_1: u32, s_0: i32) => *p_0 = server::try_index_open(w_1, s_0);
    pub sift_pg_f2agg_get_rel_name(p_0: *mut *mut c_void, w_1: u32) => *p_0 = externs::get_rel_name(w_1).cast();
    pub(super) sift_pg_f2agg_get_atttype(w_0: *mut u32, w_1: u32, s_0: i32) => *w_0 = externs::get_atttype(w_1, s_0 as i16);
    pub(super) sift_pg_f2agg_make_null_const(p_0: *mut *mut Const, w_1: u32) => *p_0 = makeNullConst(w_1, -1, 0);
    pub(super) sift_pg_f2agg_relation_get_index_list(p_0: *mut *mut HostRel) => { let rel = *p_0; *p_0 = externs::RelationGetIndexList(rel).cast(); };
}

sift_pg_base::pg_plain_fns! {
    pub(super) sift_pg_f2agg_list_nth_oid(p_0: *mut PgList, w_0: *mut u32, s_0: i32, _err: *mut SiftErrBuf) -> SiftStatus => { *w_0 = list_nth_oid(p_0, s_0 as usize).unwrap_or(0); SiftStatus::Ok };
    pub(super) sift_pg_f2agg_bms_next_member(p_0: *mut PgBitmapset, s_0: *mut i32, _err: *mut SiftErrBuf) -> SiftStatus => { *s_0 = sift_pg_base::pg::ast::bms_iter(p_0.cast()).find(|&x| x > *s_0).unwrap_or(-1); SiftStatus::Ok };
    pub sift_pg_f2agg_str_val(p_0: *mut *mut PgNode, _err: *mut SiftErrBuf) -> SiftStatus => { let n = *p_0; *p_0 = sys::pg_str_value(n.cast()).cast(); SiftStatus::Ok };
    pub(super) sift_pg_f2agg_int_val(p_0: *mut PgNode, s_0: *mut i32, _err: *mut SiftErrBuf) -> SiftStatus => { *s_0 = sys::pg_int_value(p_0.cast()); SiftStatus::Ok };
}
