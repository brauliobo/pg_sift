//! Direct `sift-pg-sys` and `sift-pg-base::pg` implementations replacing C leaf wrappers
//! for `sift-pg-f1`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::handles::{BoolExpr, Const, Expr, FromExpr, IndexPath, Path};
use sift_abi::{
    HostCallInfo, HostIndexOptInfo, HostMemCtx, HostPlannerInfo, HostRel, HostRelOptInfo, HostSlot,
    HostSnap, PgBitmapset, PgExecutorState, PgList, PgNode, PgTupleDesc, SiftErrBuf, SiftStatus,
};
use sift_host::SiftError;
use sift_pg_base::pg::{ast, buf, externs as pg_externs, pg_try_call, server as pg_server};
use sift_pg_base::sys as pg_sys;
use sift_pg_col::pg_prim::pg_try_eb;

pub(crate) mod raw_direct {
    use super::*;

    #[inline]
    pub(crate) unsafe fn predicate_lock_relation(
        heap: *mut HostRel,
        snapshot: *mut HostSnap,
        err: *mut SiftErrBuf,
    ) -> (SiftStatus, ()) {
        let st = unsafe { pg_try_eb(err, || pg_server::PredicateLockRelation(heap, snapshot)) };
        (st, ())
    }

    #[inline]
    pub(crate) unsafe fn try_index_open(
        indexoid: u64,
        num: i64,
        err: *mut SiftErrBuf,
    ) -> (SiftStatus, *mut HostRel) {
        let mut out = ptr::null_mut();
        let st = unsafe {
            pg_try_eb(err, || {
                out = pg_server::try_index_open(indexoid as u32, num as c_int);
            })
        };
        (st, out)
    }

    #[inline]
    pub(crate) unsafe fn try_relation_open(
        oindex: u64,
        num: i64,
        err: *mut SiftErrBuf,
    ) -> (SiftStatus, *mut HostRel) {
        let mut out = ptr::null_mut();
        let st = unsafe {
            pg_try_eb(err, || {
                out = pg_externs::try_relation_open(oindex as u32, num as c_int);
            })
        };
        (st, out)
    }

    #[inline]
    pub(crate) unsafe fn memory_context_strdup(
        cx: *mut HostMemCtx,
        qc: *mut c_char,
        err: *mut SiftErrBuf,
    ) -> (SiftStatus, *mut c_char) {
        let mut out = ptr::null_mut();
        let st = unsafe {
            pg_try_eb(err, || {
                out = pg_externs::MemoryContextStrdup(cx, qc);
            })
        };
        (st, out)
    }

    #[inline]
    pub(crate) unsafe fn maint_release_buffer(
        vmbuf: i64,
        err: *mut SiftErrBuf,
    ) -> (SiftStatus, ()) {
        let st = unsafe {
            pg_try_eb(err, || {
                if (vmbuf as c_int) != 0 {
                    pg_externs::ReleaseBuffer(vmbuf as c_int);
                }
            })
        };
        (st, ())
    }

    #[inline]
    pub(crate) unsafe fn list_free_deep(
        trigs: *mut PgList,
        err: *mut SiftErrBuf,
    ) -> (SiftStatus, ()) {
        let st = unsafe { pg_try_eb(err, || pg_externs::list_free_deep(trigs.cast())) };
        (st, ())
    }

    #[inline]
    pub(crate) unsafe fn slot_drop(slot: *mut HostSlot, err: *mut SiftErrBuf) -> (SiftStatus, ()) {
        let st = unsafe { pg_try_eb(err, || pg_server::ExecDropSingleTupleTableSlot(slot)) };
        (st, ())
    }

    #[inline]
    pub(crate) unsafe fn snapshot_slot_drop(
        slot: *mut HostSlot,
        tmp_snap: *mut HostSnap,
        err: *mut SiftErrBuf,
    ) -> (SiftStatus, ()) {
        let st = unsafe {
            pg_try_eb(err, || {
                pg_server::ExecDropSingleTupleTableSlot(slot);
                pg_externs::UnregisterSnapshot(tmp_snap);
            })
        };
        (st, ())
    }

