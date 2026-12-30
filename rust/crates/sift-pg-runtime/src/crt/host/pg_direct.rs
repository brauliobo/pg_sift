//! Direct PostgreSQL calls and `sift-pg-sys` struct accesses replacing C leaf wrappers
//! formerly in `postgres/rt/{session,sql,inval}.c`.

use crate::abi::consts::BTREE_AM_OID;
use crate::crt::errctx_extlock::CCheckStepFn;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{
    Aggref, Expr, ParallelContext, SiftAnalyzer, SiftAnalyzerConfig, SiftCheck, SiftDirChange,
    SiftErr, SiftIndexStats, SiftMaintClaim, SiftSpool, SiftToken,
};
use sift_abi::pg::NAMEDATALEN;
use sift_abi::{
    HostCallInfo, HostMemCtx, HostRel, HostSnap, HostWriteTarget, PgBitmapset, PgErrorData,
    PgExplainState, PgNode, PgTupleDesc, SiftErrBuf, SiftStatus,
};
pub(crate) use sift_pg_base::pg::pg_try_eb as try_pg_err;
use sift_pg_base::pg::{externs, mcxt_current, mcxt_switch, server};
use sift_pg_base::sys;
use sift_pg_bm25::planner_maintenance::pg_syms as bm25_pg;
use sift_pg_f2_storage::consts::{SIFT_MEM_INIT_BLOCK, SIFT_MEM_MAX_BLOCK};

const ALLOCSET_SMALL_MINSIZE: usize = 0;
const ALLOCSET_SMALL_INITSIZE: usize = 1024;
const CACHE_BLOCK_MAX: usize = 64 * 1024;

#[inline]
unsafe fn or_cur(p0: *mut HostMemCtx) -> *mut HostMemCtx {
    if p0.is_null() {
        unsafe { mcxt_current() }
    } else {
        p0
    }
}

#[inline]
unsafe fn strip_relabel(mut n: *mut sys::Node) -> *mut sys::Node {
    let tag_relabel = sys::pg_layout().t_relabeltype;
    while !n.is_null() && unsafe { sys::pg_node_tag(n) } == tag_relabel {
        n = unsafe { sys::pg_relabel_arg(n.cast()).cast() };
    }
    n
}

#[inline]
unsafe fn is_mvcc_snap(snap: *const HostSnap) -> bool {
    let layout = sys::pg_layout();
    unsafe { snap.byte_add(layout.snap_type).cast::<i32>().read() == layout.snapshot_mvcc }
}

