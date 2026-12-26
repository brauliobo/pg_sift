//! Unified PG host leaf dispatcher and direct Rust-to-Rust replacements for
//! `agg_exec_host_*.c`.
//!
//! All PG-throwing leaf operations run through a single `SIFT_HOST_TRY` boundary
//! (`sift_agg_leaf_op`), and non-throwing PG queries/teardowns run through
//! `sift_agg_leaf_query`. Every former Rust->C->Rust bounce now calls sibling
//! Rust modules directly inside `sift-ffi`.

#[cfg(feature = "host-pg")]
mod direct;
#[cfg(feature = "host-pg")]
mod direct_q;
pub(crate) mod dist;
pub(crate) mod dist_rows;
pub(crate) mod dist_tiered;
pub(crate) mod first_cells;
pub(crate) mod grp_compact;
pub(crate) mod grp_rec_out;
pub(crate) mod rows_th;
pub(crate) mod spill_stream;
pub(crate) mod win_topk;

use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};

pub(crate) use dist::*;
pub(crate) use dist_rows::*;
pub(crate) use dist_tiered::*;
pub(crate) use first_cells::*;
pub(crate) use rows_th::*;
pub(crate) use spill_stream::*;
pub(crate) use win_topk::*;

/// Unified argument carrier for `sift_agg_leaf_op` (`src/host_pg/agg_exec_leaf_ops.c`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct SiftAggLeafArgs {
    pub p: [*mut c_void; 10],
    pub u: [u64; 8],
    pub i: [i64; 4],
}

impl Default for SiftAggLeafArgs {
    fn default() -> Self {
        Self {
            p: [core::ptr::null_mut(); 10],
            u: [0; 8],
            i: [0; 4],
        }
    }
}

