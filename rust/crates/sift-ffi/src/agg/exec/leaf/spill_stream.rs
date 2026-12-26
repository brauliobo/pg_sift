//! Unified PG leaf wrappers for `group_spill*`, `group_rows*`, `stream_exec`, `vet`, and `gpu_slot`.

use crate::agg::exec::leaf::leaf_take;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::vec::CSiftBatchSel;
use crate::agg::exec::pipe::stream_step::{CSiftStreamBatch, CSiftStreamGroup, CSiftStreamRow};
use crate::agg::exec::scan::vet::CSiftAggVet;
use crate::r3_apv_ffi::group_ffi::{
    sift_rs_group_append_key_str, sift_rs_group_merge_acc, sift_rs_group_update_set,
};

use crate::agg::exec::leaf::grp_compact::{group_compact_flush_rs, group_sets_unfold_rs};
use crate::agg::exec::leaf::rows_th::sift_agg1_tarena_resize_safe;
use crate::agg::exec::leaf::{
    LOP_AGG_GEN_OP, LOP_BUFFILE_READ_REC, LOP_DATUM_SIZE, LOP_GENKEYS_OP, LOP_GPU_OP,
    LOP_GROUP_HT_OVERFLOW, LOP_GROUP_LIFECYCLE, LOP_HBYTES_OP, LOP_MEM_OP, LOP_OWN_PUT_CB,
    LOP_PUT_DATUM_BYREF, LOP_RW_ALLOC_ROWS, LOP_RW_FIFO_OP, LOP_RW_INIT_SLOT, LOP_RW_PREPARE_CB,
    LOP_RW_SORT_OP, LOP_STREAM_CB, LOP_TLHT_GSPILL_OP, LOP_TUPLESORT_END, LOP_TUPLESORT_PERFORM,
    LOP_TX_RESET, LOP_VET_OP, LQ_GPU_MODE, LQ_GPU_MY_PID, LQ_GPU_MY_PROCNO, LQ_GPU_NOW_US,
    LQ_GPU_PID_ALIVE, LQ_GPU_PID_GONE, LQ_GPU_SET_LATCH, LQ_GROUP_ACC_OP, LQ_INSTALL_OWN_CBS,
    LQ_SPEC_NVEC, LQ_SPILL_ARENA_LIMIT, LQ_TARENA_RESET, LQ_VET_IS_MVCC, LQ_VET_PREFETCH_DIST,
    SiftAggLeafArgs, leaf_op, leaf_q,
};

// ---- 3. `group_spill_abi` & `group_rows_abi` ----

pub(crate) unsafe fn sift_r3_sp_arena_limit() -> u64 {
    unsafe { leaf_q(LQ_SPILL_ARENA_LIMIT, ptr::null(), ptr::null(), 0) }
}

