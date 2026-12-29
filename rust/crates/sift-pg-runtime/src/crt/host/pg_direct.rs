//! Direct PostgreSQL calls and `sift-pg-sys` struct accesses replacing C leaf wrappers
//! formerly in `postgres/rt/{session,sql,inval}.c`.

use crate::abi::consts::BTREE_AM_OID;
use crate::crt::errctx_extlock::CCheckStepFn;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{
    Aggref, Expr, SiftAnalyzer, SiftAnalyzerConfig, SiftCheck, SiftDirChange, SiftErr,
    SiftIndexStats, SiftMaintClaim, SiftSpool, SiftToken,
};
use sift_abi::pg::NAMEDATALEN;
use sift_abi::{
    HostCallInfo, HostMemCtx, HostRel, HostSnap, HostWriteTarget, PgBitmapset, PgErrorData,
    PgExplainState, PgNode, PgTupleDesc, SiftErrBuf, SiftStatus,
};
use sift_pg_base::pg::{externs, mcxt_current, mcxt_switch, server};
use sift_pg_base::sys;
use sift_pg_f2_storage::consts::{SIFT_MEM_INIT_BLOCK, SIFT_MEM_MAX_BLOCK};

const ALLOCSET_SMALL_MINSIZE: usize = 0;
const ALLOCSET_SMALL_INITSIZE: usize = 1024;
const CACHE_BLOCK_MAX: usize = 64 * 1024;

#[inline]
pub(super) unsafe fn try_pg_err<F: FnOnce()>(err: *mut SiftErrBuf, f: F) -> SiftStatus {
    unsafe extern "C" fn tramp<F: FnOnce()>(arg: *mut c_void) {
        // SAFETY: `arg` addresses the caller's live stack `Option<F>` during `sift_host_try_thunk`.
        if let Some(func) = unsafe { &mut *arg.cast::<Option<F>>() }.take() {
            func();
        }
    }
    let mut slot = Some(f);
    // SAFETY: `sift_host_try_thunk` invokes `tramp` inside `PG_TRY`/`PG_CATCH` and writes `err`.
    unsafe { externs::sift_host_try_thunk(tramp::<F>, (&raw mut slot).cast(), err) }
}

#[inline]
unsafe fn strip_relabel(mut n: *mut sys::Node) -> *mut sys::Node {
    let tag_relabel = sys::pg_layout().t_relabeltype;
    // SAFETY: Each non-null `Node` has its `NodeTag` at offset 0; `RelabelType.arg` is a valid `Expr*`.
    while !n.is_null() && unsafe { sys::pg_node_tag(n) } == tag_relabel {
        n = unsafe { sys::pg_relabel_arg(n.cast()).cast() };
    }
    n
}

#[inline]
unsafe fn is_mvcc_snap(snap: *const HostSnap) -> bool {
    let layout = sys::pg_layout();
    // SAFETY: `snap` is a valid `SnapshotData`; `snap_type` is the offset of `snapshot_type`.
    unsafe { snap.byte_add(layout.snap_type).cast::<i32>().read() == layout.snapshot_mvcc }
}

macro_rules! pg_try_fn {
    ($(
        $name:ident($($arg:ident: $ty:ty),*) => $body:expr;
    )*) => {
        $(
            #[inline]
            pub(super) unsafe fn $name($($arg: $ty,)* err: *mut SiftErrBuf) -> SiftStatus {
                // SAFETY: Caller passes valid PG/Sift pointers; `try_pg_err` runs inside `PG_TRY`.
                unsafe { try_pg_err(err, || { $body; }) }
            }
        )*
    };
}

macro_rules! pg_try_extern_fn {
    ($(
        $name:ident($($arg:ident: $ty:ty),*) => $body:expr;
    )*) => {
        $(
            #[inline]
            pub(super) unsafe extern "C" fn $name($($arg: $ty,)* err: *mut SiftErrBuf) -> SiftStatus {
                // SAFETY: Caller passes valid PG/Sift pointers; `try_pg_err` runs inside `PG_TRY`.
                unsafe { try_pg_err(err, || { $body; }) }
            }
        )*
    };
}