    #[inline]
    pub(crate) unsafe fn table_open(
        relid: u64,
        err: *mut SiftErrBuf,
    ) -> (SiftStatus, *mut HostRel) {
        let mut out = ptr::null_mut();
        let st = unsafe {
            pg_try_eb(err, || {
                out = pg_server::table_open(relid as u32, 1);
            })
        };
        (st, out)
    }

    #[inline]
    pub(crate) unsafe fn index_open(
        pred_index: u64,
        err: *mut SiftErrBuf,
    ) -> (SiftStatus, *mut HostRel) {
        let mut out = ptr::null_mut();
        let st = unsafe {
            pg_try_eb(err, || {
                out = pg_server::index_open(pred_index as u32, 1);
            })
        };
        (st, out)
    }

    #[inline]
    pub(crate) unsafe fn index_get_relation(
        indexoid: u64,
        flag: bool,
        err: *mut SiftErrBuf,
    ) -> (SiftStatus, u64) {
        let mut out = 0u64;
        let st = unsafe {
            pg_try_eb(err, || {
                out = pg_externs::IndexGetRelation(indexoid as u32, flag) as u64;
            })
        };
        (st, out)
    }

    #[inline]
    pub(crate) unsafe fn relation_close(
        rel: *mut HostRel,
        err: *mut SiftErrBuf,
    ) -> (SiftStatus, ()) {
        let st = unsafe { pg_try_eb(err, || pg_externs::RelationClose(rel)) };
        (st, ())
    }
}

#[inline]
pub(crate) unsafe fn reltuples(rel: *mut HostRel) -> f64 {
    unsafe { pg_sys::pg_pg_class_tuples(pg_sys::pg_relation_class(rel.cast())) as f64 }
}

#[inline]
pub(crate) unsafe fn reader_attname(desc: *mut PgTupleDesc, attno: i64) -> *mut c_char {
    unsafe {
        let att = pg_sys::pg_tupdesc_full_attr(desc.cast(), (attno - 1) as usize);
        att.byte_add(pg_sys::pg_layout().att_name)
            .cast::<c_char>()
            .cast_mut()
    }
}

#[inline]
pub(crate) unsafe fn a_inval_counter() -> u64 {
    unsafe { pg_externs::SharedInvalidMessageCounter }
}

#[inline]
pub(crate) unsafe fn es_snapshot(estate: *mut PgExecutorState) -> (*mut HostMemCtx, *mut HostSnap) {
    unsafe {
        (
            pg_sys::pg_estate_query_cxt(estate.cast()),
            pg_sys::pg_estate_snapshot(estate.cast()).cast(),
        )
    }
}

#[inline]
pub(crate) unsafe fn constvalue(c_ptr: *mut Const) -> u64 {
    unsafe { pg_sys::pg_const_value(c_ptr.cast()) as u64 }
}

#[inline]
pub(crate) unsafe fn varattno(ptr: *mut c_void) -> u64 {
    unsafe {
        if !ptr.is_null() && pg_sys::pg_node_tag(ptr.cast()) == pg_sys::pg_layout().t_var {
            pg_sys::pg_var_attno(ptr.cast()) as i64 as u64
        } else {
            0
        }
    }
}

#[inline]
pub(crate) unsafe fn get_memory_chunk_context(ptr: *mut c_void) -> *mut HostMemCtx {
    unsafe { pg_externs::sift_r3_host_mcxt_chunk_ctx(ptr.cast()) }
}

#[inline]
pub(crate) unsafe fn reader_xmin(src: *mut HostSnap) -> (u64, i64) {
    unsafe {
        let xmin = pg_sys::pg_snap_xmin(src.cast()) as u64;
        let stype = src
            .byte_add(pg_sys::pg_layout().snap_type)
            .cast::<i32>()
            .read() as i64;
        (xmin, stype)
    }
}