sift_pg_base::pg_try_status_fns! {
    pub(crate) sift_crt_pg_create_allocset(p0: *mut HostMemCtx, p1: *mut c_char, out_ret: *mut u64) => *out_ret = server::AllocSetContextCreateInternal(or_cur(p0), p1, SIFT_MEM_INIT_BLOCK, SIFT_MEM_INIT_BLOCK, SIFT_MEM_MAX_BLOCK as usize).addr() as u64;
    pub(crate) sift_crt_pg_create_cache_child(p0: *mut HostMemCtx, p1: *mut c_char, out_ret: *mut u64) => *out_ret = server::AllocSetContextCreateInternal(p0, p1, ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, CACHE_BLOCK_MAX).addr() as u64;
    pub(crate) sift_crt_pg_try_index(u0: u64, i1: i64, out_ret: *mut u64) => *out_ret = server::try_index_open(u0 as u32, i1 as c_int).addr() as u64;
    pub(crate) sift_crt_pg_try_relation(u0: u64, i1: i64, out_ret: *mut u64) => {
        let mut rel = externs::try_relation_open(u0 as u32, i1 as c_int);
        if !rel.is_null() {
            let r = rel.cast::<sys::RelationData>();
            if sys::pg_pg_class_persistence(sys::pg_relation_class(r)) == crate::maint::RELPERSISTENCE_TEMP && !sys::pg_relation_islocaltemp(r) {
                externs::relation_close(rel, i1 as c_int);
                rel = ptr::null_mut();
            }
        }
        *out_ret = rel.addr() as u64;
    };
    pub(crate) sift_crt_pg_alloc(p0: *mut HostMemCtx, u0: u64, out_ret: *mut u64) => *out_ret = server::MemoryContextAlloc(or_cur(p0), u0 as usize).addr() as u64;
    pub(crate) sift_crt_pg_alloc_zero(p0: *mut HostMemCtx, u0: u64, out_ret: *mut u64) => *out_ret = server::MemoryContextAllocZero(or_cur(p0), u0 as usize).addr() as u64;
    pub(crate) sift_crt_pg_alloc_aligned(p0: *mut HostMemCtx, u0: u64, u1: u64, u2: u64, out_ret: *mut u64) => *out_ret = server::MemoryContextAllocAligned(or_cur(p0), u0 as usize, u1 as usize, u2 as c_int).addr() as u64;
    pub(crate) sift_crt_pg_strdup(p0: *mut c_char, out_ret: *mut u64) => *out_ret = externs::MemoryContextStrdup(mcxt_current(), p0).addr() as u64;
    pub(crate) sift_crt_pg_alloc_owner(p0: *mut HostWriteTarget, u0: u64, out_ret: *mut u64) => *out_ret = server::MemoryContextAlloc(externs::sift_r3_host_mcxt_chunk_ctx(p0.cast()), u0 as usize).addr() as u64;
    pub(crate) sift_crt_pg_bms_add(p0: *mut PgBitmapset, u0: u64, out_ret: *mut u64) => *out_ret = server::bms_add_member(p0, u0 as c_int).addr() as u64;
    pub(crate) sift_crt_pg_create_buffile(p0: *mut HostMemCtx, out_ret: *mut u64) => { let old = mcxt_switch(p0); let bf = server::BufFileCreateTemp(false); mcxt_switch(old); *out_ret = bf.addr() as u64; };
    pub(crate) sift_crt_pg_init_srf(p0: *mut HostCallInfo, out_ret: *mut u64) => { server::InitMaterializedSRF(p0, 0); *out_ret = sys::pg_fcinfo_resultinfo(p0.cast()).addr() as u64; };
    pub(crate) sift_crt_pg_default_class(u0: u64, out_ret: *mut u64) => *out_ret = u64::from(server::GetDefaultOpClass(u0 as u32, BTREE_AM_OID));
    pub(crate) sift_crt_pg_check_direct(step: CCheckStepFn, arg: *mut u8) => step(arg.cast());
    pub(crate) sift_crt_pg_cstring_text(p0: *mut c_char, out_ret: *mut u64) => *out_ret = server::cstring_to_text_with_len(p0, sift_pg_base::cstr::cstr_bytes(p0).len() as c_int).addr() as u64;
    pub(crate) sift_crt_pg_explain_float(p0: *mut PgExplainState, p1: *mut c_char, p2: *mut c_char, u0: u64, i1: i64) => server::ExplainPropertyFloat(p1, p2, f64::from_bits(u0), i1 as c_int, p0);
    pub(crate) sift_crt_pg_explain_text(p0: *mut PgExplainState, p1: *mut c_char, p2: *mut c_char) => server::ExplainPropertyText(p1, p2, p0);
    pub(crate) sift_crt_pg_explain_int(p0: *mut PgExplainState, p1: *mut c_char, p2: *mut c_char, i1: i64) => server::ExplainPropertyInteger(p1, p2, i1, p0);
    pub(crate) sift_crt_pg_explain_uint(p0: *mut PgExplainState, p1: *mut c_char, p2: *mut c_char, u0: u64) => server::ExplainPropertyUInteger(p1, p2, u0, p0);
    pub(crate) sift_crt_pg_write_bytes(p0: *mut u8, p1: *mut u8, p2: *mut u8, u0: u64) => { let f: unsafe extern "C" fn(*mut u8, *const u8, usize) = *(&raw const p0).cast(); f(p1, p2, u0 as usize); };
    pub(crate) sift_crt_pg_open_index(u0: u64, i1: i64, out_ret: *mut u64) => *out_ret = server::index_open(u0 as u32, i1 as c_int).addr() as u64;
    pub(crate) sift_crt_pg_nblocks(p0: *mut HostRel, out_ret: *mut u64) => *out_ret = u64::from(server::RelationGetNumberOfBlocksInFork(p0, 0));
    pub(crate) sift_crt_pg_unlock_oid(oid: u64, lock: i64) => externs::UnlockRelationOid(oid as u32, lock as c_int);
    pub(crate) sift_crt_pg_agg_name(agg: *const Aggref, name: *mut u64) => *name = externs::get_func_name(sys::pg_agg_fnoid(agg.cast())).addr() as u64;
    pub(crate) sift_crt_pg_open_relation(u0: u64, i1: i64, out_ret: *mut u64) => *out_ret = server::relation_open(u0 as u32, i1 as c_int).addr() as u64;
    pub(crate) sift_crt_pg_open_table(u0: u64, i1: i64, out_ret: *mut u64) => *out_ret = server::table_open(u0 as u32, i1 as c_int).addr() as u64;
    pub(crate) sift_crt_pg_append_text(p0: *mut sift_abi::ffi::CStringInfoData, u0: u64) => {
        let t = server::pg_detoast_datum_packed(u0 as usize as *mut c_void);
        let mut len = 0u32;
        externs::appendBinaryStringInfo(p0.cast(), externs::sift_f2e_pg_varlena_bytes(t.cast(), &raw mut len), len as c_int);
    };
    pub(crate) sift_crt_pg_text_len(p1: *mut c_char, u0: u64, out_ret: *mut u64) => *out_ret = server::cstring_to_text_with_len(p1, u0 as c_int).addr() as u64;
    pub(crate) sift_crt_pg_drop_snapshot(p0: *mut HostSnap, out_ret: *mut u64) => { if is_mvcc_snap(p0) { externs::UnregisterSnapshot(p0); } *out_ret = 0; };
    pub(crate) sift_crt_pg_unregister_snapshot(p0: *mut HostSnap, out_ret: *mut u64) => { externs::UnregisterSnapshot(p0); *out_ret = 0; };
    pub(crate) sift_crt_pg_build_info(p0: *mut HostRel, u0: u64, out_ret: *mut u64) => {
        let ii = server::BuildIndexInfo(p0);
        ii.byte_add(sys::pg_layout().index_concurrent).cast::<bool>().write(u0 != 0);
        *out_ret = ii.addr() as u64;
    };
    pub(crate) sift_crt_pg_expr_type(p0: *mut PgNode, out_ret: *mut u64) => *out_ret = u64::from(server::exprType(p0));
    pub(crate) sift_crt_pg_copy_opexpr(p0: *mut PgNode, out_p0: *mut *mut PgNode, out_p1: *mut *mut PgNode, out_p2: *mut *mut PgNode, out_u0: *mut u64, out_i1: *mut i64) => {
        let q = server::copyObjectImpl(p0);
        *out_p0 = q;
        *out_u0 = u64::from(sys::pg_op_no(q.cast()));
        let args = sys::pg_op_args(q.cast());
        let len = sys::pg_list_len(args);
        *out_i1 = len as i64;
        if len == 2 {
            *out_p1 = sys::pg_list_nth_ptr::<PgNode>(args, 0).unwrap_or(ptr::null_mut());
            *out_p2 = sys::pg_list_nth_ptr::<PgNode>(args, 1).unwrap_or(ptr::null_mut());
        }
    };
    pub(crate) sift_crt_pg_qual_left(p0: *mut PgNode, p1: *mut PgNode, out_ret: *mut u64) => {
        let cp = server::copyObjectImpl(p0);
        if let Some(cell) = sys::pg_list_nth_cell(sys::pg_saop_args(cp.cast()), 0) {
            cell.byte_add(sys::pg_layout().cell_ptr).cast::<*mut sys::Node>().write(strip_relabel(p1.cast()));
        }
        *out_ret = cp.addr() as u64;
    };
    pub(crate) sift_crt_pg_bm25_stats(p0: *mut HostRel, p1: *mut SiftIndexStats) => sift_pg_bm25::planner_maintenance::exports_plan::sift_bm25_stats(p0, p1.cast());
    pub(crate) sift_crt_pg_end_scan_tx() => { bm25_pg::PopActiveSnapshot(); bm25_pg::CommitTransactionCommand(); };
    pub(crate) sift_crt_pg_result_row(p0: *mut HostCallInfo, p1: *mut u64, p2: *mut bool, out_ret: *mut u64) => *out_ret = sift_pg_agg_plan_cold::plan::quarantine::pg_entry::sift_result_row(p0.cast(), p1.cast(), p2) as u64;
    pub(crate) sift_crt_pg_lwlock_acquire(p0: *mut sift_abi::handles::LWLock, i1: i64) => externs::sift_shm_host_lwlock_acq(p0.cast(), i1 == 0);
    pub(crate) sift_crt_pg_must_exist(u0: u64, out_ret: *mut u64) => *out_ret = u64::from(bm25_pg::sift_rel_must_exist(u0 as u32));
    pub(crate) sift_crt_pg_not_owner(u0: u64) => server::aclcheck_error(2, bm25_pg::get_relkind_objtype(externs::get_rel_relkind(u0 as u32)), externs::get_rel_name(u0 as u32));
    pub(crate) sift_crt_pg_access_denied(u0: u64) => server::aclcheck_error(1, bm25_pg::get_relkind_objtype(externs::get_rel_relkind(u0 as u32)), externs::get_rel_name(u0 as u32));
    pub(crate) sift_crt_pg_lock_oid(u0: u64, i1: i64, out_ret: *mut u64) => { externs::LockRelationOid(u0 as u32, i1 as c_int); *out_ret = 1; };
    pub(crate) sift_crt_pg_acl_check(u0: u64, u1: u64, u2: u64, out_ret: *mut u64) => *out_ret = u64::from(bm25_pg::pg_class_aclcheck(u1 as u32, u0 as u32, u2) == 0);
    pub(crate) sift_crt_pg_pop_snapshot(out_ret: *mut u64) => { bm25_pg::PopActiveSnapshot(); *out_ret = 0; };
    pub(crate) sift_crt_pg_push_snapshot(out_ret: *mut u64) => { *out_ret = if !server::ActiveSnapshotSet() { bm25_pg::PushActiveSnapshot(bm25_pg::GetTransactionSnapshot()); 1 } else { 0 }; };
    pub(crate) sift_crt_pg_f2_stats(p0: *mut HostRel, p1: *mut SiftIndexStats) => sift_pg_f2_storage::storage::root::maint::inspect::sift_f2_index_stats(p0, p1.cast());
    pub(crate) sift_crt_pg_col_stats(p0: *mut HostRel, p1: *mut SiftIndexStats) => sift_pg_f1::maint::maintenance_exports::sift_col_stats(p0, p1);
    pub(crate) sift_crt_pg_removable(p0: *mut HostRel, u0: u64, out_ret: *mut u64) => *out_ret = u64::from(sift_pg_f1::store::directory_exports::sift_store_removable(p0, u0));
    pub(crate) sift_crt_pg_read_dir(p0: *mut HostRel, out_ret: *mut u64) => *out_ret = sift_pg_f1::store::abi::sift_dir_read(p0).addr() as u64;
    pub(crate) sift_crt_pg_col_failure(p0: *mut HostRel, p1: *mut PgErrorData) => sift_pg_f2_storage::storage::root::rel::meta_api::sift_col_meta_note_failure(p0, p1);
    pub(crate) sift_crt_pg_track_step(p0: *mut HostRel, out_ret: *mut u64) => *out_ret = sift_pg_f1::maint::maintenance_exports::sift_col_f1_track_step(p0) as u64;
    pub(crate) sift_crt_pg_quarantine_info(p0: *mut HostRel, p1: *mut i32, p2: *mut c_char, u0: u64, out_ret: *mut u64) => *out_ret = u64::from(sift_pg_f2_storage::manifest::rt::inspect::sift_f2_quarantine_info(p0, p1, p2, u0 as usize));
    pub(crate) sift_crt_pg_request_worker(p0: *mut HostRel, u0: u64) => crate::maint::core_ops_req::sift_maint_request_worker(p0, if u0 != 0 { 2 } else { 0 });
    pub(crate) sift_crt_pg_spool_write(p0: *mut SiftSpool, p1: *mut u8, u0: u64) => sift_pg_core::sys::runtime::spool::sift_spool_write(p0.cast(), p1, u0 as usize);
    pub(crate) sift_crt_pg_init_catalog() => { let _ = crate::crt::catalog_callbacks::sift_catalog(); };
    pub(crate) sift_crt_pg_check_table(p0: *mut SiftCheck, u0: u64) => sift_pg_table::am::router::sift_tbl_check(p0, u0 as u32);
    pub(crate) sift_crt_pg_check_col(p0: *mut SiftCheck, u0: u64, u1: u64) => sift_pg_col::am::connection_api::sift_col_check(p0, u0 as u32, u1 != 0);
    pub(crate) sift_crt_pg_check_bm25(p0: *mut SiftCheck, u0: u64, u1: u64) => sift_pg_bm25::planner_maintenance::exports_plan::sift_bm25_check(p0, u0 as u32, u1 != 0);
    pub(crate) sift_crt_pg_analyzer_config(p0: *mut HostRel, p1: *mut SiftAnalyzerConfig) => sift_pg_bm25::entry::misc_api::sift_analyzer_config_from_index(p0, p1.cast());
    pub(crate) sift_crt_pg_analyzer_create(p0: *mut SiftAnalyzerConfig, out_ret: *mut u64) => *out_ret = sift_pg_bm25::analyze_api::sift_analyzer_create(p0.cast(), mcxt_current()).addr() as u64;
    pub(crate) sift_crt_pg_tokens(p0: *mut SiftAnalyzer, p1: *mut c_char, p2: *mut SiftToken, u0: u64, out_ret: *mut u64) => *out_ret = sift_pg_bm25::analyze_api::sift_analyze_tokens(p0.cast(), p1, u0 as c_int, p2.cast()) as i64 as u64;
    pub(crate) sift_crt_pg_publish_dir(p0: *mut HostWriteTarget, p1: *mut SiftDirChange) => sift_pg_f1::store::directory_exports::sift_dir_publish((*p0.cast::<super::pg_syms::CSiftWriteTarget>()).index, p1.cast(), p0);
    pub(crate) sift_crt_pg_pace_pay() => crate::maint::pace_crash::sift_f2_pace_pay();
    pub(crate) sift_crt_pg_par_rethrow(p0: *mut HostRel, p1: *mut SiftErr) => sift_pg_core::sys::runtime::arena::sift_err_rethrow(p0, p1.cast());
    pub(crate) sift_crt_pg_wait_workers(p0: *mut ParallelContext) => sift_pg_agg_exec::abi::pg_sys::WaitForParallelWorkersToFinish(p0);
}
#[inline]
pub(crate) unsafe fn sift_crt_pg_resize(
    p0: *mut HostWriteTarget,
    u0: u64,
    out_ret: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe {
        sift_pg_base::c::sift_host_realloc(
            p0.cast(),
            core::ptr::null_mut(),
            (u0 as usize).max(1),
            err,
        )
    };
    if p.is_null() {
        return SiftStatus::ErrOom;
    }
    unsafe { *out_ret = p.addr() as u64 };
    SiftStatus::Ok
}

