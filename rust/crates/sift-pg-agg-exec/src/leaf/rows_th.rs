use crate::abi::spec::CSiftAggSpec;
use crate::leaf::LeafOp;
use crate::leaf::{
    SiftAggLeafArgs, bsort_end, f4_datum_wide, int_key_datum, leaf_op, release_slot, store_min_tup,
    th_close_pg, th_finish_eval, th_plan_rows, th_spill_drop, th_store_slot,
};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::two::hash::{CTwoHash, HashRow};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostBufFile, HostMemCtx, HostSlot, SiftErrBuf, SiftStatus};
pub(crate) unsafe fn buffile_read_maybe_eof(
    f: *mut HostBufFile,
    dst: *mut u8,
    len: usize,
    eof_ok: bool,
    nread_out: &mut usize,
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
#[derive(Debug)]
pub struct SiftR3RowsInitPgArgs<'a0, 'a1> {
    pub cx: *mut HostMemCtx,
    pub spec: *const CSiftAggSpec,
    pub base_typid_out: *mut u32,
    pub text_items_out: *mut u32,
    pub simd_key0_out: *mut bool,
    pub desc_out: *mut bool,
    pub bounded: bool,
    pub by_code: bool,
    pub desc_tup_out: &'a0 mut *mut c_void,
    pub sort_out: *mut *mut c_void,
    pub in_out: *mut *mut c_void,
    pub out_slot_out: *mut *mut c_void,
    pub tmp_out: *mut *mut HostMemCtx,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_r3_rows_init_pg(
    SiftR3RowsInitPgArgs {
        cx,
        spec,
        base_typid_out,
        text_items_out,
        simd_key0_out,
        desc_out,
        bounded,
        by_code,
        desc_tup_out,
        sort_out,
        in_out,
        out_slot_out,
        tmp_out,
        err,
    }: SiftR3RowsInitPgArgs<'_, '_>,
) -> SiftStatus {
    match unsafe {
        crate::leaf::leaf_call(
            LeafOp::RowsInit as u32,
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::leaf::leaf_sort_put(crate::leaf::LeafSortPutArgs {
            op: LeafOp::RowsBsort as u32,
            sub_op: 0,
            sort,
            in_slot,
            n,
            values,
            isnull,
            err,
        })
    }
}
pub unsafe fn sift_r3_rows_sort_finish(sort: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { super::leaf_void(LeafOp::RowsBsort as u32, &[sort], &[1], &[], err) }
}
pub unsafe fn sift_r3_rows_sort_next(
    sort: *mut c_void,
    out_slot: *mut HostSlot,
    n: i32,
    values: *mut u64,
    isnull: *mut bool,
    got_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::leaf::leaf_output(
            LeafOp::RowsBsort as u32,
            &[sort, out_slot.cast(), values.cast(), isnull.cast()],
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::leaf_void(LeafOp::RowsBsort as u32, &[sort], &[3], &[n], err) }
}
pub unsafe fn sift_r3_rows_sort_end(
    sort: *mut c_void,
    in_slot: *mut c_void,
    out_slot: *mut HostSlot,
) {
    unsafe {
        bsort_end(sort);
        release_slot(in_slot);
        release_slot(out_slot.cast());
    }
}
pub unsafe fn sift_r3_rows_text_datum(
    p: *const u8,
    len: u32,
    sbuf: *mut u8,
    out: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(
        &[p.cast_mut().cast(), sbuf.cast()],
        &[0, u64::from(len)],
        &[],
    );
    let st = unsafe { leaf_op(LeafOp::RowsDatum as u32, &mut a, err) };
    if st.is_ok() {
        {
            let [_, _, text_datum, ..] = a.u;
            *out = text_datum
        };
    }
    st
}
#[derive(Debug)]
pub struct SiftR3RowsKeyDatumArgs<'a0, 'a1, 'a2> {
    pub spec: *const CSiftAggSpec,
    pub base_typid: u32,
    pub k: i32,
    pub v: *const CSiftVec,
    pub row: u16,
    pub sbuf: *mut u8,
    pub val_out: &'a0 mut u64,
    pub isnull_out: &'a1 mut bool,
    pub err: &'a2 mut SiftErrBuf,
}
pub unsafe fn sift_r3_rows_key_datum(
    SiftR3RowsKeyDatumArgs {
        spec,
        base_typid,
        k,
        v,
        row,
        sbuf,
        val_out,
        isnull_out,
        err,
    }: SiftR3RowsKeyDatumArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        crate::leaf::leaf_call(
            LeafOp::RowsDatum as u32,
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
    unsafe { int_key_datum(typid as usize as *const c_void, val) }
}
pub unsafe fn sift_r3_rows_datum_f4_wide(d: u64) -> f64 {
    f64::from_bits(unsafe { f4_datum_wide(d as i64) })
}
pub(crate) use super::direct_q::sift_leaf_text as sift_r3_rows_text_worst_bytes;
unsafe extern "C" {
    pub fn sift_r3_rows_cand_compare_fn()
    -> unsafe extern "C" fn(*mut c_void, i32, u64, bool, *mut c_void) -> i32;
}
pub fn sift_r3_rows_datum_value_fn() -> unsafe extern "C" fn(*mut c_void, i32, *mut bool) -> u64 {
    crate::topn::rows::sift_rs_rows_datum_value_cb
}
pub unsafe fn sift_r3_th_init_pg(
    dim: *mut c_void,
    ps: *mut c_void,
    econtext: *mut sift_abi::PgExprContext,
    cx: *mut HostMemCtx,
    h: *mut CTwoHash,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LeafOp::ThInit as u32,
            &[dim, ps, econtext.cast(), cx.cast(), h.cast()],
            &[],
            &[],
            err,
        )
    }
}
pub unsafe fn sift_r3_th_exec_proc_node(
    ps: *mut c_void,
    slot_out: &mut *mut HostSlot,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[ps], &[], &[]);
    let st = unsafe { leaf_op(LeafOp::ExecProcNode as u32, &mut a, err) };
    if st.is_ok() {
        {
            let [_, tuple_slot, ..] = a.p;
            *slot_out = tuple_slot.cast()
        };
    }
    st
}
pub unsafe fn sift_r3_th_plan_rows(ps: *const c_void) -> f64 {
    f64::from_bits(unsafe { th_plan_rows(ps) })
}
#[derive(Debug)]
pub struct SiftR3ThEvalSpineRowArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub h: *mut CTwoHash,
    pub slot: *mut HostSlot,
    pub hash_out: &'a0 mut u64,
    pub tup_out: &'a1 mut *mut c_void,
    pub tlen_out: &'a2 mut u32,
    pub bytes_out: &'a3 mut usize,
    pub keep_out: &'a4 mut bool,
    pub err: &'a5 mut SiftErrBuf,
}
pub unsafe fn sift_r3_th_eval_spine_row(
    SiftR3ThEvalSpineRowArgs {
        h,
        slot,
        hash_out,
        tup_out,
        tlen_out,
        bytes_out,
        keep_out,
        err,
    }: SiftR3ThEvalSpineRowArgs<'_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[h.cast(), slot.cast()], &[], &[]);
    let st = unsafe { leaf_op(LeafOp::ThEvalSpine as u32, &mut a, err) };
    if st.is_ok() {
        let [row_hash, tuple_len, byte_count, keep_row, ..] = a.u;
        *hash_out = row_hash;
        let [_, _, tuple, ..] = a.p;
        *tup_out = tuple;
        *tlen_out = tuple_len as u32;
        *bytes_out = byte_count as usize;
        *keep_out = keep_row != 0;
    }
    st
}
pub unsafe fn sift_r3_th_save_row_in_rows_cx(
    h: *mut CTwoHash,
    tmp_tup: *mut c_void,
    tlen: u32,
    dst_row: *mut HashRow,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LeafOp::ThSaveRow as u32,
            &[h.cast(), tmp_tup, dst_row.cast()],
            &[u64::from(tlen)],
            &[],
            err,
        )
    }
}
pub unsafe fn sift_r3_th_finish_eval(h: *mut CTwoHash) {
    unsafe { th_finish_eval(h.cast()) };
}
pub(crate) fn spine_rows_equal(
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
    let [_, equal, ..] = unsafe { args.dispatch(LeafOp::ThEq as u32)? }.u;
    Ok(equal != 0)
}
pub unsafe fn sift_r3_th_row_equals_probe(
    h: *const CTwoHash,
    r: *const HashRow,
    eq_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[h.cast_mut().cast(), r.cast_mut().cast()], &[1], &[]);
    let st = unsafe { leaf_op(LeafOp::ThEq as u32, &mut a, err) };
    if st.is_ok() {
        {
            let [_, equal, ..] = a.u;
            *eq_out = equal != 0
        };
    }
    st
}
pub unsafe fn sift_r3_th_eval_match(
    h: *mut CTwoHash,
    tup: *mut c_void,
    match_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[h.cast(), tup], &[2], &[]);
    let st = unsafe { leaf_op(LeafOp::ThEq as u32, &mut a, err) };
    if st.is_ok() {
        {
            let [_, matched, ..] = a.u;
            *match_out = matched != 0
        };
    }
    st
}
pub unsafe fn sift_r3_th_store_slot(h: *mut CTwoHash, tup: *mut c_void) -> *mut c_void {
    unsafe { th_store_slot(h.cast(), tup) as usize as *mut c_void }
}
pub unsafe fn sift_r3_th_probe_eval(
    h: *mut CTwoHash,
    cell: *mut c_void,
    can_match_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[h.cast(), cell], &[], &[]);
    let st = unsafe { leaf_op(LeafOp::ThProbeEval as u32, &mut a, err) };
    if st.is_ok() {
        {
            let [can_match, ..] = a.u;
            *can_match_out = can_match != 0
        };
    }
    st
}
pub unsafe fn sift_r3_th_spill_row(
    h: *mut CTwoHash,
    r: *const HashRow,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LeafOp::ThSpillRow as u32,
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
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || crate::abi::handles::sift_spill_create(cx, nparts).cast(),
            |result_out| *out = result_out,
        )
    }
}
pub unsafe fn sift_r3_th_put_cell_pg(
    h: *mut CTwoHash,
    cell: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::leaf_void(LeafOp::ThPutCell as u32, &[h.cast(), cell], &[], &[], err) }
}
pub unsafe fn sift_r3_th_close_pg(h: *mut CTwoHash) {
    unsafe { th_close_pg(h.cast()) };
}
pub unsafe fn sift_r3_th_spill_rewind(sp: *mut c_void, p: u32, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::common::status(
            (*sp.cast::<crate::abi::handles::CSiftSpillSet>()).rewind(p),
            err,
        )
    }
}
#[derive(Debug)]
pub struct SiftR3ThSpillGetArgs<'a0, 'a1, 'a2, 'a3> {
    pub sp: *mut c_void,
    pub p: u32,
    pub hash_out: &'a0 mut u64,
    pub buf_io: *mut *mut u8,
    pub cap_io: *mut u32,
    pub len_out: &'a1 mut u32,
    pub got_out: &'a2 mut bool,
    pub err: &'a3 mut SiftErrBuf,
}
pub unsafe fn sift_r3_th_spill_get(
    SiftR3ThSpillGetArgs {
        sp,
        p,
        hash_out,
        buf_io,
        cap_io,
        len_out,
        got_out,
        err,
    }: SiftR3ThSpillGetArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                let (mut hash, mut len) = (0, 0);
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            super::direct::sift_spill_put(sp, p, hash, data.cast_mut().cast::<c_void>(), len);
        })
    }
}
pub unsafe fn sift_r3_th_spill_drop(sp: *mut c_void, p: u32) {
    unsafe { th_spill_drop(sp, i64::from(p)) };
}
pub fn sift_r3_th_spill_level_part(hash: u64, level: u32, nparts: u32) -> u32 {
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LeafOp::ThRestoreRow as u32,
            &[h.cast(), dst_row.cast()],
            &[hash],
            &[],
            err,
        )
    }
}
pub unsafe fn sift_r3_th_store_min_tup(buf: *const u8, slot: *mut HostSlot) {
    unsafe { store_min_tup(buf.cast(), slot.cast()) };
}
pub unsafe fn sift_r3_th_call_emit(
    emit: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void),
    arg: *mut c_void,
    cell_slot: *mut c_void,
    spine_slot: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            emit(arg, cell_slot, spine_slot);
        })
    }
}