#[inline]
pub(crate) unsafe fn relation_locator(
    loc: *mut c_void,
    ptr: *mut HostRel,
) -> (u64, *mut CRelFileLocator) {
    unsafe {
        let layout = pg_sys::pg_layout();
        let out = loc.cast::<CRelFileLocator>();
        (*out).spc_oid = ptr.byte_add(layout.relation_spc).cast::<u32>().read();
        (*out).db_oid = ptr.byte_add(layout.relation_db).cast::<u32>().read();
        (*out).rel_number = ptr.byte_add(layout.relation_number).cast::<u32>().read();
        (0, out)
    }
}

#[inline]
pub(crate) unsafe fn reltablespace(ptr: *mut HostRel) -> u64 {
    unsafe { pg_sys::pg_pg_class_tablespace(pg_sys::pg_relation_class(ptr.cast())) as u64 }
}

#[inline]
pub(crate) unsafe fn relation_needs_wal(ptr: *mut HostRel) -> u64 {
    unsafe {
        u64::from(pg_sys::pg_pg_class_persistence(pg_sys::pg_relation_class(ptr.cast())) == b'p')
    }
}

#[inline]
pub(crate) unsafe fn relation_uses_local_buffers(ptr: *mut HostRel) -> u64 {
    unsafe {
        u64::from(pg_sys::pg_pg_class_persistence(pg_sys::pg_relation_class(ptr.cast())) == b't')
    }
}

#[inline]
pub(crate) unsafe fn page_get_lsn(page: *mut c_char) -> u64 {
    unsafe { buf::page_lsn(page.cast()) }
}

#[inline]
pub(crate) unsafe fn is_orclause(ptr: *mut c_void) -> u64 {
    unsafe {
        let layout = pg_sys::pg_layout();
        u64::from(
            !ptr.is_null()
                && pg_sys::pg_node_tag(ptr.cast()) == layout.t_boolexpr
                && pg_sys::pg_bool_op(ptr.cast()) == layout.or_expr,
        )
    }
}

#[inline]
pub(crate) unsafe fn args(ptr: *mut BoolExpr) -> *mut PgList {
    unsafe { pg_sys::pg_bool_args(ptr.cast()).cast() }
}

#[inline]
pub(crate) unsafe fn clauselist_selectivity(
    root: *mut HostPlannerInfo,
    clauses: *mut PgList,
    relid: u32,
) -> Result<f64, SiftError> {
    unsafe {
        pg_try_call(|| {
            pg_server::clauselist_selectivity(root, clauses, relid as c_int, 0, ptr::null_mut())
        })
    }
}

#[inline]
pub(crate) unsafe fn contain_volatile_functions(clause: *mut PgNode) -> Result<bool, SiftError> {
    unsafe { pg_try_call(|| pg_server::contain_volatile_functions(clause)) }
}

#[inline]
pub(crate) unsafe fn contain_vars_of_level(ptr: *mut PgNode) -> Result<bool, SiftError> {
    unsafe { pg_try_call(|| pg_externs::contain_vars_of_level(ptr.cast(), 0)) }
}

#[inline]
pub(crate) unsafe fn scan_equal(rom: *mut c_void, path: *mut c_void) -> Result<bool, SiftError> {
    unsafe { pg_try_call(|| pg_server::equal(rom.cast(), path.cast())) }
}

#[inline]
pub(crate) unsafe fn expr_type(clause: *mut PgNode) -> Result<u32, SiftError> {
    unsafe { pg_try_call(|| pg_server::exprType(clause)) }
}

#[inline]
pub(crate) unsafe fn get_element_type(rtd: u32) -> Result<u32, SiftError> {
    unsafe { pg_try_call(|| pg_externs::get_element_type(rtd)) }
}

#[inline]
pub(crate) unsafe fn get_opclass_family(ropc: u32) -> Result<u32, SiftError> {
    unsafe { pg_try_call(|| pg_externs::get_opclass_family(ropc)) }
}

#[inline]
pub(crate) unsafe fn get_op_opfamily_strategy(opno: u32, ropf: u32) -> Result<u32, SiftError> {
    unsafe { pg_try_call(|| pg_externs::get_op_opfamily_strategy(opno, ropf) as u32) }
}

