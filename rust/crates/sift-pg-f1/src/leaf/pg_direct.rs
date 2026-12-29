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
use sift_pg_base::pg::{ast, buf, externs as pg_externs, server as pg_server};
use sift_pg_base::sys as pg_sys;

pub(crate) mod raw_direct {
    use super::*;
    sift_pg_base::pg_try_eb_pair_fns! {
        pub(crate) predicate_lock_relation(heap: *mut HostRel, snapshot: *mut HostSnap) -> ((), ()) => pg_server::PredicateLockRelation(heap, snapshot);
        pub(crate) try_index_open(indexoid: u64, num: i64) -> (*mut HostRel, ptr::null_mut()) => pg_server::try_index_open(indexoid as u32, num as c_int);
        pub(crate) try_relation_open(oindex: u64, num: i64) -> (*mut HostRel, ptr::null_mut()) => pg_externs::try_relation_open(oindex as u32, num as c_int);
        pub(crate) memory_context_strdup(cx: *mut HostMemCtx, qc: *mut c_char) -> (*mut c_char, ptr::null_mut()) => pg_externs::MemoryContextStrdup(cx, qc);
        pub(crate) maint_release_buffer(vmbuf: i64) -> ((), ()) => { if (vmbuf as c_int) != 0 { pg_externs::ReleaseBuffer(vmbuf as c_int); } };
        pub(crate) list_free_deep(trigs: *mut PgList) -> ((), ()) => pg_externs::list_free_deep(trigs.cast());
        pub(crate) slot_drop(slot: *mut HostSlot) -> ((), ()) => pg_server::ExecDropSingleTupleTableSlot(slot);
        pub(crate) snapshot_slot_drop(slot: *mut HostSlot, tmp_snap: *mut HostSnap) -> ((), ()) => { pg_server::ExecDropSingleTupleTableSlot(slot); pg_externs::UnregisterSnapshot(tmp_snap); };
        pub(crate) table_open(relid: u64) -> (*mut HostRel, ptr::null_mut()) => pg_server::table_open(relid as u32, 1);
        pub(crate) index_open(pred_index: u64) -> (*mut HostRel, ptr::null_mut()) => pg_server::index_open(pred_index as u32, 1);
        pub(crate) index_get_relation(indexoid: u64, flag: bool) -> (u64, 0) => pg_externs::IndexGetRelation(indexoid as u32, flag) as u64;
        pub(crate) relation_close(rel: *mut HostRel) -> ((), ()) => pg_externs::RelationClose(rel);
    }
}

