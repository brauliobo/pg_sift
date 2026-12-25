//! Unified PG leaf wrappers and direct Rust calls for `topn_rows`, `two_hash`,
//! `two_hash_spill`, `group_spill*`, `group_rows*`, `stream_exec`, `vet`, `gpu_slot`,
//! `group_ext`, and `spill_set`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec};
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_aex_ffi::stream_exec::{CSiftStreamBatch, CSiftStreamGroup, CSiftStreamRow};
use crate::r3_aex_ffi::two_hash::{CTwoHash, HashRow};
use crate::r3_aex_ffi::vet::CSiftAggVet;
use crate::r3_apv_ffi::group_ffi::{
    sift_rs_group_append_key_str, sift_rs_group_merge_acc, sift_rs_group_update_set,
};

use super::grp_compact::{group_compact_flush_rs, group_sets_unfold_rs};
use super::{
    LOP_AGG_GEN_OP, LOP_BUFFILE_READ_MAYBE_EOF, LOP_BUFFILE_READ_REC, LOP_DATUM_SIZE,
    LOP_EXEC_PROC_NODE, LOP_GENKEYS_OP, LOP_GPU_OP, LOP_GROUP_HT_OVERFLOW, LOP_GROUP_LIFECYCLE,
    LOP_HBYTES_OP, LOP_MEM_OP, LOP_OWN_PUT_CB, LOP_PUT_DATUM_BYREF, LOP_ROWS_BSORT, LOP_ROWS_DATUM,
    LOP_ROWS_INIT, LOP_RW_ALLOC_ROWS, LOP_RW_FIFO_OP, LOP_RW_INIT_SLOT, LOP_RW_PREPARE_CB,
    LOP_RW_SORT_OP, LOP_STREAM_CB, LOP_TARENA_RESIZE, LOP_TH_CALL_EMIT, LOP_TH_EQ,
    LOP_TH_EVAL_SPINE, LOP_TH_INIT, LOP_TH_PROBE_EVAL, LOP_TH_PUT_CELL, LOP_TH_RESTORE_ROW,
    LOP_TH_SAVE_ROW, LOP_TH_SPILL_OP, LOP_TH_SPILL_ROW, LOP_TLHT_GSPILL_OP, LOP_TUPLESORT_END,
    LOP_TUPLESORT_PERFORM, LOP_TX_RESET, LOP_VET_OP, LQ_BSORT_END, LQ_DROP_SLOT, LQ_F4_DATUM_WIDE,
    LQ_FN_PTR, LQ_GPU_MODE, LQ_GPU_MY_PID, LQ_GPU_MY_PROCNO, LQ_GPU_NOW_US, LQ_GPU_PID_ALIVE,
    LQ_GPU_PID_GONE, LQ_GPU_SET_LATCH, LQ_GROUP_ACC_OP, LQ_INSTALL_OWN_CBS, LQ_INT_KEY_DATUM,
    LQ_ROWS_TEXT_WORST, LQ_SPEC_NVEC, LQ_SPILL_ARENA_LIMIT, LQ_STORE_MIN_TUP, LQ_TARENA_RESET,
    LQ_TH_CLOSE_PG, LQ_TH_FINISH_EVAL, LQ_TH_PLAN_ROWS, LQ_TH_SPILL_DROP, LQ_TH_STORE_SLOT,
    LQ_VET_IS_MVCC, LQ_VET_PREFETCH_DIST, SiftAggLeafArgs, leaf_op, leaf_q,
};

// ---- 0. `agg1_exec_ffi` helpers (`group_ext`, `spill_set`) ----

pub(crate) unsafe fn sift_agg1_tarena_resize_safe(
    ar: *mut c_void,
    p: *mut c_void,
    room: usize,
    need: usize,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = ar;
    a.p[1] = p;
    a.u[0] = room as u64;
    a.u[1] = need as u64;
    let st = unsafe { leaf_op(LOP_TARENA_RESIZE, &mut a, err) };
    if st.is_ok() {
        unsafe { *out_ptr = a.p[2] };
    }
    st
}

pub(crate) unsafe fn sift_agg1_buffile_read_maybe_eof(
    f: *mut HostBufFile,
    dst: *mut u8,
    len: usize,
    eof_ok: bool,
    nread_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = f.cast();
    a.p[1] = dst.cast();
    a.u[0] = len as u64;
    a.u[1] = u64::from(eof_ok);
    let st = unsafe { leaf_op(LOP_BUFFILE_READ_MAYBE_EOF, &mut a, err) };
    if st.is_ok() {
        unsafe { *nread_out = a.u[2] as usize };
    }
    st
}

