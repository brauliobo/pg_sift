//! Unified PG leaf wrappers and direct Rust calls for `topn_rows`, `two_hash`,
//! `two_hash_spill`, `group_spill*`, `group_rows*`, `stream_exec`, `vet`, `gpu_slot`,
//! `group_ext`, and `spill_set`.

use core::ffi::c_void;
use core::ptr;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};

use crate::abi::spec::CSiftAggSpec;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::two::hash::{CTwoHash, HashRow};

use crate::leaf::{
    LOP_EXEC_PROC_NODE, LOP_ROWS_BSORT, LOP_ROWS_DATUM, LOP_ROWS_INIT, LOP_TH_EQ,
    LOP_TH_EVAL_SPINE, LOP_TH_INIT, LOP_TH_PROBE_EVAL, LOP_TH_PUT_CELL, LOP_TH_RESTORE_ROW,
    LOP_TH_SAVE_ROW, LOP_TH_SPILL_ROW, LQ_BSORT_END, LQ_DROP_SLOT, LQ_F4_DATUM_WIDE,
    LQ_INT_KEY_DATUM, LQ_ROWS_TEXT_WORST, LQ_STORE_MIN_TUP, LQ_TH_CLOSE_PG, LQ_TH_FINISH_EVAL,
    LQ_TH_PLAN_ROWS, LQ_TH_SPILL_DROP, LQ_TH_STORE_SLOT, SiftAggLeafArgs, leaf_op, leaf_q,
};

// ---- 0. `agg1_exec_ffi` helpers (`group_ext`, `spill_set`) ----

pub(crate) unsafe fn buffile_read_maybe_eof(
    f: *mut HostBufFile,
    dst: *mut u8,
    len: usize,
    eof_ok: bool,
    nread_out: *mut usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_out(
            || {
                super::direct::BufFileReadMaybeEOF(
                    f.cast::<c_void>(),
                    dst.cast::<c_void>(),
                    len,
                    eof_ok,
                ) as u64
            },
            |nread| *nread_out = nread as usize,
        )
    }
}

// ---- 1. `topn_rows` ----

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_rows_init_pg(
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
        crate::leaf::leaf_call(
            LOP_ROWS_INIT,
            &[cx.cast(), spec.cast_mut().cast(), base_typid_out.cast()],
            &[u64::from(bounded), u64::from(by_code)],
            &[],
            err,
        )
    } {
        Ok(a) => {
            unsafe {
                let [_, _, text_count, simd_first, descending, ..] = a.u;
                *text_items_out = text_count as u32;
                *simd_key0_out = simd_first != 0;
                *desc_out = descending != 0;
                let [
                    _,
                    _,
                    _,
                    tuple_desc,
                    sort_state,
                    input_slot,
                    output_slot,
                    temp_context,
                    ..,
                ] = a.p;
                *desc_tup_out = tuple_desc;
                *sort_out = sort_state;
                *in_out = input_slot;
                *out_slot_out = output_slot;
                *tmp_out = temp_context.cast();
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub unsafe fn sift_r3_rows_sort_put(
    sort: *mut c_void,
    in_slot: *mut c_void,
    n: i32,
    values: *const u64,
    isnull: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::leaf::leaf_sort_put(LOP_ROWS_BSORT, 0, sort, in_slot, n, values, isnull, err) }
}

pub unsafe fn sift_r3_rows_sort_finish(sort: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { super::leaf_void(LOP_ROWS_BSORT, &[sort], &[1], &[], err) }
}

pub unsafe fn sift_r3_rows_sort_next(
    sort: *mut c_void,
    out_slot: *mut c_void,
    n: i32,
    values: *mut u64,
    isnull: *mut bool,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::leaf::leaf_output(
            LOP_ROWS_BSORT,
            &[sort, out_slot, values.cast(), isnull.cast()],
            &[2],
            &[i64::from(n)],
            got_out,
            err,
            |args| {
                let [_, value, ..] = args.u;
                value != 0
            },
        )
    }
}

pub unsafe fn sift_r3_rows_sort_skip(
    sort: *mut c_void,
    n: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::leaf_void(LOP_ROWS_BSORT, &[sort], &[3], &[n], err) }
}