sift_pg_base::pg_plain_fns! {
    pub(crate) reltuples(rel: *mut HostRel) -> f64 => pg_sys::pg_pg_class_tuples(pg_sys::pg_relation_class(rel.cast())) as f64;
    pub(crate) reader_attname(desc: *mut PgTupleDesc, attno: i64) -> *mut c_char => pg_sys::pg_tupdesc_full_attr(desc.cast(), (attno - 1) as usize).byte_add(pg_sys::pg_layout().att_name).cast::<c_char>().cast_mut();
    pub(crate) a_inval_counter() -> u64 => pg_externs::SharedInvalidMessageCounter;
    pub(crate) es_snapshot(estate: *mut PgExecutorState) -> (*mut HostMemCtx, *mut HostSnap) => (pg_sys::pg_estate_query_cxt(estate.cast()), pg_sys::pg_estate_snapshot(estate.cast()).cast());
    pub(crate) constvalue(c_ptr: *mut Const) -> u64 => pg_sys::pg_const_value(c_ptr.cast()) as u64;
    pub(crate) varattno(ptr: *mut c_void) -> u64 => if !ptr.is_null() && pg_sys::pg_node_tag(ptr.cast()) == pg_sys::pg_layout().t_var { pg_sys::pg_var_attno(ptr.cast()) as i64 as u64 } else { 0 };
    pub(crate) get_memory_chunk_context(ptr: *mut c_void) -> *mut HostMemCtx => pg_externs::sift_r3_host_mcxt_chunk_ctx(ptr.cast());
    pub(crate) reader_xmin(src: *mut HostSnap) -> (u64, i64) => (pg_sys::pg_snap_xmin(src.cast()) as u64, src.byte_add(pg_sys::pg_layout().snap_type).cast::<i32>().read() as i64);
    pub(crate) reltablespace(ptr: *mut HostRel) -> u64 => pg_sys::pg_pg_class_tablespace(pg_sys::pg_relation_class(ptr.cast())) as u64;
    pub(crate) relation_needs_wal(ptr: *mut HostRel) -> u64 => u64::from(pg_sys::pg_pg_class_persistence(pg_sys::pg_relation_class(ptr.cast())) == b'p');
    pub(crate) relation_uses_local_buffers(ptr: *mut HostRel) -> u64 => u64::from(pg_sys::pg_pg_class_persistence(pg_sys::pg_relation_class(ptr.cast())) == b't');
    pub(crate) page_get_lsn(page: *mut c_char) -> u64 => buf::page_lsn(page.cast());
    pub(crate) is_orclause(ptr: *mut c_void) -> u64 => { let l = pg_sys::pg_layout(); u64::from(!ptr.is_null() && pg_sys::pg_node_tag(ptr.cast()) == l.t_boolexpr && pg_sys::pg_bool_op(ptr.cast()) == l.or_expr) };
    pub(crate) args(ptr: *mut BoolExpr) -> *mut PgList => pg_sys::pg_bool_args(ptr.cast()).cast();
    pub(crate) pseudoconstant(ptr: *mut c_void) -> (*mut Expr, *mut PgBitmapset, bool) => { let ri = ptr.cast::<pg_sys::RestrictInfo>(); (pg_sys::pg_rinfo_clause(ri).cast(), pg_sys::pg_rinfo_required_relids(ri).cast(), pg_sys::pg_rinfo_pseudoconstant(ri)) };
    pub(crate) resname(te0: *mut c_void) -> (*mut Expr, *mut c_char) => { let te = te0.cast::<pg_sys::TargetEntry>(); (pg_sys::pg_tle_expr(te).cast(), pg_sys::pg_tle_resname(te).cast()) };
    pub(crate) bms_is_member(num: i32, sc: *mut PgBitmapset) -> bool => pg_externs::bms_is_member(num, sc);
    pub(crate) bms_is_empty(ptr: *mut c_void) -> bool => ast::bms_is_empty(ptr.cast());
    pub(crate) bms_next_member(atts: *mut PgBitmapset, an: i32) -> i32 => pg_externs::bms_next_member(atts, an);
    #[cfg(feature = "testing")]
    pub(crate) scan_get_current_statement_start_timestamp() -> (i64, *mut HostMemCtx, u64) => { let top = pg_externs::TopMemoryContext; (pg_externs::GetCurrentStatementStartTimestamp(), top, pg_externs::MemoryContextMemAllocated(top, true) as u64) };
    pub(crate) attname(ptr: *mut HostRel, attno: i64) -> *mut c_char => reader_attname(pg_sys::pg_relation_desc(ptr.cast()).cast(), attno);
    pub(crate) atttypid(ptr: *mut HostRel, attno: i64) -> u64 => pg_sys::pg_att_type(pg_sys::pg_tupdesc_full_attr(pg_sys::pg_relation_desc(ptr.cast()), (attno - 1) as usize)) as u64;
    pub(crate) xmin(snap: *mut HostSnap) -> u64 => pg_sys::pg_snap_xmin(snap.cast()) as u64;
    pub(crate) pg_prng_uint64_range(state: *mut c_void, lo: u64, hi: u64) -> u64 => pg_externs::pg_prng_uint64_range(state.cast(), lo, hi);
    pub(crate) recovery_in_progress() -> u64 => u64::from(pg_externs::RecoveryInProgress());
    pub(crate) relam(rel: *mut HostRel) -> u64 => u64::from(pg_sys::pg_pg_class_am(pg_sys::pg_relation_class(rel.cast())) == 2);
    pub(crate) relpersistence(ptr: *mut HostRel) -> u64 => relation_uses_local_buffers(ptr);
    pub(crate) indisvalid(ptr: *mut HostRel) -> u64 => u64::from(pg_sys::pg_pg_index_isvalid(pg_sys::pg_relation_index(ptr.cast())));
    pub(crate) transaction_id_is_current_transaction_id(xid: u64) -> u64 => u64::from(pg_externs::TransactionIdIsCurrentTransactionId(xid as u32));
    pub(crate) get_top_transaction_id_if_any() -> u64 => pg_externs::GetTopTransactionIdIfAny() as u64;
    pub(crate) get_current_statement_start_timestamp() -> u64 => pg_externs::GetCurrentStatementStartTimestamp() as u64;
    pub(crate) isnull(ptr: *mut HostCallInfo) -> () => pg_sys::pg_set_fcinfo_isnull(ptr.cast(), true);
}

