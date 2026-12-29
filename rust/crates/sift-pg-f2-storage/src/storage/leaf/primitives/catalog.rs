use core::ffi::c_void;
use sift_abi::handles::{Const, RelabelType, SiftColRel, SiftColSchema};
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub fn sift_pg_f2agg_mem_allocset_exact_create(p_0: *mut *mut sift_abi::HostMemCtx, p_1: *mut core::ffi::c_char);
    pub(super) fn sift_pg_f2agg_alloc_set_context_create_internal(p_0: *mut *mut sift_abi::HostMemCtx, p_1: *mut core::ffi::c_char);
    pub(super) fn sift_pg_f2agg_mem_init(p_0: *mut sift_abi::HostMemTracker, p_1: *mut core::ffi::c_char, p_2: *mut sift_abi::HostMemCtx, s_0: i32, s_1: i32, s_2: i32, b_0: bool);
    pub(super) fn sift_pg_f2agg_mem_end(p_0: *mut sift_abi::HostMemTracker);
    pub(super) fn sift_pg_f2agg_mem_would_exceed(p_0: *mut sift_abi::HostMemTracker, u_0: u64, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_mem_alloc(p_0: *mut *mut sift_abi::HostMemTracker, u_0: u64);
    pub(super) fn sift_pg_f2agg_mem_pressure(p_0: *mut sift_abi::HostMemTracker, w_0: *mut u32, b_0: bool);
    pub(super) fn sift_pg_f2agg_mem_used(p_0: *mut sift_abi::HostMemTracker, u_0: *mut u64);
    pub(super) fn sift_pg_f2agg_mem_budget_bytes(u_0: *mut u64, s_0: i32, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2agg_mem_init_sub(p_0: *mut sift_abi::HostMemTracker, p_1: *mut core::ffi::c_char, p_2: *mut sift_abi::HostMemCtx, u_0: u64, b_0: bool);
    pub(super) fn sift_pg_f2agg_mem_init_3_8(p_0: *mut *mut sift_abi::HostMemTracker);
    pub(super) fn sift_pg_f2agg_mem_end_3_9(p_0: *mut sift_abi::HostMemTracker);
    pub fn sift_pg_f2agg_list_append_unique_ptr(p_0: *mut *mut sift_abi::PgList, p_1: *mut c_void);
    pub(super) fn sift_pg_f2agg_oid_is_valid(p_0: *mut *mut sift_abi::PgList, w_1: u32);
    pub(super) fn sift_pg_f2agg_list_make1(p_0: *mut *mut sift_abi::PgList, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut c_void, p_4: *mut c_void, s_0: i32);
    pub(super) fn sift_pg_f2agg_lappend_int_10_14(p_0: *mut *mut sift_abi::PgList, i_0: i64, i_1: i64, s_0: i32, s_1: i32, s_2: i32, s_3: i32);
    pub(super) fn sift_pg_f2agg_bms_copy(p_0: *mut *mut sift_abi::PgBitmapset);
    pub(super) fn sift_pg_f2agg_bms_del_member(p_0: *mut *mut sift_abi::PgBitmapset, s_0: i32);
    pub(super) fn sift_pg_f2agg_bms_equal(p_0: *mut sift_abi::PgBitmapset, p_1: *mut sift_abi::PgBitmapset, b_0: *mut bool);
    pub(super) fn sift_pg_f2agg_pull_varattnos(p_0: *mut *mut sift_abi::PgBitmapset, p_1: *mut sift_abi::PgNode, w_1: u32);
    pub fn sift_pg_f2agg_pstrdup(p_0: *mut *mut core::ffi::c_char);
    pub(super) fn sift_pg_f2agg_make_string(p_0: *mut *mut core::ffi::c_char, b_0: bool);
    pub(super) fn sift_pg_f2agg_make_bool_const(p_0: *mut *mut sift_abi::PgNode, b_0: bool, b_1: bool);
    pub(super) fn sift_pg_f2agg_make_null_const(p_0: *mut *mut Const, w_1: u32);
    pub fn sift_pg_f2agg_try_index_open_nowait(p_0: *mut *mut c_void, w_1: u32, s_0: i32, b_0: *mut bool);
    #[link_name = "sift_pg_table_close"]
    pub fn sift_pg_f2agg_table_close(p_0: *mut sift_abi::HostRel, s_0: i32);
    #[link_name = "sift_pg_index_close"]
    pub fn sift_pg_f2agg_index_close(p_0: *mut sift_abi::HostRel, s_0: i32);
    #[link_name = "sift_pg_relation_close"]
    pub fn sift_pg_f2agg_relation_close(p_0: *mut sift_abi::HostRel, s_0: i32);
    pub(super) fn sift_pg_f2agg_relation_get_descr(p_0: *mut *mut sift_abi::HostRel, p_1: *mut *mut sift_abi::PgTupleDesc, p_2: *mut *mut core::ffi::c_char, p_3: *mut *mut i16, u_0: *mut u64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, w_3: *mut u32, w_4: *mut u32, w_5: *mut u32, s_0: *mut i32, s_1: *mut i32, s_2: *mut i32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool, b_3: *mut bool, b_4: *mut bool, f_0: *mut f64);
    pub(super) fn sift_pg_f2agg_catalog(p_0: *mut *mut sift_abi::HostRel, p_1: *mut *mut sift_abi::PgList, p_2: *mut *mut core::ffi::c_char, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool);
    pub(super) fn sift_pg_f2agg_relation_get_descr_21_2(p_0: *mut sift_abi::HostRel, s_0: i32, s_1: *mut i32);
    pub(super) fn sift_pg_f2agg_rd_index(p_0: *mut sift_abi::HostRel, s_0: i32, s_1: *mut i32);
    pub fn sift_pg_f2agg_relid_relam(w_0: *mut u32, w_1: u32);
    pub(super) fn sift_pg_f2agg_oid_is_valid_21_6(p_0: *mut core::ffi::c_char, p_1: *mut core::ffi::c_char, w_0: *mut u32);
    pub(super) fn sift_pg_f2agg_pgstat_count_index_scan(p_0: *mut sift_abi::HostRel);
    pub(super) fn sift_pg_f2agg_tuple_desc_attr(p_0: *mut *mut sift_abi::PgTupleDesc, w_0: *mut u32, s_0: *mut i32, s_1: *mut i32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool);
    pub(super) fn sift_pg_f2agg_relation_get_index_list(p_0: *mut *mut sift_abi::HostRel);
    pub(super) fn sift_pg_f2agg_f2_store_open(p_0: *mut *mut sift_abi::HostRel, p_1: *mut *mut SiftColSchema, p_2: *mut *mut i32, p_3: *mut *mut c_void, p_4: *mut *mut bool, p_5: *mut *mut u16, p_6: *mut *mut SiftColRel, w_0: *mut u32, s_0: *mut i32, s_1: *mut i32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool);
}
#[inline]
unsafe fn pg_try_status(err: *mut SiftErrBuf, f: impl FnOnce()) -> SiftStatus {
    match unsafe { sift_pg_base::pg::pg_try_call(f) } {
        Ok(()) => SiftStatus::Ok,
        Err(e) => crate::guard::write_err_buf(err, &e),
    }
}
pub(super) unsafe fn sift_pg_f2agg_mem_allocset_create(
    p_0: *mut *mut sift_abi::HostMemCtx,
    p_1: *mut core::ffi::c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            let cx = if (*p_0).is_null() {
                sift_pg_base::pg::externs::CurrentMemoryContext
            } else {
                *p_0
            };
            *p_0 = crate::host::sift_mem_allocset_create(cx, p_1);
        })
    }
}
pub(super) unsafe fn sift_pg_f2agg_cache_create_context(
    p_0: *mut *mut sift_abi::HostMemCtx,
    p_1: *mut core::ffi::c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = crate::host::sift_cache_create_context(p_1);
        })
    }
}
pub(super) unsafe fn sift_pg_f2agg_cache_create_context_in(
    p_0: *mut *mut sift_abi::HostMemCtx,
    p_1: *mut core::ffi::c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            let cx = if (*p_0).is_null() {
                sift_pg_base::pg::externs::CurrentMemoryContext
            } else {
                *p_0
            };
            *p_0 = crate::host::sift_cache_create_context_in(cx, p_1);
        })
    }
}
pub(super) unsafe fn sift_pg_f2agg_list_nth_oid(
    p_0: *mut sift_abi::PgList,
    w_0: *mut u32,
    s_0: i32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *w_0 = sift_pg_base::pg::list_nth_oid(p_0, s_0 as usize).unwrap_or(0) };
    SiftStatus::Ok
}
pub unsafe fn sift_pg_f2agg_lappend(
    p_0: *mut *mut sift_abi::PgList,
    p_1: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::server::lappend(*p_0, p_1);
        })
    }
}
pub unsafe fn sift_pg_f2agg_lappend_oid(
    p_0: *mut *mut sift_abi::PgList,
    w_1: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::server::lappend_oid(*p_0, w_1);
        })
    }
}
pub(super) unsafe fn sift_pg_f2agg_lappend_int(
    p_0: *mut *mut sift_abi::PgList,
    s_0: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::server::lappend_int(*p_0, s_0);
        })
    }
}
pub(super) unsafe fn sift_pg_f2agg_list_concat_copy(
    p_0: *mut *mut sift_abi::PgList,
    p_1: *mut sift_abi::PgList,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::server::list_concat_copy(*p_0, p_1);
        })
    }
}
pub(super) unsafe fn sift_pg_f2agg_list_member(
    p_0: *mut sift_abi::PgList,
    p_1: *mut c_void,
    b_0: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *b_0 = sift_pg_base::pg::server::list_member(p_0, p_1);
        })
    }
}
pub(super) unsafe fn sift_pg_f2agg_bms_next_member(
    p_0: *mut sift_abi::PgBitmapset,
    s_0: *mut i32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *s_0 = sift_pg_base::pg::externs::bms_next_member(p_0, *s_0) };
    SiftStatus::Ok
}
pub(super) unsafe fn sift_pg_f2agg_pull_var_clause(
    p_0: *mut *mut sift_abi::PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let flags = sift_pg_base::sys::pg_layout().pvc_recurse_placeholders;
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::server::pull_var_clause(*p_0, flags).cast();
        })
    }
}
pub unsafe fn sift_pg_f2agg_str_val(
    p_0: *mut *mut sift_abi::PgNode,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *p_0 = sift_pg_base::sys::pg_str_value((*p_0).cast()).cast() };
    SiftStatus::Ok
}
pub(super) unsafe fn sift_pg_f2agg_int_val(
    p_0: *mut sift_abi::PgNode,
    s_0: *mut i32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *s_0 = sift_pg_base::sys::pg_int_value(p_0.cast()) };
    SiftStatus::Ok
}
pub unsafe fn sift_pg_f2agg_copy_object(p_0: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::server::copyObjectImpl((*p_0).cast()).cast();
        })
    }
}
pub(super) unsafe fn sift_pg_f2agg_make_const(
    p_0: *mut *mut Const,
    u_0: u64,
    w_1: u32,
    w_2: u32,
    s_0: i32,
    s_1: i32,
    b_0: bool,
    b_1: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::server::makeConst(w_1, s_0, w_2, s_1, u_0, b_0, b_1);
        })
    }
}
pub(super) unsafe fn sift_pg_f2agg_make_func_expr(
    p_0: *mut *mut sift_abi::PgList,
    w_1: u32,
    w_2: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::server::makeFuncExpr(w_1, w_2, *p_0, 0, 0, 0).cast();
        })
    }
}
pub(super) unsafe fn sift_pg_f2agg_make_relabel_type(
    p_0: *mut *mut sift_abi::handles::Expr,
    p_1: *mut RelabelType,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            let r = p_1.cast::<sift_pg_base::sys::RelabelType>();
            *p_0 = sift_pg_base::pg::externs::makeRelabelType(
                (*p_0).cast(),
                sift_pg_base::sys::pg_relabel_resulttype(r),
                sift_pg_base::sys::pg_relabel_resulttypmod(r),
                sift_pg_base::sys::pg_relabel_resultcollid(r),
                sift_pg_base::sys::pg_relabel_format(r),
            )
            .cast();
        })
    }
}
pub unsafe fn sift_pg_f2agg_table_open(
    p_0: *mut *mut c_void,
    w_1: u32,
    s_0: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::server::table_open(w_1, s_0).cast();
        })
    }
}
pub unsafe fn sift_pg_f2agg_index_open(
    p_0: *mut *mut c_void,
    w_1: u32,
    s_0: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::server::index_open(w_1, s_0).cast();
        })
    }
}
pub unsafe fn sift_pg_f2agg_relation_open(
    p_0: *mut *mut c_void,
    w_1: u32,
    s_0: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::server::relation_open(w_1, s_0).cast();
        })
    }
}
pub(super) unsafe fn sift_pg_f2agg_try_relation_open(
    p_0: *mut *mut sift_abi::HostRel,
    w_1: u32,
    s_0: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::externs::try_relation_open(w_1, s_0);
        })
    }
}
pub(super) unsafe fn sift_pg_f2agg_try_index_open(
    p_0: *mut *mut sift_abi::HostRel,
    w_1: u32,
    s_0: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::server::try_index_open(w_1, s_0);
        })
    }
}
pub unsafe fn sift_pg_f2agg_get_rel_name(
    p_0: *mut *mut c_void,
    w_1: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::externs::get_rel_name(w_1).cast();
        })
    }
}
pub(super) unsafe fn sift_pg_f2agg_get_atttype(
    w_0: *mut u32,
    w_1: u32,
    s_0: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *w_0 = sift_pg_base::pg::externs::get_atttype(w_1, s_0 as i16);
        })
    }
}