pub unsafe fn sift_r3_rows_sort_end(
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

pub unsafe fn sift_r3_rows_text_datum(
    p: *const u8,
    len: u32,
    sbuf: *mut u8,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(
        &[p.cast_mut().cast(), sbuf.cast()],
        &[0, u64::from(len)],
        &[],
    );
    let st = unsafe { leaf_op(LOP_ROWS_DATUM, &mut a, err) };
    if st.is_ok() {
        unsafe {
            let [_, _, text_datum, ..] = a.u;
            *out = text_datum
        };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_rows_key_datum(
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
        crate::leaf::leaf_call(
            LOP_ROWS_DATUM,
            &[spec.cast_mut().cast(), v.cast_mut().cast(), sbuf.cast()],
            &[1, u64::from(base_typid), u64::from(row)],
            &[i64::from(k)],
            err,
        )
        .map(|a| {
            let [_, _, _, datum, null_flag, ..] = a.u;
            *val_out = datum;
            *isnull_out = null_flag != 0;
        })
        .err()
        .unwrap_or(SiftStatus::Ok)
    }
}

pub unsafe fn sift_r3_rows_int_key_datum(typid: u32, val: i64) -> u64 {
    unsafe {
        leaf_q(
            LQ_INT_KEY_DATUM,
            typid as usize as *const c_void,
            ptr::null(),
            val,
        )
    }
}

pub unsafe fn sift_r3_rows_datum_f4_wide(d: u64) -> f64 {
    f64::from_bits(unsafe { leaf_q(LQ_F4_DATUM_WIDE, ptr::null(), ptr::null(), d as i64) })
}

pub unsafe fn sift_r3_rows_text_worst_bytes(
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
    pub fn sift_r3_rows_cand_compare_fn()
    -> unsafe extern "C" fn(*mut c_void, i32, u64, bool, *mut c_void) -> i32;
}

pub unsafe fn sift_r3_rows_datum_value_fn()
-> unsafe extern "C" fn(*mut c_void, i32, *mut bool) -> u64 {
    crate::topn::rows::sift_rs_rows_datum_value_cb
}

// ---- 2. `two_hash` & `two_hash_spill` ----

pub unsafe fn sift_r3_th_init_pg(
    dim: *mut c_void,
    ps: *mut c_void,
    econtext: *mut c_void,
    cx: *mut HostMemCtx,
    h: *mut CTwoHash,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LOP_TH_INIT,
            &[dim, ps, econtext, cx.cast(), h.cast()],
            &[],
            &[],
            err,
        )
    }
}

pub unsafe fn sift_r3_th_exec_proc_node(
    ps: *mut c_void,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[ps], &[], &[]);
    let st = unsafe { leaf_op(LOP_EXEC_PROC_NODE, &mut a, err) };
    if st.is_ok() {
        unsafe {
            let [_, tuple_slot, ..] = a.p;
            *slot_out = tuple_slot
        };
    }
    st
}

pub unsafe fn sift_r3_th_plan_rows(ps: *const c_void) -> f64 {
    f64::from_bits(unsafe { leaf_q(LQ_TH_PLAN_ROWS, ps, ptr::null(), 0) })
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_th_eval_spine_row(
    h: *mut CTwoHash,
    slot: *mut c_void,
    hash_out: *mut u64,
    tup_out: *mut *mut c_void,
    tlen_out: *mut u32,
    bytes_out: *mut usize,
    keep_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[h.cast(), slot], &[], &[]);
    let st = unsafe { leaf_op(LOP_TH_EVAL_SPINE, &mut a, err) };
    if st.is_ok() {
        unsafe {
            let [row_hash, tuple_len, byte_count, keep_row, ..] = a.u;
            *hash_out = row_hash;
            let [_, _, tuple, ..] = a.p;
            *tup_out = tuple;
            *tlen_out = tuple_len as u32;
            *bytes_out = byte_count as usize;
            *keep_out = keep_row != 0;
        }
    }
    st
}

pub unsafe fn sift_r3_th_save_row_in_rows_cx(
    h: *mut CTwoHash,
    tmp_tup: *mut c_void,
    tlen: u32,
    dst_row: *mut HashRow,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LOP_TH_SAVE_ROW,
            &[h.cast(), tmp_tup, dst_row.cast()],
            &[u64::from(tlen)],
            &[],
            err,
        )
    }
}

pub unsafe fn sift_r3_th_finish_eval(h: *mut CTwoHash) {
    unsafe { leaf_q(LQ_TH_FINISH_EVAL, h.cast(), ptr::null(), 0) };
}

pub(crate) unsafe fn spine_rows_equal(
    hash: &CTwoHash,
    left: &HashRow,
    right: &HashRow,
) -> Result<bool, sift_host::SiftError> {
    let args = SiftAggLeafArgs::new(
        &[
            ptr::from_ref(hash).cast_mut().cast(),
            ptr::from_ref(left).cast_mut().cast(),
            ptr::from_ref(right).cast_mut().cast(),
        ],
        &[0],
        &[],
    );
    // SAFETY: The equality operation reads both rows using the hash's comparison state.
    let [_, equal, ..] = unsafe { args.dispatch(LOP_TH_EQ)? }.u;
    Ok(equal != 0)
}