sift_pg_base::pg_try_res_fns! {
    pub(crate) clauselist_selectivity(root: *mut HostPlannerInfo, clauses: *mut PgList, relid: u32) -> f64 => pg_server::clauselist_selectivity(root, clauses, relid as c_int, 0, ptr::null_mut());
    pub(crate) contain_volatile_functions(clause: *mut PgNode) -> bool => pg_server::contain_volatile_functions(clause);
    pub(crate) contain_vars_of_level(ptr: *mut PgNode) -> bool => pg_externs::contain_vars_of_level(ptr.cast(), 0);
    pub(crate) scan_equal(rom: *mut c_void, path: *mut c_void) -> bool => pg_server::equal(rom.cast(), path.cast());
    pub(crate) expr_type(clause: *mut PgNode) -> u32 => pg_server::exprType(clause);
    pub(crate) get_element_type(rtd: u32) -> u32 => pg_externs::get_element_type(rtd);
    pub(crate) get_opclass_family(ropc: u32) -> u32 => pg_externs::get_opclass_family(ropc);
    pub(crate) get_op_opfamily_strategy(opno: u32, ropf: u32) -> u32 => pg_externs::get_op_opfamily_strategy(opno, ropf) as u32;
    pub(crate) bms_union(ptr2: *mut PgBitmapset, ptr3: *mut PgBitmapset) -> *mut PgBitmapset => pg_externs::bms_union(ptr2.cast(), ptr3.cast()).cast();
    pub(crate) scan_lappend(stored: *mut PgList, ptr2: *mut c_void) -> *mut PgList => pg_server::lappend(stored, ptr2);
    pub(crate) list_concat(rhq: *mut PgList, rsq: *mut PgList) -> *mut PgList => pg_server::list_concat(rhq, rsq);
    pub(crate) list_make1(ptr2: *mut c_void) -> *mut PgList => pg_server::lappend(ptr::null_mut(), ptr2);
    pub(crate) list_delete_nth_cell(ptr2: *mut PgList, num: i32) -> *mut PgList => pg_externs::list_delete_nth_cell(ptr2.cast(), num).cast();
    pub(crate) lappend_oid(lst: *mut PgList, value: u32) -> *mut PgList => pg_server::lappend_oid(lst, value);
    pub(crate) add_path(rel: *mut HostRel, ptr: *mut Path) -> () => pg_server::add_path(rel.cast(), ptr);
    pub(crate) progress_increment(param: i32, delta: i64) -> () => pg_externs::pgstat_progress_parallel_incr_param(param, delta);
    pub(crate) progress_update(param: i32, value: i64) -> () => pg_externs::pgstat_progress_update_param(param, value);
    pub(crate) scan_free_executor_state(estate: *mut PgExecutorState) -> () => pg_externs::FreeExecutorState(estate);
    pub(crate) cstring_to_text_with_len(ptr: *mut c_char, len: u64) -> u64 => pg_server::cstring_to_text_with_len(ptr, len as c_int) as u64;
    pub(crate) equal(path: *mut PgList, lpath: *mut c_void) -> u64 => { let len = pg_sys::pg_list_len(path.cast()) as c_int; u64::from(pg_server::equal(pg_server::list_copy_head(path, len - 1).cast(), lpath.cast())) };
    pub(crate) get_typlenbyval(typid: u64, typlen: *mut i16, typbyval: *mut bool) -> () => pg_server::get_typlenbyval(typid as u32, typlen, typbyval);
    pub(crate) index_get_relation(indexoid: u64, flag: bool) -> u64 => pg_externs::IndexGetRelation(indexoid as u32, flag) as u64;
    pub(crate) relation_close(rel: *mut HostRel) -> () => pg_externs::RelationClose(rel);
}

#[inline]
pub(crate) unsafe fn relation_locator(
    loc: *mut c_void,
    ptr: *mut HostRel,
) -> (u64, *mut CRelFileLocator) {
    unsafe {
        let l = pg_sys::pg_layout();
        let out = loc.cast::<CRelFileLocator>();
        (*out).spc_oid = ptr.byte_add(l.relation_spc).cast::<u32>().read();
        (*out).db_oid = ptr.byte_add(l.relation_db).cast::<u32>().read();
        (*out).rel_number = ptr.byte_add(l.relation_number).cast::<u32>().read();
        (0, out)
    }
}