pub(crate) unsafe fn inspect_node(
    ptr: *mut PgNode,
) -> Result<(i32, u32, u32, *mut c_void, bool, bool, u64, i32, i32, i32), SiftError> {
    if ptr.is_null() {
        return Ok((0, 0, 0, ptr::null_mut(), false, false, 0, 0, 0, 0));
    }
    let layout = pg_sys::pg_layout();
    let tag = unsafe { pg_sys::pg_node_tag(ptr.cast()) };
    let kind = if tag == layout.t_opexpr {
        1
    } else if tag == layout.t_scalararrayopexpr {
        2
    } else if tag == layout.t_nulltest {
        3
    } else if tag == layout.t_const {
        4
    } else if tag == layout.t_var {
        5
    } else if tag == layout.t_relabeltype {
        6
    } else if tag == layout.t_boolexpr {
        7
    } else if tag == layout.t_list {
        8
    } else if tag == layout.t_indexpath {
        9
    } else if tag == layout.t_restrictinfo {
        10
    } else if tag == layout.t_param {
        11
    } else {
        -1
    };
    let mut out_value = 0u32;
    let mut out_value2 = 0u32;
    let mut out_ptr2 = ptr::null_mut();
    let mut out_flag = false;
    let mut out_flag2 = false;
    let mut out_value3 = 0u64;
    let mut out_num2 = 0i32;
    let mut out_num3 = 0i32;
    let mut out_num4 = 0i32;
    unsafe {
        if kind == 1 || kind == 2 {
            out_value = if kind == 1 {
                pg_sys::pg_op_no(ptr.cast())
            } else {
                pg_sys::pg_saop_opno(ptr.cast())
            };
            out_value2 = if kind == 1 {
                pg_sys::pg_op_inputcollid(ptr.cast())
            } else {
                pg_sys::pg_saop_inputcollid(ptr.cast())
            };
            out_ptr2 = if kind == 1 {
                pg_sys::pg_op_args(ptr.cast()).cast()
            } else {
                pg_sys::pg_saop_args(ptr.cast()).cast()
            };
            out_flag = kind == 2 && pg_sys::pg_saop_use_or(ptr.cast());
            if out_value2 != 0 {
                let mut eb = SiftErrBuf::default();
                let det = pg_externs::sift_f2e_pg_collation_deterministic(out_value2, &mut eb);
                if eb.status != 0 {
                    return Err(crate::common::err_from_buf(
                        SiftStatus::from_u32(eb.status),
                        &eb,
                    ));
                }
                out_flag2 = det;
            }
        } else if kind == 3 {
            out_ptr2 = pg_sys::pg_null_arg(ptr.cast()).cast();
            out_flag = pg_sys::pg_null_row(ptr.cast());
            out_flag2 = pg_sys::pg_null_test(ptr.cast()) == layout.is_null;
        } else if kind == 4 {
            out_value = pg_sys::pg_const_type(ptr.cast());
            out_value3 = pg_sys::pg_const_value(ptr.cast()) as u64;
            out_flag = pg_sys::pg_const_isnull(ptr.cast());
        } else if kind == 5 {
            out_num2 = pg_sys::pg_var_no(ptr.cast());
            out_num3 = pg_sys::pg_var_attno(ptr.cast()) as i32;
            out_num4 = pg_sys::pg_var_levelsup(ptr.cast()) as i32;
            out_value = pg_sys::pg_var_type(ptr.cast());
        } else if kind == 6 || kind == 7 || kind == 10 {
            out_ptr2 = if kind == 6 {
                pg_sys::pg_relabel_arg(ptr.cast()).cast()
            } else if kind == 7 {
                pg_sys::pg_bool_args(ptr.cast()).cast()
            } else {
                pg_sys::pg_rinfo_clause(ptr.cast()).cast()
            };
            out_value = if kind == 6 {
                pg_sys::pg_relabel_resulttype(ptr.cast())
            } else {
                0
            };
            out_flag = kind == 7 && pg_sys::pg_bool_op(ptr.cast()) == layout.and_expr;
            out_flag2 = kind == 7 && pg_sys::pg_bool_op(ptr.cast()) == layout.or_expr;
        }
    }
    Ok((
        kind, out_value, out_value2, out_ptr2, out_flag, out_flag2, out_value3, out_num2, out_num3,
        out_num4,
    ))
}

