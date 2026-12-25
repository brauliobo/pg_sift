//! Shared PG C-API leaf bridge for Wave-32 Slice 4 (`src/host_pg/agg_exec_pg_tgv.c`):
//! `order` (BlockSort + RankSort), `vexpr` + `vexpr_ext` + `group/order`,
//! `gpu` + `fuse`, and `two-level` planner/executor.
//!
//! All PostgreSQL throwing calls in `agg_exec_pg_tgv.c` are wrapped in `SIFT_HOST_TRY`
//! so zero `siglongjmp` ever unwinds across a Rust stack frame.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};

/// Shared flat transfer buffer for `sift_tgv_*_op` leaf dispatchers.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTgvIo {
    pub p: [*mut c_void; 6],
    pub i: [i64; 6],
    pub u: [u64; 6],
    pub f: [f64; 2],
    pub b: [bool; 6],
}

impl Default for CTgvIo {
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 6],
            i: [0; 6],
            u: [0; 6],
            f: [0.0; 2],
            b: [false; 6],
        }
    }
}

pub(crate) use crate::r3_csys_ffi::par_pool::{sift_par_pool_threads, sift_par_pool_usable};

unsafe extern "C" {
    pub(crate) fn sift_host_pg_mcxt_create_small(
        parent: *mut HostMemCtx,
        name: *const c_char,
        out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub(crate) fn sift_tgv_store_min_tuple(slot: *mut c_void, row: *const u8);
    pub(crate) fn sift_tgv_clear_slot(slot: *mut c_void);

    pub(crate) fn sift_tgv_bsort_tuple_cmp(
        tuple_ctx: *mut c_void,
        a: *const u8,
        ak0: u64,
        anull: bool,
        b: *const u8,
        bk0: u64,
        bnull: bool,
        cmp_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub(crate) fn sift_tgv_bsort_put_slot_extract(
        tuple_ctx: *mut c_void,
        cx: *mut c_void,
        slot: *mut c_void,
        k0_out: *mut u64,
        flags_out: *mut u32,
        mt_out: *mut *mut u8,
        len_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub(crate) fn sift_tgv_order_op(op: u32, io: *mut CTgvIo, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_tgv_vx_op(op: u32, io: *mut CTgvIo, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_tgv_vx_row_try(
        op: u32,
        io: *mut CTgvIo,
        host_err_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_tgv_jorder_op(
        op: u32,
        a: u64,
        b: u64,
        c: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_tgv_gpu_built() -> bool;
    pub(crate) fn sift_tgv_gpu_op(op: u32, io: *mut CTgvIo, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_tgv_fuse_cb(
        op: c_int,
        vctx: *const c_void,
        io: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_tgv_two_state_tail(st: *mut c_void) -> *mut c_void;
    pub(crate) fn sift_tgv_two_op(op: u32, io: *mut CTgvIo, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_tgv_explain_op(
        op: u32,
        es: *mut c_void,
        label: *const c_char,
        unit: *const c_char,
        text: *const c_char,
        ival: i64,
        uval: u64,
        bval: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Rust equivalent of `SIFT_RS_CALL(rel, expr)`: delegates to `r3_f2_pc_ffi::pg_rs_call`
/// (with fallback for non-`host-pg` builds) so there is zero code duplication.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn tgv_pg_rs_call<F: FnOnce(*mut SiftErrBuf) -> SiftStatus>(
    rel: *mut c_void,
    f: F,
) {
    // SAFETY: forwards to canonical `pg_rs_call`.
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(rel, f) };
}

#[cfg(not(feature = "host-pg"))]
#[inline]
pub(crate) unsafe fn tgv_pg_rs_call<F: FnOnce(*mut SiftErrBuf) -> SiftStatus>(
    _rel: *mut c_void,
    f: F,
) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = f(&mut eb);
}

// ---- Order / BlockSort / RankSort opcodes ----

pub(crate) const ORD_BSORT_CTX_NEW: u32 = 1;
pub(crate) const ORD_CTX_MEM: u32 = 2;
pub(crate) const ORD_PAR_RUN: u32 = 3;
pub(crate) const ORD_BUFFILE_TELL: u32 = 4;
pub(crate) const ORD_BUFFILE_CREATE: u32 = 5;
pub(crate) const ORD_PHASE_VISIT: u32 = 6;
pub(crate) const ORD_BSORT_TUPLE_INIT: u32 = 7;
pub(crate) const ORD_BSORT_TUPLE_FREE: u32 = 8;
pub(crate) const ORD_RANK_CXT_NEW: u32 = 9;
pub(crate) const ORD_RANK_APPLY_CMP: u32 = 10;
pub(crate) const ORD_RANK_DETOAST: u32 = 11;
pub(crate) const ORD_RANK_TOAST_RAW_SIZE: u32 = 12;
pub(crate) const ORD_SLOT_NEW: u32 = 13;
pub(crate) const ORD_SLOT_DROP: u32 = 14;
pub(crate) const ORD_RANK_SLOT_GETATTR: u32 = 15;
pub(crate) const ORD_RANK_EXEC_CHILD: u32 = 16;
pub(crate) const ORD_WORK_MEM_BYTES: u32 = 17;
pub(crate) const ORD_RANK_RSTAT_SKIP: u32 = 18;
pub(crate) const ORD_RANK_BEGIN_PG: u32 = 19;
pub(crate) const ORD_RANK_SET_RS: u32 = 20;
pub(crate) const ORD_RANK_GET_INFO: u32 = 21;
pub(crate) const ORD_RANK_END_PG: u32 = 22;
pub(crate) const ORD_RANK_RESCAN_PG: u32 = 23;
pub(crate) const ORD_RANK_EXPLAIN_KEYS: u32 = 24;

// ---- Explain opcodes ----

pub(crate) const EXP_TEXT: u32 = 1;
pub(crate) const EXP_INT: u32 = 2;
pub(crate) const EXP_UINT: u32 = 3;
pub(crate) const EXP_OPEN_GROUP: u32 = 4;
pub(crate) const EXP_CLOSE_GROUP: u32 = 5;

// ---- Vexpr / Vexpr-Ext / Group-Order opcodes ----

pub(crate) const VX_ROW_NUM_ARITH: u32 = 1;
pub(crate) const VX_ROW_CAST_NUM: u32 = 2;
pub(crate) const VX_ROW_NUM_CMP: u32 = 3;
pub(crate) const VX_ROW_NUM_IN: u32 = 4;
pub(crate) const VX_ROW_VARSTR_CMP: u32 = 5;
pub(crate) const VX_ROW_LIKE_FB: u32 = 6;
pub(crate) const VX_ROW_REGEX: u32 = 7;
pub(crate) const VX_ROW_JSONB_TEXT: u32 = 8;
pub(crate) const VX_ROW_STR_UNARY: u32 = 9;

pub(crate) const VX_OP_INSPECT: u32 = 1;
pub(crate) const VX_OP_INPUT_INIT: u32 = 2;
pub(crate) const VX_OP_VAR_INFO: u32 = 3;
pub(crate) const VX_OP_INPUT_HOLDS: u32 = 4;
pub(crate) const VX_OP_DATUM_COPY_VARLENA: u32 = 5;
pub(crate) const VX_OP_NUMERIC_CONST: u32 = 6;
pub(crate) const VX_OP_TEXT_PARTS: u32 = 7;
pub(crate) const VX_OP_PARAM_EVAL: u32 = 8;
pub(crate) const VX_OP_ZONE_RESOLVE: u32 = 9;
pub(crate) const VX_OP_DATE_COERCED: u32 = 10;
pub(crate) const VX_OP_UNWRAP_CONST: u32 = 11;
pub(crate) const VX_OP_LIST_NTH: u32 = 12;
pub(crate) const VX_OP_CASE_WHEN_NTH: u32 = 13;
pub(crate) const VX_OP_ARRAY_UNPACK: u32 = 14;
pub(crate) const VX_OP_QUAL_PREPASS: u32 = 15;
pub(crate) const VX_OP_TEXT_CONST: u32 = 16;
pub(crate) const VX_OP_COLL_INFO: u32 = 17;
pub(crate) const VX_OP_EXT_PAT_TEXT: u32 = 18;
pub(crate) const VX_OP_EXT_NODE_INFO: u32 = 19;
pub(crate) const VX_OP_LIST_LEN: u32 = 20;
pub(crate) const VX_OP_IN_SET_ADD_NUM: u32 = 21;
pub(crate) const VX_OP_VEXPR_FILTER: u32 = 22;
pub(crate) const VX_OP_GROUP_ORDER_INIT: u32 = 23;
pub(crate) const VX_OP_GROUP_ORDER_STEP: u32 = 24;
pub(crate) const VX_OP_GROUP_ORDER_NEXT_SLOT: u32 = 25;
pub(crate) const VX_OP_GROUP_ORDER_END: u32 = 26;
pub(crate) const VX_OP_GROUP_ORDER_SPREAD: u32 = 27;
pub(crate) const VX_OP_GROUP_ORDER_SWEEP: u32 = 28;
pub(crate) const VX_OP_EXPLAIN_META: u32 = 29;
pub(crate) const VX_OP_IN_SET_NUM_COPY: u32 = 30;

// ---- GPU / Worker opcodes ----

pub(crate) const GPU_OP_FORMAT: u32 = 1;
pub(crate) const GPU_OP_CMP_STRAT: u32 = 2;
pub(crate) const GPU_OP_TOPK_ORDER: u32 = 3;
pub(crate) const GPU_OP_PLAN_CALL: u32 = 4;
pub(crate) const GPU_OP_UNITS_OPEN: u32 = 5;
pub(crate) const GPU_OP_FOLD_GROUP: u32 = 6;
pub(crate) const GPU_OP_GROUP_NEW_FREE: u32 = 7;
pub(crate) const GPU_OP_DIAG_WARN: u32 = 8;
pub(crate) const GPU_OP_DIAG_ERR: u32 = 9;
pub(crate) const GPU_OP_DSM_TRY: u32 = 10;
pub(crate) const GPU_OP_DSM_FIND: u32 = 11;
pub(crate) const GPU_OP_REG_WORKER: u32 = 12;
pub(crate) const GPU_OP_WAIT_LATCH: u32 = 13;
pub(crate) const GPU_OP_NOW_US: u32 = 14;
pub(crate) const GPU_OP_CANCELLED: u32 = 15;
pub(crate) const GPU_OP_IDLE_RELEASE: u32 = 16;
pub(crate) const GPU_OP_WORKER_INIT: u32 = 17;
pub(crate) const GPU_OP_WORKER_SERVE_TRY: u32 = 18;
pub(crate) const GPU_OP_WORKER_LOG: u32 = 19;
pub(crate) const GPU_OP_WORKER_EXIT: u32 = 20;
pub(crate) const GPU_OP_MCXT_RELEASE_DEL: u32 = 21;
pub(crate) const GPU_OP_OWN_PTR: u32 = 22;
pub(crate) const GPU_OP_TOPN_SPEC_INFO: u32 = 23;
pub(crate) const GPU_OP_VAR_CONST: u32 = 24;
pub(crate) const GPU_OP_NULLTEST_VAR: u32 = 25;
pub(crate) const GPU_OP_INLIST_UNPACK: u32 = 26;
pub(crate) const GPU_OP_INDEX_OPFAMILY: u32 = 27;
pub(crate) const GPU_OP_NODE_TAG_GPU: u32 = 28;
pub(crate) const GPU_OP_FUSE_CURSOR_BITS: u32 = 29;

// ---- Two-Level Plan / Exec / Join / Spine / Disjoint opcodes ----

pub(crate) const TWO_OP_LIST: u32 = 1;
pub(crate) const TWO_OP_BMS: u32 = 2;
pub(crate) const TWO_OP_NODE: u32 = 3;
pub(crate) const TWO_OP_CAT: u32 = 4;
pub(crate) const TWO_OP_PLAN: u32 = 5;
pub(crate) const TWO_OP_EXEC: u32 = 6;
pub(crate) const TWO_OP_TSORT: u32 = 7;
pub(crate) const TWO_OP_STORE: u32 = 8;
pub(crate) const TWO_OP_EXTPLAN: u32 = 9;
pub(crate) const TWO_OP_AGG_CALL: u32 = 10;
pub(crate) const TWO_OP_EXPLAIN: u32 = 11;
pub(crate) const TWO_OP_STATE_CSS: u32 = 12;

#[inline]
pub(crate) unsafe fn mcxt_alloc(
    cx: *mut c_void,
    bytes: usize,
    zero: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sift_host_alloc` runs under `SIFT_HOST_TRY` and populates `err` on failure.
    let p = unsafe {
        sift_host_alloc(
            cx.cast::<HostMemCtx>(),
            ptr::null_mut(),
            bytes,
            0,
            zero,
            err,
        )
    };
    if p.is_null() {
        return SiftStatus::ErrOom;
    }
    // SAFETY: `out` is valid writable pointer.
    unsafe { *out = p };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn mcxt_pfree(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `sift_host_free` delegates to `pfree`.
        unsafe { sift_host_free(ptr) };
    }
}

#[inline]
pub(crate) unsafe fn mcxt_reset(cx: *mut c_void) {
    if !cx.is_null() {
        let mut io = CTgvIo::default();
        io.p[0] = cx;
        let _ = unsafe { sift_tgv_order_op(25, &mut io, ptr::null_mut()) };
    }
}

#[inline]
pub(crate) unsafe fn mcxt_delete(cx: *mut c_void) {
    if !cx.is_null() {
        let mut io = CTgvIo::default();
        io.p[0] = cx;
        let _ = unsafe { sift_tgv_order_op(26, &mut io, ptr::null_mut()) };
    }
}

#[inline]
pub(crate) unsafe fn ord_ctx_mem(cx: *mut c_void, recurse: bool) -> u64 {
    let mut io = CTgvIo::default();
    io.p[0] = cx;
    io.b[0] = recurse;
    // SAFETY: `ORD_CTX_MEM` does not throw and writes allocated bytes into `io.u[0]`.
    let _ = unsafe { sift_tgv_order_op(ORD_CTX_MEM, &mut io, ptr::null_mut()) };
    io.u[0]
}

#[inline]
pub(crate) unsafe fn ord_work_mem_bytes() -> usize {
    let mut io = CTgvIo::default();
    // SAFETY: `ORD_WORK_MEM_BYTES` reads PG `work_mem`.
    let _ = unsafe { sift_tgv_order_op(ORD_WORK_MEM_BYTES, &mut io, ptr::null_mut()) };
    io.u[0] as usize
}

#[inline]
pub(crate) unsafe fn ord_buffile_tell(f: *mut HostBufFile, fileno: *mut c_int, offset: *mut i64) {
    let mut io = CTgvIo::default();
    io.p[0] = f.cast::<c_void>();
    // SAFETY: `ORD_BUFFILE_TELL` calls `BufFileTell`.
    let _ = unsafe { sift_tgv_order_op(ORD_BUFFILE_TELL, &mut io, ptr::null_mut()) };
    // SAFETY: output pointers are writable.
    unsafe {
        *fileno = io.i[0] as c_int;
        *offset = io.i[1];
    }
}

#[inline]
pub(crate) unsafe fn ord_buffile_create(
    cx: *mut c_void,
    out: *mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CTgvIo::default();
    io.p[0] = cx;
    // SAFETY: `ORD_BUFFILE_CREATE` runs under `SIFT_HOST_TRY`.
    let st = unsafe { sift_tgv_order_op(ORD_BUFFILE_CREATE, &mut io, err) };
    if st == SiftStatus::Ok {
        // SAFETY: `out` is writable.
        unsafe { *out = io.p[1].cast::<HostBufFile>() };
    }
    st
}

#[inline]
pub(crate) unsafe fn ord_phase_visit(which: u32) {
    let mut io = CTgvIo::default();
    io.u[0] = u64::from(which);
    // SAFETY: `ORD_PHASE_VISIT` invokes `sift_phase_visit`.
    let _ = unsafe { sift_tgv_order_op(ORD_PHASE_VISIT, &mut io, ptr::null_mut()) };
}

#[inline]
pub(crate) unsafe fn explain_text(
    es: *mut c_void,
    label: *const c_char,
    val: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: wrapped in `SIFT_HOST_TRY` in `agg_exec_pg_tgv.c`.
    unsafe { sift_tgv_explain_op(EXP_TEXT, es, label, ptr::null(), val, 0, 0, false, err) }
}

#[inline]
pub(crate) unsafe fn explain_int(
    es: *mut c_void,
    label: *const c_char,
    unit: *const c_char,
    val: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: wrapped in `SIFT_HOST_TRY` in `agg_exec_pg_tgv.c`.
    unsafe { sift_tgv_explain_op(EXP_INT, es, label, unit, ptr::null(), val, 0, false, err) }
}

#[inline]
pub(crate) unsafe fn explain_uint(
    es: *mut c_void,
    label: *const c_char,
    unit: *const c_char,
    val: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: wrapped in `SIFT_HOST_TRY` in `agg_exec_pg_tgv.c`.
    unsafe { sift_tgv_explain_op(EXP_UINT, es, label, unit, ptr::null(), 0, val, false, err) }
}

#[inline]
pub(crate) unsafe fn explain_group(
    open: bool,
    es: *mut c_void,
    grp: *const c_char,
    label: *const c_char,
    labeled: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let op = if open {
        EXP_OPEN_GROUP
    } else {
        EXP_CLOSE_GROUP
    };
    // SAFETY: wrapped in `SIFT_HOST_TRY` in `agg_exec_pg_tgv.c`.
    unsafe { sift_tgv_explain_op(op, es, grp, label, ptr::null(), 0, 0, labeled, err) }
}