pub(crate) unsafe fn inspect_node(
    ptr: *mut PgNode,
) -> Result<(i32, u32, u32, *mut c_void, bool, bool, u64, i32, i32, i32), SiftError> {
    if ptr.is_null() {
        return Ok((0, 0, 0, ptr::null_mut(), false, false, 0, 0, 0, 0));
    }
    let l = pg_sys::pg_layout();
    let tag = unsafe { pg_sys::pg_node_tag(ptr.cast()) };
    let kind = match tag {
        t if t == l.t_opexpr => 1,
        t if t == l.t_scalararrayopexpr => 2,
        t if t == l.t_nulltest => 3,
        t if t == l.t_const => 4,
        t if t == l.t_var => 5,
        t if t == l.t_relabeltype => 6,
        t if t == l.t_boolexpr => 7,
        t if t == l.t_list => 8,
        t if t == l.t_indexpath => 9,
        t if t == l.t_restrictinfo => 10,
        t if t == l.t_param => 11,
        _ => -1,
    };
    let (mut v1, mut v2, mut p2, mut f1, mut f2, mut v3, mut n2, mut n3, mut n4) = (
        0u32,
        0u32,
        ptr::null_mut(),
        false,
        false,
        0u64,
        0i32,
        0i32,
        0i32,
    );
    unsafe {
        match kind {
            1 | 2 => {
                v1 = if kind == 1 {
                    pg_sys::pg_op_no(ptr.cast())
                } else {
                    pg_sys::pg_saop_opno(ptr.cast())
                };
                v2 = if kind == 1 {
                    pg_sys::pg_op_inputcollid(ptr.cast())
                } else {
                    pg_sys::pg_saop_inputcollid(ptr.cast())
                };
                p2 = if kind == 1 {
                    pg_sys::pg_op_args(ptr.cast()).cast()
                } else {
                    pg_sys::pg_saop_args(ptr.cast()).cast()
                };
                f1 = kind == 2 && pg_sys::pg_saop_use_or(ptr.cast());
                if v2 != 0 {
                    let mut eb = SiftErrBuf::default();
                    let det = pg_externs::sift_f2e_pg_collation_deterministic(v2, &mut eb);
                    if eb.status != 0 {
                        return Err(crate::common::err_from_buf(
                            SiftStatus::from_u32(eb.status),
                            &eb,
                        ));
                    }
                    f2 = det;
                }
            }
            3 => {
                p2 = pg_sys::pg_null_arg(ptr.cast()).cast();
                f1 = pg_sys::pg_null_row(ptr.cast());
                f2 = pg_sys::pg_null_test(ptr.cast()) == l.is_null;
            }
            4 => {
                v1 = pg_sys::pg_const_type(ptr.cast());
                v3 = pg_sys::pg_const_value(ptr.cast()) as u64;
                f1 = pg_sys::pg_const_isnull(ptr.cast());
            }
            5 => {
                n2 = pg_sys::pg_var_no(ptr.cast());
                n3 = pg_sys::pg_var_attno(ptr.cast()) as i32;
                n4 = pg_sys::pg_var_levelsup(ptr.cast()) as i32;
                v1 = pg_sys::pg_var_type(ptr.cast());
            }
            6 | 7 | 10 => {
                p2 = match kind {
                    6 => pg_sys::pg_relabel_arg(ptr.cast()).cast(),
                    7 => pg_sys::pg_bool_args(ptr.cast()).cast(),
                    _ => pg_sys::pg_rinfo_clause(ptr.cast()).cast(),
                };
                v1 = if kind == 6 {
                    pg_sys::pg_relabel_resulttype(ptr.cast())
                } else {
                    0
                };
                f1 = kind == 7 && pg_sys::pg_bool_op(ptr.cast()) == l.and_expr;
                f2 = kind == 7 && pg_sys::pg_bool_op(ptr.cast()) == l.or_expr;
            }
            _ => {}
        }
    }
    Ok((kind, v1, v2, p2, f1, f2, v3, n2, n3, n4))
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
        let l = pg_sys::pg_layout();
        let (ip, path) = (ptr.cast::<pg_sys::IndexPath>(), ptr.cast::<pg_sys::Path>());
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
            ptype == l.t_indexscan,
            ptype == l.t_indexonlyscan,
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
        let (q, parent, sra) = (
            pg_sys::pg_planner_parse(root),
            pg_sys::pg_planner_parent(root),
            pg_sys::pg_planner_rels(root),
        );
        let jt = pg_sys::pg_query_jointree(q);
        let (jt_quals, jt_from) = if jt.is_null() {
            (ptr::null_mut(), ptr::null_mut())
        } else {
            (
                pg_sys::pg_from_quals(jt).cast(),
                pg_sys::pg_from_list(jt).cast(),
            )
        };
        let (group, gsets, dist, sort) = (
            pg_sys::pg_query_group_clause(q),
            pg_sys::pg_query_grouping_sets(q),
            pg_sys::pg_query_distinct_clause(q),
            pg_sys::pg_query_sort_clause(q),
        );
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
            !parent.is_null() && pg_sys::pg_planner_rels(parent).is_null(),
            has_agg_like,
            simple_order,
            has_topn,
            has_sub_or_rls,
        )
    }
}