#[inline]
pub(crate) unsafe fn bms_union(
    ptr2: *mut PgBitmapset,
    ptr3: *mut PgBitmapset,
) -> Result<*mut PgBitmapset, SiftError> {
    unsafe { pg_try_call(|| pg_externs::bms_union(ptr2.cast(), ptr3.cast()).cast()) }
}

#[inline]
pub(crate) unsafe fn scan_lappend(
    stored: *mut PgList,
    ptr2: *mut c_void,
) -> Result<*mut PgList, SiftError> {
    unsafe { pg_try_call(|| pg_server::lappend(stored, ptr2)) }
}

#[inline]
pub(crate) unsafe fn list_concat(
    rhq: *mut PgList,
    rsq: *mut PgList,
) -> Result<*mut PgList, SiftError> {
    unsafe { pg_try_call(|| pg_server::list_concat(rhq, rsq)) }
}

#[inline]
pub(crate) unsafe fn list_make1(ptr2: *mut c_void) -> Result<*mut PgList, SiftError> {
    unsafe { pg_try_call(|| pg_server::lappend(ptr::null_mut(), ptr2)) }
}

#[inline]
pub(crate) unsafe fn list_delete_nth_cell(
    ptr2: *mut PgList,
    num: i32,
) -> Result<*mut PgList, SiftError> {
    unsafe { pg_try_call(|| pg_externs::list_delete_nth_cell(ptr2.cast(), num).cast()) }
}

#[inline]
pub(crate) unsafe fn lappend_oid(lst: *mut PgList, value: u32) -> Result<*mut PgList, SiftError> {
    unsafe { pg_try_call(|| pg_server::lappend_oid(lst, value)) }
}

#[inline]
pub(crate) unsafe fn add_path(rel: *mut HostRel, ptr: *mut Path) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| pg_server::add_path(rel.cast(), ptr)) }
}

#[inline]
pub(crate) unsafe fn progress_increment(param: i32, delta: i64) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| pg_externs::pgstat_progress_parallel_incr_param(param, delta)) }
}

#[inline]
pub(crate) unsafe fn progress_update(param: i32, value: i64) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| pg_externs::pgstat_progress_update_param(param, value)) }
}

#[inline]
pub(crate) unsafe fn scan_free_executor_state(
    estate: *mut PgExecutorState,
) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| pg_externs::FreeExecutorState(estate)) }
}

#[inline]
pub(crate) unsafe fn path_info(
    ptr: *mut IndexPath,
) -> (
    *mut HostIndexOptInfo,
    *mut PgList,
    *mut PgList,
    *mut PgList,
    *mut PgList,
    *mut PgBitmapset,
    bool,
    bool,
    i32,
    f64,
) {
    unsafe {
        let layout = pg_sys::pg_layout();
        let ip = ptr.cast::<pg_sys::IndexPath>();
        let path = ptr.cast::<pg_sys::Path>();
        let param = pg_sys::pg_path_param(path);
        let req_outer = if param.is_null() {
            ptr::null_mut()
        } else {
            pg_sys::pg_param_outer(param).cast()
        };
        let ptype = pg_sys::pg_path_type(path);
        (
            pg_sys::pg_idxpath_indexinfo(ip).cast(),
            pg_sys::pg_idxpath_indexclauses(ip).cast(),
            pg_sys::pg_idxpath_indexorderbys(ip).cast(),
            pg_sys::pg_idxpath_indexorderbycols(ip).cast(),
            pg_sys::pg_path_keys(path).cast(),
            req_outer,
            ptype == layout.t_indexscan,
            ptype == layout.t_indexonlyscan,
            pg_sys::pg_idxpath_indexscandir(ip),
            pg_sys::pg_path_total(path),
        )
    }
}