pg_try_extern_fn! {
    sift_crt_pg_create_allocset(p0: *mut HostMemCtx, p1: *mut c_char, out_ret: *mut u64) => {
        let parent = if p0.is_null() { mcxt_current() } else { p0 };
        *out_ret = server::AllocSetContextCreateInternal(
            parent, p1, SIFT_MEM_INIT_BLOCK, SIFT_MEM_INIT_BLOCK, SIFT_MEM_MAX_BLOCK as usize,
        ).addr() as u64;
    };
    sift_crt_pg_create_cache_child(p0: *mut HostMemCtx, p1: *mut c_char, out_ret: *mut u64) => {
        *out_ret = server::AllocSetContextCreateInternal(
            p0, p1, ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, CACHE_BLOCK_MAX,
        ).addr() as u64;
    };
    sift_crt_pg_try_index(u0: u64, i1: i64, out_ret: *mut u64) => {
        *out_ret = server::try_index_open(u0 as u32, i1 as c_int).addr() as u64;
    };
    sift_crt_pg_try_relation(u0: u64, i1: i64, out_ret: *mut u64) => {
        let mut rel = externs::try_relation_open(u0 as u32, i1 as c_int);
        if !rel.is_null() {
            let r = rel.cast::<sys::RelationData>();
            let pers = sys::pg_pg_class_persistence(sys::pg_relation_class(r));
            if pers == crate::maint::RELPERSISTENCE_TEMP && !sys::pg_relation_islocaltemp(r) {
                externs::relation_close(rel, i1 as c_int);
                rel = ptr::null_mut();
            }
        }
        *out_ret = rel.addr() as u64;
    };
}