// ---- 1. `topn_rows` ----

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_rows_init_pg(
    cx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
    base_typid_out: *mut u32,
    text_items_out: *mut u32,
    simd_key0_out: *mut bool,
    desc_out: *mut bool,
    bounded: bool,
    by_code: bool,
    desc_tup_out: *mut *mut c_void,
    sort_out: *mut *mut c_void,
    in_out: *mut *mut c_void,
    out_slot_out: *mut *mut c_void,
    tmp_out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        super::leaf_call(
            LOP_ROWS_INIT,
            &[cx.cast(), spec.cast_mut().cast(), base_typid_out.cast()],
            &[u64::from(bounded), u64::from(by_code)],
            &[],
            err,
        )
    } {
        Ok(a) => {
            unsafe {
                *text_items_out = a.u[2] as u32;
                *simd_key0_out = a.u[3] != 0;
                *desc_out = a.u[4] != 0;
                *desc_tup_out = a.p[3];
                *sort_out = a.p[4];
                *in_out = a.p[5];
                *out_slot_out = a.p[6];
                *tmp_out = a.p[7].cast();
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_rows_sort_put(
    sort: *mut c_void,
    in_slot: *mut c_void,
    n: i32,
    values: *const u64,
    isnull: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::leaf_sort_put(LOP_ROWS_BSORT, 0, sort, in_slot, n, values, isnull, err) }
}

pub(crate) unsafe fn sift_r3_rows_sort_finish(
    sort: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 1;
    a.p[0] = sort;
    unsafe { leaf_op(LOP_ROWS_BSORT, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_rows_sort_next(
    sort: *mut c_void,
    out_slot: *mut c_void,
    n: i32,
    values: *mut u64,
    isnull: *mut bool,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_out_bool(
            LOP_ROWS_BSORT,
            &[sort, out_slot, values.cast(), isnull.cast()],
            &[2],
            &[i64::from(n)],
            1,
            got_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_rows_sort_skip(
    sort: *mut c_void,
    n: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 3;
    a.p[0] = sort;
    a.i[0] = n;
    unsafe { leaf_op(LOP_ROWS_BSORT, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_rows_sort_end(
    sort: *mut c_void,
    in_slot: *mut c_void,
    out_slot: *mut c_void,
) {
    unsafe {
        leaf_q(LQ_BSORT_END, sort, ptr::null(), 0);
        leaf_q(LQ_DROP_SLOT, in_slot, ptr::null(), 0);
        leaf_q(LQ_DROP_SLOT, out_slot, ptr::null(), 0);
    }
}

pub(crate) unsafe fn sift_r3_rows_text_datum(
    p: *const u8,
    len: u32,
    sbuf: *mut u8,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = p.cast_mut().cast();
    a.p[1] = sbuf.cast();
    a.u[1] = u64::from(len);
    let st = unsafe { leaf_op(LOP_ROWS_DATUM, &mut a, err) };
    if st.is_ok() {
        unsafe { *out = a.u[2] };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_rows_key_datum(
    spec: *const CSiftAggSpec,
    base_typid: u32,
    k: i32,
    v: *const CSiftVec,
    row: u16,
    sbuf: *mut u8,
    val_out: *mut u64,
    isnull_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_call(
            LOP_ROWS_DATUM,
            &[spec.cast_mut().cast(), v.cast_mut().cast(), sbuf.cast()],
            &[1, u64::from(base_typid), u64::from(row)],
            &[i64::from(k)],
            err,
        )
        .map(|a| {
            *val_out = a.u[3];
            *isnull_out = a.u[4] != 0;
        })
        .err()
        .unwrap_or(SiftStatus::Ok)
    }
}

pub(crate) unsafe fn sift_r3_rows_int_key_datum(typid: u32, val: i64) -> u64 {
    unsafe {
        leaf_q(
            LQ_INT_KEY_DATUM,
            typid as usize as *const c_void,
            ptr::null(),
            val,
        )
    }
}

pub(crate) unsafe fn sift_r3_rows_datum_f4_wide(d: u64) -> f64 {
    f64::from_bits(unsafe { leaf_q(LQ_F4_DATUM_WIDE, ptr::null(), ptr::null(), d as i64) })
}

pub(crate) unsafe fn sift_r3_rows_text_worst_bytes(
    worst: u64,
    ptr_out: *mut *const u8,
    len_out: *mut u32,
) {
    let len = unsafe {
        leaf_q(
            LQ_ROWS_TEXT_WORST,
            worst as usize as *const c_void,
            ptr_out.cast(),
            0,
        )
    };
    unsafe { *len_out = len as u32 };
}

unsafe extern "C" {
    pub(crate) fn sift_r3_rows_cand_compare_fn()
    -> unsafe extern "C" fn(*mut c_void, i32, u64, bool, *mut c_void) -> i32;
}

pub(crate) unsafe fn sift_r3_rows_datum_value_fn()
-> unsafe extern "C" fn(*mut c_void, i32, *mut bool) -> u64 {
    crate::r3_aex_ffi::topn_rows::sift_rs_rows_datum_value_cb
}

// ---- 2. `two_hash` & `two_hash_spill` ----

pub(crate) unsafe fn sift_r3_th_init_pg(
    dim: *mut c_void,
    ps: *mut c_void,
    econtext: *mut c_void,
    cx: *mut HostMemCtx,
    h: *mut CTwoHash,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = dim;
    a.p[1] = ps;
    a.p[2] = econtext;
    a.p[3] = cx.cast();
    a.p[4] = h.cast();
    unsafe { leaf_op(LOP_TH_INIT, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_th_exec_proc_node(
    ps: *mut c_void,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = ps;
    let st = unsafe { leaf_op(LOP_EXEC_PROC_NODE, &mut a, err) };
    if st.is_ok() {
        unsafe { *slot_out = a.p[1] };
    }
    st
}

pub(crate) unsafe fn sift_r3_th_plan_rows(ps: *const c_void) -> f64 {
    f64::from_bits(unsafe { leaf_q(LQ_TH_PLAN_ROWS, ps, ptr::null(), 0) })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_th_eval_spine_row(
    h: *mut CTwoHash,
    slot: *mut c_void,
    hash_out: *mut u64,
    tup_out: *mut *mut c_void,
    tlen_out: *mut u32,
    bytes_out: *mut usize,
    keep_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = h.cast();
    a.p[1] = slot;
    let st = unsafe { leaf_op(LOP_TH_EVAL_SPINE, &mut a, err) };
    if st.is_ok() {
        unsafe {
            *hash_out = a.u[0];
            *tup_out = a.p[2];
            *tlen_out = a.u[1] as u32;
            *bytes_out = a.u[2] as usize;
            *keep_out = a.u[3] != 0;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_th_save_row_in_rows_cx(
    h: *mut CTwoHash,
    tmp_tup: *mut c_void,
    tlen: u32,
    dst_row: *mut HashRow,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = h.cast();
    a.p[1] = tmp_tup;
    a.p[2] = dst_row.cast();
    a.u[0] = u64::from(tlen);
    unsafe { leaf_op(LOP_TH_SAVE_ROW, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_th_finish_eval(h: *mut CTwoHash) {
    unsafe { leaf_q(LQ_TH_FINISH_EVAL, h.cast(), ptr::null(), 0) };
}

pub(crate) unsafe fn sift_r3_th_spine_rows_eq(
    h: *const CTwoHash,
    r0: *const HashRow,
    r1: *const HashRow,
    eq_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_out_bool(
            LOP_TH_EQ,
            &[
                h.cast_mut().cast(),
                r0.cast_mut().cast(),
                r1.cast_mut().cast(),
            ],
            &[0],
            &[],
            1,
            eq_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_th_row_equals_probe(
    h: *const CTwoHash,
    r: *const HashRow,
    eq_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 1;
    a.p[0] = h.cast_mut().cast();
    a.p[1] = r.cast_mut().cast();
    let st = unsafe { leaf_op(LOP_TH_EQ, &mut a, err) };
    if st.is_ok() {
        unsafe { *eq_out = a.u[1] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_th_eval_match(
    h: *mut CTwoHash,
    tup: *mut c_void,
    match_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 2;
    a.p[0] = h.cast();
    a.p[1] = tup;
    let st = unsafe { leaf_op(LOP_TH_EQ, &mut a, err) };
    if st.is_ok() {
        unsafe { *match_out = a.u[1] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_th_store_slot(h: *mut CTwoHash, tup: *mut c_void) -> *mut c_void {
    unsafe { leaf_q(LQ_TH_STORE_SLOT, h.cast(), tup, 0) as usize as *mut c_void }
}

pub(crate) unsafe fn sift_r3_th_probe_eval(
    h: *mut CTwoHash,
    cell: *mut c_void,
    can_match_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = h.cast();
    a.p[1] = cell;
    let st = unsafe { leaf_op(LOP_TH_PROBE_EVAL, &mut a, err) };
    if st.is_ok() {
        unsafe { *can_match_out = a.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_th_spill_row(
    h: *mut CTwoHash,
    r: *const HashRow,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = h.cast();
    a.p[1] = r.cast_mut().cast();
    unsafe { leaf_op(LOP_TH_SPILL_ROW, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_th_spill_create(
    cx: *mut HostMemCtx,
    nparts: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = cx.cast();
    a.u[1] = u64::from(nparts);
    let st = unsafe { leaf_op(LOP_TH_SPILL_OP, &mut a, err) };
    if st.is_ok() {
        unsafe { *out = a.p[1] };
    }
    st
}

pub(crate) unsafe fn sift_r3_th_put_cell_pg(
    h: *mut CTwoHash,
    cell: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = h.cast();
    a.p[1] = cell;
    unsafe { leaf_op(LOP_TH_PUT_CELL, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_th_close_pg(h: *mut CTwoHash) {
    unsafe { leaf_q(LQ_TH_CLOSE_PG, h.cast(), ptr::null(), 0) };
}

pub(crate) unsafe fn sift_r3_th_spill_rewind(
    sp: *mut c_void,
    p: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 1;
    a.p[0] = sp;
    a.u[1] = u64::from(p);
    unsafe { leaf_op(LOP_TH_SPILL_OP, &mut a, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_th_spill_get(
    sp: *mut c_void,
    p: u32,
    hash_out: *mut u64,
    buf_io: *mut *mut u8,
    cap_io: *mut u32,
    len_out: *mut u32,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_call(
            LOP_TH_SPILL_OP,
            &[sp, buf_io.cast(), cap_io.cast()],
            &[2, u64::from(p)],
            &[],
            err,
        )
        .map(|a| {
            *hash_out = a.u[2];
            *len_out = a.u[3] as u32;
            *got_out = a.u[4] != 0;
        })
        .err()
        .unwrap_or(SiftStatus::Ok)
    }
}

pub(crate) unsafe fn sift_r3_th_spill_put_raw(
    sp: *mut c_void,
    p: u32,
    hash: u64,
    data: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 3;
    a.p[0] = sp;
    a.p[1] = data.cast_mut().cast();
    a.u[1] = u64::from(p);
    a.u[2] = hash;
    a.u[3] = u64::from(len);
    unsafe { leaf_op(LOP_TH_SPILL_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_th_spill_drop(sp: *mut c_void, p: u32) {
    unsafe { leaf_q(LQ_TH_SPILL_DROP, sp, ptr::null(), i64::from(p)) };
}

pub(crate) unsafe fn sift_r3_th_spill_level_part(hash: u64, level: u32, nparts: u32) -> u32 {
    let mixed = if level == 0 {
        hash
    } else {
        let mut k = hash.wrapping_add(u64::from(level).wrapping_mul(sift_abi::hash::SIFT_FIB64));
        k ^= k >> 33;
        k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
        k ^= k >> 33;
        k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        k ^ (k >> 33)
    };
    ((mixed >> 32) as u32) & (nparts - 1)
}

pub(crate) unsafe fn sift_r3_th_restore_spilled_row(
    h: *mut CTwoHash,
    hash: u64,
    dst_row: *mut HashRow,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = h.cast();
    a.p[1] = dst_row.cast();
    a.u[0] = hash;
    unsafe { leaf_op(LOP_TH_RESTORE_ROW, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_th_store_min_tup(buf: *const u8, slot: *mut c_void) {
    unsafe { leaf_q(LQ_STORE_MIN_TUP, buf.cast(), slot, 0) };
}

pub(crate) unsafe fn sift_r3_th_call_emit(
    emit: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void),
    arg: *mut c_void,
    cell_slot: *mut c_void,
    spine_slot: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = emit as *const () as *mut c_void;
    a.p[1] = arg;
    a.p[2] = cell_slot;
    a.p[3] = spine_slot;
    unsafe { leaf_op(LOP_TH_CALL_EMIT, &mut a, err) }
}