pub(crate) unsafe fn query_info(
    ptr: *mut HostPlannerInfo,
) -> (
    *mut HostPlannerInfo,
    *mut HostRelOptInfo,
    *mut PgList,
    *mut FromExpr,
    *mut PgNode,
    *mut PgNode,
    *mut PgList,
    bool,
    bool,
    bool,
    bool,
    bool,
) {
    unsafe {
        let root = ptr.cast::<pg_sys::PlannerInfo>();
        let q = pg_sys::pg_planner_parse(root);
        let parent = pg_sys::pg_planner_parent(root);
        let sra = pg_sys::pg_planner_rels(root);
        let jt = pg_sys::pg_query_jointree(q);
        let (jt_quals, jt_from) = if jt.is_null() {
            (ptr::null_mut(), ptr::null_mut())
        } else {
            (
                pg_sys::pg_from_quals(jt).cast(),
                pg_sys::pg_from_list(jt).cast(),
            )
        };
        let parent_no_sra = !parent.is_null() && pg_sys::pg_planner_rels(parent).is_null();
        let group = pg_sys::pg_query_group_clause(q);
        let gsets = pg_sys::pg_query_grouping_sets(q);
        let dist = pg_sys::pg_query_distinct_clause(q);
        let sort = pg_sys::pg_query_sort_clause(q);
        let has_wf = pg_sys::pg_query_has_window_funcs(q);
        let has_agg_like = pg_sys::pg_query_has_aggs(q)
            || !group.is_null()
            || !gsets.is_null()
            || !dist.is_null()
            || has_wf;
        let simple_order =
            group.is_null() && gsets.is_null() && dist.is_null() && !has_wf && sort.is_null();
        let has_topn = !sort.is_null()
            && (!pg_sys::pg_query_limit_count(q).is_null()
                || !pg_sys::pg_query_limit_offset(q).is_null());
        let has_sub_or_rls =
            pg_sys::pg_query_has_sub_links(q) || pg_sys::pg_query_has_row_security(q);
        (
            parent.cast(),
            sra.cast(),
            pg_sys::pg_query_target_list(q).cast(),
            jt.cast(),
            pg_sys::pg_query_having_qual(q).cast(),
            jt_quals,
            jt_from,
            parent_no_sra,
            has_agg_like,
            simple_order,
            has_topn,
            has_sub_or_rls,
        )
    }
}

#[inline]
pub(crate) unsafe fn pseudoconstant(ptr: *mut c_void) -> (*mut Expr, *mut PgBitmapset, bool) {
    unsafe {
        let ri = ptr.cast::<pg_sys::RestrictInfo>();
        (
            pg_sys::pg_rinfo_clause(ri).cast(),
            pg_sys::pg_rinfo_required_relids(ri).cast(),
            pg_sys::pg_rinfo_pseudoconstant(ri),
        )
    }
}

#[inline]
pub(crate) unsafe fn resname(te0: *mut c_void) -> (*mut Expr, *mut c_char) {
    unsafe {
        let te = te0.cast::<pg_sys::TargetEntry>();
        (
            pg_sys::pg_tle_expr(te).cast(),
            pg_sys::pg_tle_resname(te).cast(),
        )
    }
}

#[inline]
pub(crate) unsafe fn bms_is_member(num: i32, sc: *mut PgBitmapset) -> bool {
    unsafe { pg_externs::bms_is_member(num, sc) }
}

#[inline]
pub(crate) unsafe fn bms_is_empty(ptr: *mut c_void) -> bool {
    unsafe { ast::bms_is_empty(ptr.cast()) }
}

#[inline]
pub(crate) unsafe fn bms_next_member(atts: *mut PgBitmapset, an: i32) -> i32 {
    unsafe { pg_externs::bms_next_member(atts, an) }
}

#[cfg(feature = "testing")]
#[inline]
pub(crate) unsafe fn scan_get_current_statement_start_timestamp() -> (i64, *mut HostMemCtx, u64) {
    unsafe {
        let ts = pg_externs::GetCurrentStatementStartTimestamp();
        let top = pg_externs::TopMemoryContext;
        let alloc = pg_externs::MemoryContextMemAllocated(top, true) as u64;
        (ts, top, alloc)
    }
}

#[inline]
pub(crate) unsafe fn cstring_to_text_with_len(
    ptr: *mut c_char,
    len: u64,
) -> Result<u64, SiftError> {
    unsafe { pg_try_call(|| pg_server::cstring_to_text_with_len(ptr, len as c_int) as u64) }
}