pg_try_fn! {
    sift_crt_pg_alloc(p0: *mut HostMemCtx, u0: u64, out_ret: *mut u64) => {
        let cx = if p0.is_null() { mcxt_current() } else { p0 };
        *out_ret = server::MemoryContextAlloc(cx, u0 as usize).addr() as u64;
    };
    sift_crt_pg_alloc_zero(p0: *mut HostMemCtx, u0: u64, out_ret: *mut u64) => {
        let cx = if p0.is_null() { mcxt_current() } else { p0 };
        *out_ret = server::MemoryContextAllocZero(cx, u0 as usize).addr() as u64;
    };
    sift_crt_pg_alloc_aligned(p0: *mut HostMemCtx, u0: u64, u1: u64, u2: u64, out_ret: *mut u64) => {
        let cx = if p0.is_null() { mcxt_current() } else { p0 };
        *out_ret = server::MemoryContextAllocAligned(cx, u0 as usize, u1 as usize, u2 as c_int).addr() as u64;
    };
    sift_crt_pg_strdup(p0: *mut c_char, out_ret: *mut u64) => {
        *out_ret = externs::MemoryContextStrdup(mcxt_current(), p0).addr() as u64;
    };
    sift_crt_pg_alloc_owner(p0: *mut HostWriteTarget, u0: u64, out_ret: *mut u64) => {
        let cx = externs::sift_r3_host_mcxt_chunk_ctx(p0.cast());
        *out_ret = server::MemoryContextAlloc(cx, u0 as usize).addr() as u64;
    };
    sift_crt_pg_bms_add(p0: *mut PgBitmapset, u0: u64, out_ret: *mut u64) => {
        *out_ret = server::bms_add_member(p0, u0 as c_int).addr() as u64;
    };
    sift_crt_pg_create_buffile(p0: *mut HostMemCtx, out_ret: *mut u64) => {
        let old = mcxt_switch(p0);
        let bf = server::BufFileCreateTemp(false);
        mcxt_switch(old);
        *out_ret = bf.addr() as u64;
    };
    sift_crt_pg_init_srf(p0: *mut HostCallInfo, out_ret: *mut u64) => {
        server::InitMaterializedSRF(p0, 0);
        *out_ret = sys::pg_fcinfo_resultinfo(p0.cast()).addr() as u64;
    };
    sift_crt_pg_default_class(u0: u64, out_ret: *mut u64) => {
        *out_ret = u64::from(server::GetDefaultOpClass(u0 as u32, BTREE_AM_OID));
    };
    sift_crt_pg_check_direct(step: CCheckStepFn, arg: *mut u8) => step(arg.cast());
    sift_crt_pg_cstring_text(p0: *mut c_char, out_ret: *mut u64) => {
        let len = CStr::from_ptr(p0).to_bytes().len() as c_int;
        *out_ret = server::cstring_to_text_with_len(p0, len).addr() as u64;
    };
    sift_crt_pg_explain_float(p0: *mut PgExplainState, p1: *mut c_char, p2: *mut c_char, u0: u64, i1: i64) => {
        server::ExplainPropertyFloat(p1, p2, f64::from_bits(u0), i1 as c_int, p0);
    };
    sift_crt_pg_open_index(u0: u64, i1: i64, out_ret: *mut u64) => {
        *out_ret = server::index_open(u0 as u32, i1 as c_int).addr() as u64;
    };
    sift_crt_pg_nblocks(p0: *mut HostRel, out_ret: *mut u64) => {
        *out_ret = u64::from(server::RelationGetNumberOfBlocksInFork(p0, 0));
    };
    sift_crt_pg_unlock_oid(oid: u64, lock: i64) => externs::UnlockRelationOid(oid as u32, lock as c_int);
    sift_crt_pg_agg_name(agg: *const Aggref, name: *mut u64) => {
        *name = externs::get_func_name(sys::pg_agg_fnoid(agg.cast())).addr() as u64;
    };
    sift_crt_pg_open_relation(u0: u64, i1: i64, out_ret: *mut u64) => {
        *out_ret = server::relation_open(u0 as u32, i1 as c_int).addr() as u64;
    };
    sift_crt_pg_open_table(u0: u64, i1: i64, out_ret: *mut u64) => {
        *out_ret = server::table_open(u0 as u32, i1 as c_int).addr() as u64;
    };
    sift_crt_pg_append_text(p0: *mut sift_abi::ffi::CStringInfoData, u0: u64) => {
        let t = server::pg_detoast_datum_packed(u0 as usize as *mut c_void);
        let mut len = 0u32;
        let data = externs::sift_f2e_pg_varlena_bytes(t.cast(), &raw mut len);
        externs::appendBinaryStringInfo(p0.cast(), data, len as c_int);
    };
    sift_crt_pg_text_len(p1: *mut c_char, u0: u64, out_ret: *mut u64) => {
        *out_ret = server::cstring_to_text_with_len(p1, u0 as c_int).addr() as u64;
    };
    sift_crt_pg_drop_snapshot(p0: *mut HostSnap, out_ret: *mut u64) => {
        if is_mvcc_snap(p0) {
            externs::UnregisterSnapshot(p0);
        }
        *out_ret = 0;
    };
    sift_crt_pg_unregister_snapshot(p0: *mut HostSnap, out_ret: *mut u64) => {
        externs::UnregisterSnapshot(p0);
        *out_ret = 0;
    };
    sift_crt_pg_build_info(p0: *mut HostRel, u0: u64, out_ret: *mut u64) => {
        let ii = server::BuildIndexInfo(p0);
        ii.byte_add(sys::pg_layout().index_concurrent).cast::<bool>().write(u0 != 0);
        *out_ret = ii.addr() as u64;
    };
    sift_crt_pg_expr_type(p0: *mut PgNode, out_ret: *mut u64) => {
        *out_ret = u64::from(server::exprType(p0));
    };
    sift_crt_pg_copy_opexpr(
        p0: *mut PgNode,
        out_p0: *mut *mut PgNode,
        out_p1: *mut *mut PgNode,
        out_p2: *mut *mut PgNode,
        out_u0: *mut u64,
        out_i1: *mut i64
    ) => {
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
    sift_crt_pg_qual_left(p0: *mut PgNode, p1: *mut PgNode, out_ret: *mut u64) => {
        let cp = server::copyObjectImpl(p0);
        let args = sys::pg_saop_args(cp.cast());
        if let Some(cell) = sys::pg_list_nth_cell(args, 0) {
            cell.byte_add(sys::pg_layout().cell_ptr)
                .cast::<*mut sys::Node>()
                .write(strip_relabel(p1.cast()));
        }
        *out_ret = cp.addr() as u64;
    };
    sift_crt_pg_bm25_stats(p0: *mut HostRel, p1: *mut SiftIndexStats) => {
        sift_pg_bm25::planner_maintenance::exports_plan::sift_bm25_stats(p0, p1.cast());
    };
    sift_crt_pg_f2_stats(p0: *mut HostRel, p1: *mut SiftIndexStats) => {
        sift_pg_f2_storage::storage::root::maint::inspect::sift_f2_index_stats(p0, p1.cast());
    };
    sift_crt_pg_col_stats(p0: *mut HostRel, p1: *mut SiftIndexStats) => {
        sift_pg_f1::maint::maintenance_exports::sift_col_stats(p0, p1);
    };
    sift_crt_pg_removable(p0: *mut HostRel, u0: u64, out_ret: *mut u64) => {
        *out_ret = u64::from(sift_pg_f1::store::directory_exports::sift_store_removable(p0, u0));
    };
    sift_crt_pg_read_dir(p0: *mut HostRel, out_ret: *mut u64) => {
        *out_ret = sift_pg_f1::store::abi::sift_dir_read(p0).addr() as u64;
    };
    sift_crt_pg_col_failure(p0: *mut HostRel, p1: *mut PgErrorData) => {
        sift_pg_f2_storage::storage::root::rel::meta_api::sift_col_meta_note_failure(p0, p1);
    };
    sift_crt_pg_track_step(p0: *mut HostRel, out_ret: *mut u64) => {
        *out_ret = sift_pg_f1::maint::maintenance_exports::sift_col_f1_track_step(p0) as u64;
    };
    sift_crt_pg_quarantine_info(p0: *mut HostRel, p1: *mut i32, p2: *mut c_char, u0: u64, out_ret: *mut u64) => {
        *out_ret = u64::from(sift_pg_f2_storage::manifest::rt::inspect::sift_f2_quarantine_info(p0, p1, p2, u0 as usize));
    };
    sift_crt_pg_request_worker(p0: *mut HostRel, u0: u64) => {
        crate::maint::core_ops_req::sift_maint_request_worker(p0, if u0 != 0 { 2 } else { 0 });
    };
    sift_crt_pg_spool_write(p0: *mut SiftSpool, p1: *mut u8, u0: u64) => {
        sift_pg_core::sys::runtime::spool::sift_spool_write(p0.cast(), p1, u0 as usize);
    };
    sift_crt_pg_init_catalog() => { let _ = crate::crt::catalog_callbacks::sift_catalog(); };
    sift_crt_pg_check_table(p0: *mut SiftCheck, u0: u64) => {
        sift_pg_table::am::router::sift_tbl_check(p0, u0 as u32);
    };
    sift_crt_pg_check_col(p0: *mut SiftCheck, u0: u64, u1: u64) => {
        sift_pg_col::am::connection_api::sift_col_check(p0, u0 as u32, u1 != 0);
    };
    sift_crt_pg_check_bm25(p0: *mut SiftCheck, u0: u64, u1: u64) => {
        sift_pg_bm25::planner_maintenance::exports_plan::sift_bm25_check(p0, u0 as u32, u1 != 0);
    };
    sift_crt_pg_analyzer_config(p0: *mut HostRel, p1: *mut SiftAnalyzerConfig) => {
        sift_pg_bm25::entry::misc_api::sift_analyzer_config_from_index(p0, p1.cast());
    };
    sift_crt_pg_analyzer_create(p0: *mut SiftAnalyzerConfig, out_ret: *mut u64) => {
        *out_ret = sift_pg_bm25::analyze_api::sift_analyzer_create(p0.cast(), mcxt_current()).addr() as u64;
    };
    sift_crt_pg_tokens(p0: *mut SiftAnalyzer, p1: *mut c_char, p2: *mut SiftToken, u0: u64, out_ret: *mut u64) => {
        *out_ret = sift_pg_bm25::analyze_api::sift_analyze_tokens(p0.cast(), p1, u0 as c_int, p2.cast()) as i64 as u64;
    };
    sift_crt_pg_publish_dir(p0: *mut HostWriteTarget, p1: *mut SiftDirChange) => {
        let wt = p0.cast::<super::pg_syms::CSiftWriteTarget>();
        sift_pg_f1::store::directory_exports::sift_dir_publish((*wt).index, p1.cast(), p0);
    };
    sift_crt_pg_pace_pay() => crate::maint::pace_crash::sift_f2_pace_pay();
    sift_crt_pg_par_rethrow(p0: *mut HostRel, p1: *mut SiftErr) => {
        sift_pg_core::sys::runtime::arena::sift_err_rethrow(p0, p1.cast());
    };
}

#[inline]
pub(super) unsafe fn sift_crt_pg_switch_context(p0: *const HostMemCtx) -> u64 {
    // SAFETY: Switches `CurrentMemoryContext` to `p0`.
    unsafe { mcxt_switch(p0.cast_mut()).addr() as u64 }
}
#[inline]
pub(super) unsafe fn sift_crt_pg_mvcc(p0: *const HostSnap) -> u64 {
    // SAFETY: `p0` is a valid `Snapshot`.
    u64::from(unsafe { is_mvcc_snap(p0) })
}
#[inline]
pub(super) unsafe fn sift_crt_pg_parallel_worker() -> u64 {
    // SAFETY: Non-throwing PostgreSQL parallel worker check.
    u64::from(unsafe { externs::sift_pg_is_parallel_worker() })
}
#[inline]
pub(super) unsafe fn sift_crt_pg_relation_info(p0: *const HostRel, p1: *const c_char) -> u64 {
    // SAFETY: `p0` is a valid `Relation`; `p1` is writable buffer of `16 + NAMEDATALEN` bytes.
    unsafe {
        let layout = sys::pg_layout();
        let rel = p0.cast::<sys::RelationData>();
        let relid = sys::pg_relation_id(rel);
        let rd_index = sys::pg_relation_index(rel);
        let heap_id = if rd_index.is_null() {
            relid
        } else {
            sys::pg_pg_index_indrelid(rd_index)
        };
        let rel_num = p0.byte_add(layout.relation_number).cast::<u32>().read();
        let rd_rel = sys::pg_relation_class(rel);
        let u = [relid, heap_id, rel_num, sys::pg_pg_class_am(rd_rel)];
        ptr::copy_nonoverlapping(u.as_ptr().cast::<u8>(), p1.cast_mut().cast(), 16);
        let name = rd_rel.byte_add(layout.class_name).cast::<u8>();
        ptr::copy_nonoverlapping(name, p1.cast_mut().cast::<u8>().add(16), NAMEDATALEN);
    }
    0
}
#[inline]
pub(super) unsafe fn sift_crt_pg_locator(p0: *const HostRel, p1: *const u8) -> u64 {
    // SAFETY: `p0` is a valid `Relation`; `p1` is writable `[u32; 5]`.
    unsafe {
        let layout = sys::pg_layout();
        let rel = p0.cast::<sys::RelationData>();
        let rd_rel = sys::pg_relation_class(rel);
        let rk = sys::pg_pg_class_relkind(rd_rel);
        let rp = sys::pg_pg_class_persistence(rd_rel);
        let has_storage = matches!(rk, b'r' | b'i' | b'S' | b't' | b'm');
        let o = [
            sys::pg_relation_id(rel),
            p0.byte_add(layout.relation_spc).cast::<u32>().read(),
            p0.byte_add(layout.relation_db).cast::<u32>().read(),
            p0.byte_add(layout.relation_number).cast::<u32>().read(),
            u32::from(rk) | (u32::from(rp) << 8) | (u32::from(has_storage) << 16),
        ];
        ptr::copy_nonoverlapping(o.as_ptr().cast::<u8>(), p1.cast_mut(), 20);
    }
    0
}
#[inline]
pub(super) unsafe fn sift_crt_pg_attr_types(p0: *const PgTupleDesc, p1: *const u32) -> u64 {
    // SAFETY: `p0` is a valid `TupleDesc`; `p1` is null or writable `[u32; natts]`.
    unsafe {
        let td = p0.cast::<sys::TupleDescData>();
        let natts = sys::pg_tupdesc_natts(td);
        if !p1.is_null() {
            let out = p1.cast_mut();
            for k in 0..(natts.max(0) as usize) {
                *out.add(k) = sys::pg_att_type(sys::pg_tupdesc_full_attr(td, k));
            }
        }
        natts as i64 as u64
    }
}
#[inline]
pub(super) unsafe fn sift_crt_pg_const_fields(p0: *const PgNode, p1: *const u64) -> u64 {
    // SAFETY: `p0` is a valid `Node`; `p1` is writable `[u64; 4]`.
    unsafe {
        let out = p1.cast_mut();
        let is_const = !p0.is_null() && sys::pg_node_tag(p0.cast()) == sys::pg_layout().t_const;
        *out = u64::from(is_const);
        if is_const {
            let c = p0.cast::<sys::Const>();
            *out.add(1) = u64::from(sys::pg_const_isnull(c));
            *out.add(2) = u64::from(sys::pg_const_type(c));
            *out.add(3) = sys::pg_const_value(c) as u64;
        }
    }
    0
}
#[inline]
pub(super) unsafe fn sift_crt_pg_var_fields(p0: *const PgNode, p1: *const u64) -> u64 {
    // SAFETY: `p0` is a valid `Node` (or null); `p1` is writable `[u64; 3]`.
    unsafe {
        let out = p1.cast_mut();
        let e = strip_relabel(p0.cast_mut().cast());
        let is_var = !e.is_null() && sys::pg_node_tag(e) == sys::pg_layout().t_var;
        *out = u64::from(is_var);
        if is_var {
            let v = e.cast::<sys::Var>();
            *out.add(1) = u64::from(sys::pg_var_levelsup(v));
            *out.add(2) = u64::from(sys::pg_var_attno(v) as u16);
        }
    }
    0
}
#[inline]
pub(super) unsafe fn sift_crt_pg_clause_kind(p0: *const PgNode) -> u64 {
    // SAFETY: `p0` is a valid `Node`.
    let tag = unsafe { sys::pg_node_tag(p0.cast()) };
    let l = sys::pg_layout();
    if tag == l.t_var || tag == l.t_boolexpr {
        1
    } else if tag == l.t_opexpr {
        2
    } else if tag == l.t_scalararrayopexpr {
        3
    } else if tag == l.t_nulltest {
        4
    } else {
        0
    }
}
#[inline]
pub(super) unsafe fn sift_crt_pg_opno(p0: *const PgNode) -> u64 {
    // SAFETY: `p0` is a valid `OpExpr`.
    u64::from(unsafe { sys::pg_op_no(p0.cast()) })
}
#[inline]
pub(super) unsafe fn sift_crt_pg_strip_lhs(p0: *const PgNode, p1: *const PgNode) -> u64 {
    // SAFETY: `p0` is a mutable `OpExpr` with at least one argument.
    unsafe {
        let args = sys::pg_op_args(p0.cast());
        if let Some(cell) = sys::pg_list_nth_cell(args, 0) {
            cell.byte_add(sys::pg_layout().cell_ptr)
                .cast::<*mut sys::Node>()
                .write(strip_relabel(p1.cast_mut().cast()));
        }
    }
    0
}
#[inline]
pub(super) unsafe fn sift_crt_pg_array_fields(p0: *const PgNode, p1: *const u64) -> u64 {
    // SAFETY: `p0` is a valid `ScalarArrayOpExpr`; `p1` is writable `[u64; 3]`.
    unsafe {
        let sa = p0.cast::<sys::ScalarArrayOpExpr>();
        let args = sys::pg_saop_args(sa);
        let out = p1.cast_mut();
        *out = sys::pg_list_nth_ptr::<sys::Node>(args, 0)
            .unwrap_or(ptr::null_mut())
            .addr() as u64;
        *out.add(1) = sys::pg_list_nth_ptr::<sys::Node>(args, 1)
            .unwrap_or(ptr::null_mut())
            .addr() as u64;
        *out.add(2) = (u64::from(sys::pg_saop_use_or(sa)) << 32) | u64::from(sys::pg_saop_opno(sa));
    }
    0
}
#[inline]
pub(super) unsafe fn sift_crt_pg_null_test(p0: *const PgNode, p1: *const Expr) -> u64 {
    // SAFETY: `p0` is a valid `NullTest`; `p1` is a writable `*mut *mut Expr` out-slot.
    unsafe {
        let nt = p0.cast::<sys::NullTest>();
        p1.cast_mut()
            .cast::<*mut sys::Expr>()
            .write(sys::pg_null_arg(nt));
        u64::from(sys::pg_null_row(nt))
    }
}
#[inline]
pub(super) unsafe fn sift_crt_pg_collation(p0: *const HostCallInfo) -> u64 {
    // SAFETY: `p0` is a valid `FunctionCallInfo`.
    u64::from(unsafe { sys::pg_fcinfo_collation(p0.cast()) })
}
#[inline]
pub(super) unsafe fn sift_crt_pg_index_ready(p0: *const HostRel) -> u64 {
    // SAFETY: `p0` is a valid index `Relation` with non-null `rd_index`.
    u64::from(unsafe { sys::pg_pg_index_isready(sys::pg_relation_index(p0.cast())) })
}
#[inline]
pub(super) unsafe fn sift_crt_pg_track_seal(claim: *const SiftMaintClaim) -> bool {
    // SAFETY: `claim` is a valid `CMaintClaim`; `SIFT_MK_TRACK_SEAL == 9`.
    unsafe { (*claim.cast::<sift_pg_f2_storage::host::CMaintClaim>()).kind == 9 }
}