pub(crate) unsafe fn sift_r3_sp_hbytes_init_cur(
    hb: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = hb;
    unsafe { leaf_op(LOP_HBYTES_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_hbytes_free(hb: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 2;
    a.p[0] = hb;
    unsafe { leaf_op(LOP_HBYTES_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_hbytes_put(
    hb: *mut c_void,
    src: *const c_void,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 3;
    a.p[0] = hb;
    a.p[1] = src.cast_mut();
    a.u[1] = len as u64;
    unsafe { leaf_op(LOP_HBYTES_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_hbytes_put1(
    hb: *mut c_void,
    b: u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 4;
    a.p[0] = hb;
    a.u[1] = u64::from(b);
    unsafe { leaf_op(LOP_HBYTES_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_hbytes_room_zero(
    hb: *mut c_void,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 5;
    a.p[0] = hb;
    a.u[1] = len as u64;
    unsafe { leaf_op(LOP_HBYTES_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_append_key_str(
    g: *mut c_void,
    p: *const c_char,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_group_append_key_str(g.cast(), p, len, err) }
}

pub(crate) unsafe fn sift_r3_sp_genkeys_put(
    gk: *const c_void,
    k: c_int,
    code: i64,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 1;
    a.p[0] = gk.cast_mut();
    a.p[1] = out;
    a.i[0] = i64::from(k);
    a.i[1] = code;
    unsafe { leaf_op(LOP_GENKEYS_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_genkeys_get(
    gk: *mut c_void,
    k: c_int,
    at: *mut *const c_char,
    out_code: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 2;
    a.p[0] = gk;
    a.p[1] = at.cast();
    a.i[0] = i64::from(k);
    let st = unsafe { leaf_op(LOP_GENKEYS_OP, &mut a, err) };
    if st.is_ok() {
        unsafe { *out_code = a.i[1] };
    }
    st
}

pub(crate) unsafe fn sift_r3_sp_agg_gen_state_put(
    agen: *mut c_void,
    j: c_int,
    acc: *const c_void,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = agen;
    a.p[1] = acc.cast_mut();
    a.p[2] = out;
    a.i[0] = i64::from(j);
    unsafe { leaf_op(LOP_AGG_GEN_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_agg_gen_state_take(
    agen: *mut c_void,
    j: c_int,
    dst: *mut c_void,
    src: *const c_void,
    at: *const c_char,
    out_at: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::leaf_out_ptr(
            LOP_AGG_GEN_OP,
            &[agen, dst, src.cast_mut(), at.cast_mut().cast()],
            &[1],
            &[i64::from(j)],
            4,
            out_at.cast(),
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_sp_own_put_cb(
    put_fn: *mut c_void,
    arg: *mut c_void,
    hash: u64,
    buf: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = put_fn;
    a.p[1] = arg;
    a.p[2] = buf.cast_mut().cast();
    a.u[0] = hash;
    a.u[1] = u64::from(len);
    unsafe { leaf_op(LOP_OWN_PUT_CB, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_merge_acc(
    g: *mut c_void,
    call: *const c_void,
    dst: *mut c_void,
    src: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_group_merge_acc(g.cast(), call.cast(), dst.cast(), src.cast(), err) }
}

pub(crate) unsafe fn sift_r3_sp_tx_reset(g: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = g;
    unsafe { leaf_op(LOP_TX_RESET, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_tarena_reset(tx: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { leaf_q(LQ_TARENA_RESET, tx, ptr::null(), 0) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_sp_tarena_resize(
    tx: *mut c_void,
    p: *mut c_void,
    old_cap: usize,
    new_cap: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut out = ptr::null_mut();
    unsafe { sift_agg1_tarena_resize_safe(tx, p, old_cap, new_cap, &mut out, err) }
}

pub(crate) unsafe fn sift_r3_sp_agg_gen_restart(
    agen: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 2;
    a.p[0] = agen;
    unsafe { leaf_op(LOP_AGG_GEN_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_agg_gen_release(
    agen: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 3;
    a.p[0] = agen;
    unsafe { leaf_op(LOP_AGG_GEN_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_mem_begin(
    g: *mut c_void,
    spills: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = g;
    a.u[1] = u64::from(spills);
    unsafe { leaf_op(LOP_MEM_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_mem_check(
    mt: *mut c_void,
    exact: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 1;
    a.p[0] = mt;
    a.u[1] = u64::from(exact);
    unsafe { leaf_op(LOP_MEM_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_install_own_cbs(set: *mut c_void) {
    unsafe { leaf_q(LQ_INSTALL_OWN_CBS, set, ptr::null(), 0) };
}

pub(crate) unsafe fn sift_r3_sp_tlht_promote(
    g: *mut c_void,
    set: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = g;
    a.p[1] = set;
    unsafe { leaf_op(LOP_TLHT_GSPILL_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_gspill_ensure(
    g: *mut c_void,
    set: *mut c_void,
    io_budget: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 1;
    a.p[0] = g;
    a.p[1] = set;
    a.u[1] = io_budget;
    unsafe { leaf_op(LOP_TLHT_GSPILL_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_tlht_evict(
    set: *mut c_void,
    target: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 2;
    a.p[0] = set;
    a.u[1] = target;
    unsafe { leaf_op(LOP_TLHT_GSPILL_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_tlht_flush(set: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 3;
    a.p[0] = set;
    unsafe { leaf_op(LOP_TLHT_GSPILL_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_tlht_free(set: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 4;
    a.p[0] = set;
    unsafe { leaf_op(LOP_TLHT_GSPILL_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_ht_any_overflow(
    g: *const c_void,
    mask: u32,
    ht: *const c_void,
    out_any: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = g.cast_mut();
    a.p[1] = ht.cast_mut();
    a.u[0] = u64::from(mask);
    let st = unsafe { leaf_op(LOP_GROUP_HT_OVERFLOW, &mut a, err) };
    if st.is_ok() {
        unsafe { *out_any = a.u[1] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_sp_gspill_put_ht(
    spill: *mut c_void,
    ht: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 5;
    a.p[0] = spill;
    a.p[1] = ht.cast_mut();
    unsafe { leaf_op(LOP_TLHT_GSPILL_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_sp_gspill_iter_begin(
    spill: *mut c_void,
    budget: u64,
    out_it: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 6;
    a.p[0] = spill;
    a.u[1] = budget;
    a.u[2] = 1; // keep_spill = true
    let st = unsafe { leaf_op(LOP_TLHT_GSPILL_OP, &mut a, err) };
    if st.is_ok() {
        unsafe { *out_it = a.p[1] };
    }
    st
}

pub(crate) unsafe fn sift_r3_sp_gspill_iter_next(
    it: *mut c_void,
    out_ht: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 7;
    a.p[0] = it;
    let st = unsafe { leaf_op(LOP_TLHT_GSPILL_OP, &mut a, err) };
    if st.is_ok() {
        unsafe { *out_ht = a.p[1] };
    }
    st
}

pub(crate) unsafe fn sift_r3_sp_datum_size(
    d: usize,
    typlen: i16,
    out_sz: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = d as u64;
    a.u[1] = 0; // byval = false
    a.i[0] = i64::from(typlen);
    let st = unsafe { leaf_op(LOP_DATUM_SIZE, &mut a, err) };
    if st.is_ok() {
        unsafe { *out_sz = a.u[2] };
    }
    st
}

pub(crate) unsafe fn sift_r3_rw_gpu_mode() -> c_int {
    unsafe { leaf_q(LQ_GPU_MODE, ptr::null(), ptr::null(), 0) as c_int }
}

pub(crate) unsafe fn sift_r3_rw_spec_nvec(spec: *const c_void) -> c_int {
    unsafe { leaf_q(LQ_SPEC_NVEC, spec, ptr::null(), 0) as c_int }
}

pub(crate) unsafe fn sift_r3_rw_acc_op(call: *const c_void) -> c_int {
    unsafe { leaf_q(LQ_GROUP_ACC_OP, call, ptr::null(), 0) as c_int }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_rw_alloc_rows(
    g: *mut c_void,
    size: usize,
    nslots: i32,
    nkeys: i32,
    nvec: i32,
    slot_sz: usize,
    input_sz: usize,
    _vec_bytes: usize,
    out_rs: *mut *mut c_void,
    out_cx: *mut *mut c_void,
    out_slot: *mut *mut c_void,
    out_input: *mut *mut c_void,
    out_keyvec: *mut *mut c_void,
    out_argvec: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = g;
    a.u[0] = size as u64;
    a.u[1] = slot_sz as u64;
    a.u[2] = input_sz as u64;
    a.i[0] = i64::from(nslots);
    a.i[1] = i64::from(nkeys);
    a.i[2] = i64::from(nvec);
    let st = unsafe { leaf_op(LOP_RW_ALLOC_ROWS, &mut a, err) };
    if st.is_ok() {
        unsafe {
            *out_rs = a.p[1];
            *out_cx = a.p[2];
            *out_slot = a.p[3];
            *out_input = a.p[4];
            *out_keyvec = a.p[5];
            *out_argvec = a.p[6];
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_rw_init_slot(
    cx: *mut c_void,
    vec_bytes: usize,
    hb: *mut c_void,
    out_data: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = cx;
    a.p[1] = hb;
    a.u[0] = vec_bytes as u64;
    let st = unsafe { leaf_op(LOP_RW_INIT_SLOT, &mut a, err) };
    if st.is_ok() {
        unsafe { *out_data = a.p[2].cast() };
    }
    st
}

pub(crate) unsafe fn sift_r3_rw_hbytes_init(
    cx: *mut c_void,
    hb: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 1;
    a.p[0] = hb;
    a.p[1] = cx;
    unsafe { leaf_op(LOP_HBYTES_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_rw_hbytes_align(hb: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 6;
    a.p[0] = hb;
    unsafe { leaf_op(LOP_HBYTES_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_rw_put_datum_byref(
    hb: *mut c_void,
    d: usize,
    typlen: i16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = hb;
    a.u[0] = d as u64;
    a.i[0] = i64::from(typlen);
    unsafe { leaf_op(LOP_PUT_DATUM_BYREF, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_rw_buffile_read_rec(
    file: *mut c_void,
    hb: *mut c_void,
    out_got: *mut bool,
    out_len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = file;
    a.p[1] = hb;
    let st = unsafe { leaf_op(LOP_BUFFILE_READ_REC, &mut a, err) };
    if st.is_ok() {
        unsafe {
            *out_got = a.u[0] != 0;
            *out_len = a.u[1] as u32;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_rw_row_prepare(
    fn_ptr: *mut c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = fn_ptr;
    a.p[1] = arg;
    unsafe { leaf_op(LOP_RW_PREPARE_CB, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_rw_sets_unfold(g: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { group_sets_unfold_rs(g.cast(), err) }
}

pub(crate) unsafe fn sift_r3_rw_compact_flush(
    g: *mut c_void,
    set: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { group_compact_flush_rs(g.cast(), set.cast(), false, err) }
}

pub(crate) unsafe fn sift_r3_rw_update_set(
    g: *mut c_void,
    set_idx: c_int,
    n: u16,
    keyvec: *const *mut c_void,
    argvec: *const *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: builds full active mask for `n` rows and calls `sift_rs_group_update_set` directly.
    unsafe {
        let mut bs: CSiftBatchSel = core::mem::zeroed();
        for w in 0..(n as usize / 64) {
            bs.mask[w] = u64::MAX;
        }
        if (n & 63) != 0 {
            bs.mask[n as usize / 64] = (1u64 << (n & 63)) - 1;
        }
        bs.n_raw = n;
        bs.n_active = n;
        bs.all_active = true;
        bs.has_sel = false;
        sift_rs_group_update_set(g.cast(), set_idx, &bs, keyvec.cast(), argvec.cast(), err)
    }
}

pub(crate) unsafe fn sift_r3_rw_sort_begin(
    cx: *mut c_void,
    work_kb: c_int,
    out_sort: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = cx;
    a.i[0] = i64::from(work_kb);
    let st = unsafe { leaf_op(LOP_RW_SORT_OP, &mut a, err) };
    if st.is_ok() {
        unsafe { *out_sort = a.p[1] };
    }
    st
}

pub(crate) unsafe fn sift_r3_rw_sort_put_bytea(
    sort: *mut c_void,
    buf: *mut u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 1;
    a.p[0] = sort;
    a.p[1] = buf.cast();
    a.u[1] = u64::from(len);
    unsafe { leaf_op(LOP_RW_SORT_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_rw_sort_perform(
    sort: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = sort;
    unsafe { leaf_op(LOP_TUPLESORT_PERFORM, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_rw_sort_get_bytea(
    sort: *mut c_void,
    out_ptr: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 2;
    a.p[0] = sort;
    let st = unsafe { leaf_op(LOP_RW_SORT_OP, &mut a, err) };
    if st.is_ok() {
        unsafe { *out_ptr = a.p[1].cast() };
    }
    st
}

pub(crate) unsafe fn sift_r3_rw_sort_end(sort: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = sort;
    unsafe { leaf_op(LOP_TUPLESORT_END, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_rw_group_finish(g: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = g;
    unsafe { leaf_op(LOP_GROUP_LIFECYCLE, &mut a, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_rw_hold_groups(
    g: *mut c_void,
    cx: *mut c_void,
    held: *mut c_void,
    out_slot: *mut *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = g;
    a.p[1] = cx;
    a.p[2] = held;
    a.p[3] = values.cast();
    a.p[4] = isnull.cast();
    // SAFETY: the out-pointers are valid and are written only on success.
    unsafe {
        leaf_take(LOP_RW_FIFO_OP, a, err, |a| {
            *out_slot = a.p[5];
        })
    }
}

pub(crate) unsafe fn sift_r3_rw_held_next(
    held: *mut c_void,
    held_slot: *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
    out_got: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::leaf_out_bool(
            LOP_RW_FIFO_OP,
            &[held, held_slot, values.cast(), isnull.cast()],
            &[1],
            &[],
            1,
            out_got,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_rw_free_resources(
    held_slot: *mut c_void,
    held: *mut c_void,
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 2;
    a.p[0] = held_slot;
    a.p[1] = held;
    a.p[2] = cx;
    unsafe { leaf_op(LOP_RW_FIFO_OP, &mut a, err) }
}

// ---- 4. `stream_exec`, `vet`, `gpu_slot` ----

pub(crate) unsafe fn sift_r3_stream_call_next(
    next_fn: unsafe extern "C" fn(*mut c_void, *mut CSiftStreamBatch) -> bool,
    src: *mut c_void,
    out: *mut CSiftStreamBatch,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::leaf_out_bool(
            LOP_STREAM_CB,
            &[next_fn as *const () as *mut c_void, src, out.cast()],
            &[0],
            &[],
            1,
            got_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_stream_call_emit_group(
    emit_fn: unsafe extern "C" fn(*mut c_void, *const CSiftStreamGroup),
    arg: *mut c_void,
    g: *const CSiftStreamGroup,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 1;
    a.p[0] = emit_fn as *const () as *mut c_void;
    a.p[1] = arg;
    a.p[2] = g.cast_mut().cast();
    unsafe { leaf_op(LOP_STREAM_CB, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_stream_call_emit_row(
    emit_fn: unsafe extern "C" fn(*mut c_void, *const CSiftStreamRow),
    arg: *mut c_void,
    r: *const CSiftStreamRow,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 2;
    a.p[0] = emit_fn as *const () as *mut c_void;
    a.p[1] = arg;
    a.p[2] = r.cast_mut().cast();
    unsafe { leaf_op(LOP_STREAM_CB, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_vet_is_mvcc(snap: *mut c_void) -> bool {
    unsafe { leaf_q(LQ_VET_IS_MVCC, snap, ptr::null(), 0) != 0 }
}

pub(crate) unsafe fn sift_r3_vet_vm_all_visible(
    v: *mut CSiftAggVet,
    blk: u32,
    vis_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = v.cast();
    a.u[1] = u64::from(blk);
    let st = unsafe { leaf_op(LOP_VET_OP, &mut a, err) };
    if st.is_ok() {
        unsafe { *vis_out = a.u[2] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_vet_vm_trusted(
    fn_ptr: unsafe extern "C" fn(*mut c_void) -> bool,
    arg: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 1;
    a.p[0] = fn_ptr as *const () as *mut c_void;
    a.p[1] = arg;
    let st = unsafe { leaf_op(LOP_VET_OP, &mut a, err) };
    if st.is_ok() {
        unsafe { *ok_out = a.u[1] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_vet_prefetch_dist(heap: *mut c_void, max_dist: i32) -> i32 {
    unsafe { leaf_q(LQ_VET_PREFETCH_DIST, heap, ptr::null(), i64::from(max_dist)) as i32 }
}

pub(crate) unsafe fn sift_r3_vet_prefetch_block(
    heap: *mut c_void,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 2;
    a.p[0] = heap;
    a.u[1] = u64::from(blk);
    unsafe { leaf_op(LOP_VET_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_vet_fetch_blkoff(
    v: *mut CSiftAggVet,
    blk: u32,
    off: u16,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 3;
    a.p[0] = v.cast();
    a.u[1] = u64::from(blk);
    a.u[2] = u64::from(off);
    // SAFETY: the out-pointers are valid and are written only on success.
    unsafe {
        leaf_take(LOP_VET_OP, a, err, |a| {
            *found_out = a.u[3] != 0;
        })
    }
}

pub(crate) unsafe fn sift_r3_vet_fetch_ctid(
    v: *mut CSiftAggVet,
    addr: u64,
    found_out: *mut bool,
    ctid_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 4;
    a.p[0] = v.cast();
    a.u[1] = addr;
    let st = unsafe { leaf_op(LOP_VET_OP, &mut a, err) };
    if st.is_ok() {
        unsafe {
            *found_out = a.u[2] != 0;
            *ctid_out = a.u[3];
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_gpu_pid_alive(pid: i32) -> bool {
    unsafe { leaf_q(LQ_GPU_PID_ALIVE, ptr::null(), ptr::null(), i64::from(pid)) != 0 }
}

pub(crate) unsafe fn sift_r3_gpu_pid_gone(pid: i32) -> bool {
    unsafe { leaf_q(LQ_GPU_PID_GONE, ptr::null(), ptr::null(), i64::from(pid)) != 0 }
}

pub(crate) unsafe fn sift_r3_gpu_now_us() -> u64 {
    unsafe { leaf_q(LQ_GPU_NOW_US, ptr::null(), ptr::null(), 0) }
}

pub(crate) unsafe fn sift_r3_gpu_my_proc(pid_out: *mut i32, procno_out: *mut i32) {
    unsafe {
        *pid_out = leaf_q(LQ_GPU_MY_PID, ptr::null(), ptr::null(), 0) as i32;
        *procno_out = leaf_q(LQ_GPU_MY_PROCNO, ptr::null(), ptr::null(), 0) as i32;
    }
}

pub(crate) unsafe fn sift_r3_gpu_set_latch(procno: i32) {
    unsafe {
        leaf_q(
            LQ_GPU_SET_LATCH,
            ptr::null(),
            ptr::null(),
            i64::from(procno),
        )
    };
}

pub(crate) unsafe fn sift_r3_gpu_wait_slice(
    ms: i32,
    reset_before: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 0;
    a.i[0] = i64::from(ms);
    a.u[1] = u64::from(reset_before);
    unsafe { leaf_op(LOP_GPU_OP, &mut a, err) }
}

pub(crate) unsafe fn sift_r3_gpu_call_sink(
    sink: unsafe extern "C" fn(u32, *const c_void, u32, u64, *mut c_void),
    part: u32,
    data: *const c_void,
    nrec: u32,
    rec_idx: u64,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 1;
    a.p[0] = sink as *const () as *mut c_void;
    a.p[1] = data.cast_mut();
    a.p[2] = arg;
    a.u[1] = u64::from(part);
    a.u[2] = u64::from(nrec);
    a.u[3] = rec_idx;
    unsafe { leaf_op(LOP_GPU_OP, &mut a, err) }
}