pub unsafe fn sift_r3_th_row_equals_probe(
    h: *const CTwoHash,
    r: *const HashRow,
    eq_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[h.cast_mut().cast(), r.cast_mut().cast()], &[1], &[]);
    let st = unsafe { leaf_op(LOP_TH_EQ, &mut a, err) };
    if st.is_ok() {
        unsafe {
            let [_, equal, ..] = a.u;
            *eq_out = equal != 0
        };
    }
    st
}

pub unsafe fn sift_r3_th_eval_match(
    h: *mut CTwoHash,
    tup: *mut c_void,
    match_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[h.cast(), tup], &[2], &[]);
    let st = unsafe { leaf_op(LOP_TH_EQ, &mut a, err) };
    if st.is_ok() {
        unsafe {
            let [_, matched, ..] = a.u;
            *match_out = matched != 0
        };
    }
    st
}

pub unsafe fn sift_r3_th_store_slot(h: *mut CTwoHash, tup: *mut c_void) -> *mut c_void {
    unsafe { leaf_q(LQ_TH_STORE_SLOT, h.cast(), tup, 0) as usize as *mut c_void }
}

pub unsafe fn sift_r3_th_probe_eval(
    h: *mut CTwoHash,
    cell: *mut c_void,
    can_match_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[h.cast(), cell], &[], &[]);
    let st = unsafe { leaf_op(LOP_TH_PROBE_EVAL, &mut a, err) };
    if st.is_ok() {
        unsafe {
            let [can_match, ..] = a.u;
            *can_match_out = can_match != 0
        };
    }
    st
}

pub unsafe fn sift_r3_th_spill_row(
    h: *mut CTwoHash,
    r: *const HashRow,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LOP_TH_SPILL_ROW,
            &[h.cast(), r.cast_mut().cast()],
            &[],
            &[],
            err,
        )
    }
}

pub unsafe fn sift_r3_th_spill_create(
    cx: *mut HostMemCtx,
    nparts: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || crate::abi::handles::sift_spill_create(cx.cast(), nparts).cast(),
            |result_out| *out = result_out,
        )
    }
}

pub unsafe fn sift_r3_th_put_cell_pg(
    h: *mut CTwoHash,
    cell: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::leaf_void(LOP_TH_PUT_CELL, &[h.cast(), cell], &[], &[], err) }
}

pub unsafe fn sift_r3_th_close_pg(h: *mut CTwoHash) {
    unsafe { leaf_q(LQ_TH_CLOSE_PG, h.cast(), ptr::null(), 0) };
}

pub unsafe fn sift_r3_th_spill_rewind(sp: *mut c_void, p: u32, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: The two-level hash owns this partitioned spill set.
    unsafe {
        crate::common::status(
            (*sp.cast::<crate::abi::handles::CSiftSpillSet>()).rewind(p),
            err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_th_spill_get(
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
        super::direct::pg_out(
            err,
            || {
                let mut hash = 0;
                let mut len = 0;
                let got = crate::abi::handles::sift_spill_get_in(
                    sp.cast(),
                    p,
                    &mut hash,
                    buf_io,
                    cap_io,
                    &mut len,
                );
                (hash, len, got)
            },
            |(hash, len, got)| {
                *hash_out = hash;
                *len_out = len;
                *got_out = got;
            },
        )
    }
}

pub unsafe fn sift_r3_th_spill_put_raw(
    sp: *mut c_void,
    p: u32,
    hash: u64,
    data: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            super::direct::sift_spill_put(sp, p, hash, data.cast_mut().cast::<c_void>(), len);
        })
    }
}

pub unsafe fn sift_r3_th_spill_drop(sp: *mut c_void, p: u32) {
    unsafe { leaf_q(LQ_TH_SPILL_DROP, sp, ptr::null(), i64::from(p)) };
}

pub unsafe fn sift_r3_th_spill_level_part(hash: u64, level: u32, nparts: u32) -> u32 {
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

pub unsafe fn sift_r3_th_restore_spilled_row(
    h: *mut CTwoHash,
    hash: u64,
    dst_row: *mut HashRow,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LOP_TH_RESTORE_ROW,
            &[h.cast(), dst_row.cast()],
            &[hash],
            &[],
            err,
        )
    }
}

pub unsafe fn sift_r3_th_store_min_tup(buf: *const u8, slot: *mut c_void) {
    unsafe { leaf_q(LQ_STORE_MIN_TUP, buf.cast(), slot, 0) };
}

pub unsafe fn sift_r3_th_call_emit(
    emit: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void),
    arg: *mut c_void,
    cell_slot: *mut c_void,
    spine_slot: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            emit(arg, cell_slot, spine_slot);
        })
    }
}