unsafe extern "C" {
    fn sift_agg_leaf_op(op: u32, a: *mut SiftAggLeafArgs, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_agg_leaf_query(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64;
}

/// Runs leaf opcode `op` and hands its results to `take` when it succeeds.
///
/// # Safety
/// `a` must hold the arguments `op` reads.
pub(crate) unsafe fn leaf_take(
    op: u32,
    mut a: SiftAggLeafArgs,
    err: *mut SiftErrBuf,
    take: impl FnOnce(&SiftAggLeafArgs),
) -> SiftStatus {
    // SAFETY: forwarded to the caller's contract.
    let st = unsafe { leaf_op(op, &mut a, err) };
    if st.is_ok() {
        take(&a);
    }
    st
}

/// Drains the distinct set `set` through `cb`, which reads `ctx`.
///
/// # Safety
/// `set` and `ctx` must match what `op` and `cb` expect.
pub(crate) unsafe fn leaf_drain<C>(
    op: u32,
    set: *mut c_void,
    cb: *const (),
    ctx: &mut C,
    mode: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to the caller's contract.
    unsafe {
        leaf_void(
            op,
            &[set, cb as *mut c_void, core::ptr::from_mut(ctx).cast()],
            &[mode],
            &[],
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn leaf_op(op: u32, a: &mut SiftAggLeafArgs, err: *mut SiftErrBuf) -> SiftStatus {
    #[cfg(feature = "host-pg")]
    if let Some(st) = unsafe { direct::try_direct_op(op, a, err) } {
        return st;
    }
    // SAFETY: `sift_agg_leaf_op` wraps PG calls inside `SIFT_HOST_TRY`.
    unsafe { sift_agg_leaf_op(op, a, err) }
}

#[inline]
pub(crate) unsafe fn leaf_q(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    #[cfg(feature = "host-pg")]
    if let Some(v) = unsafe { direct_q::try_direct_q(op, p0, p1, i0) } {
        return v;
    }
    // SAFETY: `sift_agg_leaf_query` executes non-throwing PG queries/teardowns.
    unsafe { sift_agg_leaf_query(op, p0, p1, i0) }
}

#[inline]
pub(crate) unsafe fn leaf_call(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    err: *mut SiftErrBuf,
) -> Result<SiftAggLeafArgs, SiftStatus> {
    let mut a = SiftAggLeafArgs::default();
    for (idx, &v) in p.iter().enumerate() {
        a.p[idx] = v;
    }
    for (idx, &v) in u.iter().enumerate() {
        a.u[idx] = v;
    }
    for (idx, &v) in i.iter().enumerate() {
        a.i[idx] = v;
    }
    let st = unsafe { leaf_op(op, &mut a, err) };
    if st.is_ok() { Ok(a) } else { Err(st) }
}

#[inline]
pub(crate) unsafe fn leaf_void(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { leaf_call(op, p, u, i, err) } {
        Ok(_) => SiftStatus::Ok,
        Err(st) => st,
    }
}

#[inline]
pub(crate) unsafe fn leaf_out_ptr(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    out_idx: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { leaf_call(op, p, u, i, err) } {
        Ok(a) => {
            unsafe { *out = a.p[out_idx] };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[inline]
pub(crate) unsafe fn leaf_out_bool(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    out_idx: usize,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { leaf_call(op, p, u, i, err) } {
        Ok(a) => {
            unsafe { *out = a.u[out_idx] != 0 };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[inline]
pub(crate) unsafe fn leaf_out_u32(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    out_idx: usize,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { leaf_call(op, p, u, i, err) } {
        Ok(a) => {
            unsafe { *out = a.u[out_idx] as u32 };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[inline]
pub(crate) unsafe fn leaf_out_i32(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    out_idx: usize,
    out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { leaf_call(op, p, u, i, err) } {
        Ok(a) => {
            unsafe { *out = a.i[out_idx] as i32 };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[inline]
pub(crate) unsafe fn drop_tx_guarded(
    rs: *mut c_void,
    drop_tx: unsafe extern "C" fn(*mut c_void),
    drop_mem: unsafe extern "C" fn(*mut c_void),
) {
    if !rs.is_null() {
        unsafe {
            if leaf_q(LQ_TX_LIVE, core::ptr::null(), core::ptr::null(), 0) != 0 {
                drop_tx(rs);
            } else {
                drop_mem(rs);
            }
        }
    }
}

#[inline]
pub(crate) unsafe fn call_group_acc_fn(
    fn_cb: *mut c_void,
    g: *const c_void,
    acc: *const c_void,
    mask: u32,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        leaf_out_bool(
            LOP_GROUP_CALL_CB,
            &[fn_cb, g.cast_mut(), acc.cast_mut()],
            &[3, u64::from(mask)],
            &[],
            2,
            found_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn leaf_sort_put(
    op: u32,
    sub_op: u64,
    sort: *mut c_void,
    in_slot: *mut c_void,
    n: i32,
    values: *const u64,
    isnull: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        leaf_void(
            op,
            &[
                sort,
                in_slot,
                values.cast_mut().cast(),
                isnull.cast_mut().cast(),
            ],
            &[sub_op],
            &[i64::from(n)],
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn resolve_genkeys_if_any(
    gkeys: *mut c_void,
    values: *mut u64,
    isnull: *mut bool,
    want: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if gkeys.is_null() {
        return SiftStatus::Ok;
    }
    unsafe {
        leaf_void(
            LOP_GENKEYS_OP,
            &[gkeys, values.cast(), isnull.cast()],
            &[4, u64::from(want)],
            &[],
            err,
        )
    }
}

// ---- Non-throwing query / teardown opcodes (`sift_agg_leaf_query`) ----
pub(crate) const LQ_HASH_BUDGET: u32 = 1;
pub(crate) const LQ_WORK_BUDGET: u32 = 2;
pub(crate) const LQ_SPILL_ARENA_LIMIT: u32 = 3;
pub(crate) const LQ_GPU_MODE: u32 = 4;
pub(crate) const LQ_COLLATE_IS_C: u32 = 5;
pub(crate) const LQ_VET_IS_MVCC: u32 = 6;
pub(crate) const LQ_VET_PREFETCH_DIST: u32 = 7;
pub(crate) const LQ_GPU_PID_ALIVE: u32 = 8;
pub(crate) const LQ_GPU_PID_GONE: u32 = 9;
pub(crate) const LQ_GPU_NOW_US: u32 = 10;
pub(crate) const LQ_GPU_MY_PID: u32 = 11;
pub(crate) const LQ_GPU_MY_PROCNO: u32 = 12;
pub(crate) const LQ_GPU_SET_LATCH: u32 = 13;
pub(crate) const LQ_TH_PLAN_ROWS: u32 = 17;
pub(crate) const LQ_GENKEYS_IS: u32 = 18;
pub(crate) const LQ_TOPK_TMP_RELEASE: u32 = 19;
pub(crate) const LQ_STORE_MIN_TUP: u32 = 20;
pub(crate) const LQ_SET_OUTER_TUPLE: u32 = 21;
pub(crate) const LQ_F4_DATUM_WIDE: u32 = 22;
pub(crate) const LQ_INT_KEY_DATUM: u32 = 23;
pub(crate) const LQ_GTOPK_SSUP_AT: u32 = 24;
pub(crate) const LQ_FIRST_OVER_BUDGET: u32 = 25;
pub(crate) const LQ_FIRST_ROW_CX_RESET: u32 = 26;
pub(crate) const LQ_FIRST_TSTORE_END: u32 = 27;
pub(crate) const LQ_FIRST_FREE_PG: u32 = 28;
pub(crate) const LQ_FIRST_PASS_FREE_PG: u32 = 29;
pub(crate) const LQ_PS_SRC_CLOSE: u32 = 30;
pub(crate) const LQ_PS_SPILL_END: u32 = 31;
pub(crate) const LQ_TH_FINISH_EVAL: u32 = 32;
pub(crate) const LQ_TH_CLOSE_PG: u32 = 33;
pub(crate) const LQ_TH_STORE_SLOT: u32 = 34;
pub(crate) const LQ_GTOPK_SORT_END: u32 = 35;
pub(crate) const LQ_DROP_SLOT: u32 = 36;
pub(crate) const LQ_BSORT_END: u32 = 37;
pub(crate) const LQ_OWN_REG: u32 = 38;
pub(crate) const LQ_OWN_DROP: u32 = 39;
pub(crate) const LQ_TX_LIVE: u32 = 40;
pub(crate) const LQ_TARENA_RESET: u32 = 41;
pub(crate) const LQ_INSTALL_OWN_CBS: u32 = 42;
pub(crate) const LQ_ROWS_TEXT_WORST: u32 = 43;
pub(crate) const LQ_TH_SPILL_DROP: u32 = 44;
pub(crate) const LQ_GROUP_ACC_OP: u32 = 46;
pub(crate) const LQ_SPEC_NVEC: u32 = 47;
pub(crate) const LQ_GROUP_ROW_TAKES: u32 = 48;
pub(crate) const LQ_FMASKS_ROWS: u32 = 49;
pub(crate) const LQ_GROUP_SET_NEEDS_CHECK: u32 = 50;
pub(crate) const LQ_AGG_SET_BYTES: u32 = 51;
pub(crate) const LQ_CHECK_INTERRUPTS: u32 = 52;

// ---- Throwing PG leaf opcodes (`sift_agg_leaf_op`) ----
pub(crate) const LOP_MCXT_CREATE: u32 = 1;
pub(crate) const LOP_GET_TYPLENBYVAL: u32 = 2;
pub(crate) const LOP_DATUM_COPY: u32 = 3;
pub(crate) const LOP_DATUM_SIZE: u32 = 4;
pub(crate) const LOP_CSTRING_TO_TEXT: u32 = 5;
pub(crate) const LOP_BUFFILE_READ_MAYBE_EOF: u32 = 6;
pub(crate) const LOP_BUFFILE_READ_REC: u32 = 7;
pub(crate) const LOP_TARENA_RESIZE: u32 = 8;
pub(crate) const LOP_TX_RESET: u32 = 9;
pub(crate) const LOP_WIN_VAR_WRITE: u32 = 10;
pub(crate) const LOP_WIN_VAR_READ: u32 = 11;
pub(crate) const LOP_EXEC_PROC_NODE: u32 = 12;
pub(crate) const LOP_TUPLESORT_PERFORM: u32 = 13;
pub(crate) const LOP_TUPLESORT_END: u32 = 14;
pub(crate) const LOP_PUT_DATUM_BYREF: u32 = 15;
pub(crate) const LOP_GENKEYS_OP: u32 = 16;
pub(crate) const LOP_AGG_GEN_OP: u32 = 17;
pub(crate) const LOP_DU64_OP: u32 = 18;
pub(crate) const LOP_DU64G_OP: u32 = 19;
pub(crate) const LOP_DICTSEEN_OP: u32 = 20;
pub(crate) const LOP_TIERED_OP: u32 = 21;
pub(crate) const LOP_FUSED_OP: u32 = 22;
pub(crate) const LOP_HBYTES_OP: u32 = 23;
pub(crate) const LOP_DKEY_DATUM: u32 = 24;
pub(crate) const LOP_MEM_OP: u32 = 25;
pub(crate) const LOP_TLHT_GSPILL_OP: u32 = 26;
pub(crate) const LOP_CELLS_ENTER: u32 = 27;
pub(crate) const LOP_CELLS_GROUPED_SLOTS: u32 = 28;
pub(crate) const LOP_CELLS_PRESIZE: u32 = 29;
pub(crate) const LOP_OWN_PUT_CB: u32 = 30;
pub(crate) const LOP_RW_ALLOC_ROWS: u32 = 31;
pub(crate) const LOP_RW_INIT_SLOT: u32 = 32;
pub(crate) const LOP_RW_SORT_OP: u32 = 33;
pub(crate) const LOP_RW_FIFO_OP: u32 = 34;
pub(crate) const LOP_RW_PREPARE_CB: u32 = 35;
pub(crate) const LOP_GROUP_LIFECYCLE: u32 = 36;
pub(crate) const LOP_FIRST_INIT: u32 = 41;
pub(crate) const LOP_FIRST_PASS_NEW: u32 = 42;
pub(crate) const LOP_FIRST_ROW_HASH: u32 = 43;
pub(crate) const LOP_FIRST_SAME_HELD: u32 = 44;
pub(crate) const LOP_FIRST_BEFORE_HELD: u32 = 45;
pub(crate) const LOP_FIRST_COPY_MIN: u32 = 46;
pub(crate) const LOP_FIRST_SPILL_PUT: u32 = 47;
pub(crate) const LOP_FIRST_SORT_OFFER: u32 = 48;
pub(crate) const LOP_FIRST_SORT_NEXT: u32 = 49;
pub(crate) const LOP_FIRST_TSTORE_GET: u32 = 50;
pub(crate) const LOP_PS_VARSTR_CMP: u32 = 53;
pub(crate) const LOP_PS_DATUM_CMP: u32 = 54;
pub(crate) const LOP_PS_INIT_DATUM_COL: u32 = 55;
pub(crate) const LOP_PS_SRC_NEXT: u32 = 56;
pub(crate) const LOP_PS_SPILL_OP: u32 = 57;
pub(crate) const LOP_GTOPK_INIT: u32 = 58;
pub(crate) const LOP_GTOPK_CMP: u32 = 59;
pub(crate) const LOP_GTOPK_ROW: u32 = 60;
pub(crate) const LOP_GTOPK_SORT: u32 = 61;
pub(crate) const LOP_TOPK_HAVING: u32 = 62;
pub(crate) const LOP_ROWS_INIT: u32 = 63;
pub(crate) const LOP_ROWS_BSORT: u32 = 64;
pub(crate) const LOP_ROWS_DATUM: u32 = 65;
pub(crate) const LOP_TH_INIT: u32 = 66;
pub(crate) const LOP_TH_EVAL_SPINE: u32 = 67;
pub(crate) const LOP_TH_SAVE_ROW: u32 = 68;
pub(crate) const LOP_TH_EQ: u32 = 69;
pub(crate) const LOP_TH_PROBE_EVAL: u32 = 70;
pub(crate) const LOP_TH_SPILL_ROW: u32 = 71;
pub(crate) const LOP_TH_PUT_CELL: u32 = 72;
pub(crate) const LOP_TH_RESTORE_ROW: u32 = 73;
pub(crate) const LOP_TH_CALL_EMIT: u32 = 74;
pub(crate) const LOP_TH_SPILL_OP: u32 = 75;
pub(crate) const LOP_TF_PUT_STRVIEW: u32 = 76;
pub(crate) const LOP_TF_FLUSH: u32 = 77;
pub(crate) const LOP_TF_EVAL_EXPR: u32 = 78;
pub(crate) const LOP_TF_SLOT_GETATTR: u32 = 79;
pub(crate) const LOP_TF_ALLOC_OUTER_SPEC: u32 = 80;
pub(crate) const LOP_TF_RUN_RAW: u32 = 81;
pub(crate) const LOP_WIN_CB: u32 = 82;
pub(crate) const LOP_STREAM_CB: u32 = 83;
pub(crate) const LOP_VET_OP: u32 = 84;
pub(crate) const LOP_GPU_OP: u32 = 85;
pub(crate) const LOP_GROUP_DATUM_OP: u32 = 86;
pub(crate) const LOP_GROUP_CALL_CB: u32 = 88;
pub(crate) const LOP_GROUP_FILTER_TAKE: u32 = 92;
pub(crate) const LOP_DIST_CALLBACK_OP: u32 = 94;
pub(crate) const LOP_GROUP_HT_OVERFLOW: u32 = 95;