sift_pg_base::pg_plain_fns! {
    pub(crate) sift_crt_pg_switch_context(p0: *const HostMemCtx) -> u64 => mcxt_switch(p0.cast_mut()).addr() as u64;
    pub(crate) sift_crt_pg_mvcc(p0: *const HostSnap) -> u64 => u64::from(is_mvcc_snap(p0));
    pub(crate) sift_crt_pg_parallel_worker() -> u64 => u64::from(externs::sift_pg_is_parallel_worker());
    pub(crate) sift_crt_pg_opno(p0: *const PgNode) -> u64 => u64::from(sys::pg_op_no(p0.cast()));
    pub(crate) sift_crt_pg_collation(p0: *const HostCallInfo) -> u64 => u64::from(sys::pg_fcinfo_collation(p0.cast()));
    pub(crate) sift_crt_pg_index_ready(p0: *const HostRel) -> u64 => u64::from(sys::pg_pg_index_isready(sys::pg_relation_index(p0.cast())));
    pub(crate) sift_crt_pg_track_seal(claim: *const SiftMaintClaim) -> bool => (*claim.cast::<sift_pg_f2_storage::host::CMaintClaim>()).kind == 9;
    pub(crate) sift_crt_pg_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus => if externs::InterruptPending != 0 { sift_pg_base::c::sift_host_check_interrupts(err) } else { SiftStatus::Ok };
    pub(crate) sift_crt_pg_hold_interrupts() -> u64 => { externs::InterruptHoldoffCount = externs::InterruptHoldoffCount.wrapping_add(1); 0 };
    pub(crate) sift_crt_pg_resume_interrupts() -> u64 => { externs::InterruptHoldoffCount = externs::InterruptHoldoffCount.wrapping_sub(1); 0 };
    pub(crate) sift_crt_pg_interrupts() -> u64 => u64::from(externs::InterruptHoldoffCount == 0 && ((externs::QueryCancelPending != 0 && externs::QueryCancelHoldoffCount == 0) || externs::ProcDiePending != 0));
    pub(crate) sift_crt_pg_clause_kind(p0: *const PgNode) -> u64 => {
        let (tag, l) = (sys::pg_node_tag(p0.cast()), sys::pg_layout());
        if tag == l.t_var || tag == l.t_boolexpr { 1 } else if tag == l.t_opexpr { 2 } else if tag == l.t_scalararrayopexpr { 3 } else if tag == l.t_nulltest { 4 } else { 0 }
    };
    pub(crate) sift_crt_pg_strip_lhs(p0: *const PgNode, p1: *const PgNode) -> u64 => {
        if let Some(cell) = sys::pg_list_nth_cell(sys::pg_op_args(p0.cast()), 0) {
            cell.byte_add(sys::pg_layout().cell_ptr).cast::<*mut sys::Node>().write(strip_relabel(p1.cast_mut().cast()));
        }
        0
    };
    pub(crate) sift_crt_pg_null_test(p0: *const PgNode, p1: *const Expr) -> u64 => {
        let nt = p0.cast::<sys::NullTest>();
        p1.cast_mut().cast::<*mut sys::Expr>().write(sys::pg_null_arg(nt));
        u64::from(sys::pg_null_row(nt))
    };
    pub(crate) sift_crt_pg_relation_info(p0: *const HostRel, p1: *const c_char) -> u64 => {
        let (l, rel) = (sys::pg_layout(), p0.cast::<sys::RelationData>());
        let (relid, rd_idx, rd_rel) = (sys::pg_relation_id(rel), sys::pg_relation_index(rel), sys::pg_relation_class(rel));
        let u = [relid, if rd_idx.is_null() { relid } else { sys::pg_pg_index_indrelid(rd_idx) }, p0.byte_add(l.relation_number).cast::<u32>().read(), sys::pg_pg_class_am(rd_rel)];
        sift_pg_base::guard::copy_opt(u.as_ptr().cast::<u8>(), p1.cast_mut().cast(), 16);
        sift_pg_base::guard::copy_opt(rd_rel.byte_add(l.class_name).cast::<u8>(), p1.cast_mut().cast::<u8>().add(16), NAMEDATALEN);
        0
    };
    pub(crate) sift_crt_pg_locator(p0: *const HostRel, p1: *const u8) -> u64 => {
        let (l, rel) = (sys::pg_layout(), p0.cast::<sys::RelationData>());
        let rd_rel = sys::pg_relation_class(rel);
        let (rk, rp) = (sys::pg_pg_class_relkind(rd_rel), sys::pg_pg_class_persistence(rd_rel));
        let o = [sys::pg_relation_id(rel), p0.byte_add(l.relation_spc).cast::<u32>().read(), p0.byte_add(l.relation_db).cast::<u32>().read(), p0.byte_add(l.relation_number).cast::<u32>().read(), u32::from(rk) | (u32::from(rp) << 8) | (u32::from(matches!(rk, b'r' | b'i' | b'S' | b't' | b'm')) << 16)];
        sift_pg_base::guard::copy_opt(o.as_ptr().cast::<u8>(), p1.cast_mut(), 20);
        0
    };
    pub(crate) sift_crt_pg_attr_types(p0: *const PgTupleDesc, p1: *const u32) -> u64 => {
        let td = p0.cast::<sys::TupleDescData>();
        let natts = sys::pg_tupdesc_natts(td);
        if !p1.is_null() {
            for k in 0..(natts.max(0) as usize) { *p1.cast_mut().add(k) = sys::pg_att_type(sys::pg_tupdesc_full_attr(td, k)); }
        }
        natts as i64 as u64
    };
    pub(crate) sift_crt_pg_const_fields(p0: *const PgNode, p1: *const u64) -> u64 => {
        let (out, ok) = (p1.cast_mut(), !p0.is_null() && sys::pg_node_tag(p0.cast()) == sys::pg_layout().t_const);
        *out = u64::from(ok);
        if ok {
            let c = p0.cast::<sys::Const>();
            *out.add(1) = u64::from(sys::pg_const_isnull(c));
            *out.add(2) = u64::from(sys::pg_const_type(c));
            *out.add(3) = sys::pg_const_value(c) as u64;
        }
        0
    };
    pub(crate) sift_crt_pg_var_fields(p0: *const PgNode, p1: *const u64) -> u64 => {
        let (out, e) = (p1.cast_mut(), strip_relabel(p0.cast_mut().cast()));
        let ok = !e.is_null() && sys::pg_node_tag(e) == sys::pg_layout().t_var;
        *out = u64::from(ok);
        if ok {
            let v = e.cast::<sys::Var>();
            *out.add(1) = u64::from(sys::pg_var_levelsup(v));
            *out.add(2) = u64::from(sys::pg_var_attno(v) as u16);
        }
        0
    };
    pub(crate) sift_crt_pg_array_fields(p0: *const PgNode, p1: *const u64) -> u64 => {
        let sa = p0.cast::<sys::ScalarArrayOpExpr>();
        let (args, out) = (sys::pg_saop_args(sa), p1.cast_mut());
        *out = sys::pg_list_nth_ptr::<sys::Node>(args, 0).unwrap_or(ptr::null_mut()).addr() as u64;
        *out.add(1) = sys::pg_list_nth_ptr::<sys::Node>(args, 1).unwrap_or(ptr::null_mut()).addr() as u64;
        *out.add(2) = (u64::from(sys::pg_saop_use_or(sa)) << 32) | u64::from(sys::pg_saop_opno(sa));
        0
    };
}