#[inline]
pub(crate) unsafe fn equal(path: *mut PgList, lpath: *mut c_void) -> Result<u64, SiftError> {
    unsafe {
        pg_try_call(|| {
            let len = pg_sys::pg_list_len(path.cast()) as c_int;
            let head = pg_server::list_copy_head(path, len - 1);
            u64::from(pg_server::equal(head.cast(), lpath.cast()))
        })
    }
}

#[inline]
pub(crate) unsafe fn get_typlenbyval(
    typid: u64,
    typlen: *mut i16,
    typbyval: *mut bool,
) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| pg_server::get_typlenbyval(typid as u32, typlen, typbyval)) }
}

#[inline]
pub(crate) unsafe fn index_get_relation(indexoid: u64, flag: bool) -> Result<u64, SiftError> {
    unsafe { pg_try_call(|| pg_externs::IndexGetRelation(indexoid as u32, flag) as u64) }
}

#[inline]
pub(crate) unsafe fn relation_close(rel: *mut HostRel) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| pg_externs::RelationClose(rel)) }
}

#[inline]
pub(crate) unsafe fn attname(ptr: *mut HostRel, attno: i64) -> *mut c_char {
    unsafe {
        let desc = pg_sys::pg_relation_desc(ptr.cast());
        let att = pg_sys::pg_tupdesc_full_attr(desc, (attno - 1) as usize);
        att.byte_add(pg_sys::pg_layout().att_name)
            .cast::<c_char>()
            .cast_mut()
    }
}

#[inline]
pub(crate) unsafe fn atttypid(ptr: *mut HostRel, attno: i64) -> u64 {
    unsafe {
        let desc = pg_sys::pg_relation_desc(ptr.cast());
        let att = pg_sys::pg_tupdesc_full_attr(desc, (attno - 1) as usize);
        pg_sys::pg_att_type(att) as u64
    }
}

#[inline]
pub(crate) unsafe fn xmin(snap: *mut HostSnap) -> u64 {
    unsafe { pg_sys::pg_snap_xmin(snap.cast()) as u64 }
}

#[inline]
pub(crate) unsafe fn pg_prng_uint64_range(state: *mut c_void, lo: u64, hi: u64) -> u64 {
    unsafe { pg_externs::pg_prng_uint64_range(state.cast(), lo, hi) }
}

#[inline]
pub(crate) unsafe fn recovery_in_progress() -> u64 {
    unsafe { u64::from(pg_externs::RecoveryInProgress()) }
}

#[inline]
pub(crate) unsafe fn relam(rel: *mut HostRel) -> u64 {
    unsafe { u64::from(pg_sys::pg_pg_class_am(pg_sys::pg_relation_class(rel.cast())) == 2) }
}

#[inline]
pub(crate) unsafe fn relpersistence(ptr: *mut HostRel) -> u64 {
    unsafe {
        u64::from(pg_sys::pg_pg_class_persistence(pg_sys::pg_relation_class(ptr.cast())) == b't')
    }
}

#[inline]
pub(crate) unsafe fn indisvalid(ptr: *mut HostRel) -> u64 {
    unsafe {
        u64::from(pg_sys::pg_pg_index_isvalid(pg_sys::pg_relation_index(
            ptr.cast(),
        )))
    }
}

#[inline]
pub(crate) unsafe fn transaction_id_is_current_transaction_id(xid: u64) -> u64 {
    unsafe { u64::from(pg_externs::TransactionIdIsCurrentTransactionId(xid as u32)) }
}

#[inline]
pub(crate) unsafe fn get_top_transaction_id_if_any() -> u64 {
    unsafe { pg_externs::GetTopTransactionIdIfAny() as u64 }
}

#[inline]
pub(crate) unsafe fn get_current_statement_start_timestamp() -> u64 {
    unsafe { pg_externs::GetCurrentStatementStartTimestamp() as u64 }
}

#[inline]
pub(crate) unsafe fn isnull(ptr: *mut HostCallInfo) {
    unsafe { pg_sys::pg_set_fcinfo_isnull(ptr.cast(), true) }
}
