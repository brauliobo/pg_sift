use crate::abi::spec::CSiftAggSpec;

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
            || super::direct::BufFileReadMaybeEOF(f.cast(), dst.cast(), len, eof_ok) as u64,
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
    pub desc_tup_out: &'a0 mut *mut u8,
    pub sort_out: *mut *mut u8,
    pub in_out: *mut *mut u8,
    pub out_slot_out: *mut *mut u8,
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
    let mut tuple_desc = core::ptr::null_mut();
    let mut sort_state = core::ptr::null_mut();
    let mut input_slot = core::ptr::null_mut();
    let mut output_slot = core::ptr::null_mut();
    let mut temp_context = core::ptr::null_mut();
    let mut text_count = 0;
    let mut simd_first = 0;
    let mut descending = 0;
    unsafe {
        let status = super::leaves::sift_pg_rows_init(
            cx.cast(),
            spec.cast_mut().cast(),
            base_typid_out.cast(),
            &mut tuple_desc,
            &mut sort_state,
            &mut input_slot,
            &mut output_slot,
            &mut temp_context,
            u64::from(bounded),
            u64::from(by_code),
            &mut text_count,
            &mut simd_first,
            &mut descending,
            err,
        );
        if status.is_ok() {
            *text_items_out = text_count as u32;
            *simd_key0_out = simd_first != 0;
            *desc_out = descending != 0;
            *desc_tup_out = tuple_desc.cast();
            *sort_out = sort_state.cast();
            *in_out = input_slot.cast();
            *out_slot_out = output_slot.cast();
            *tmp_out = temp_context.cast();
        }
        status
    }
}
pub unsafe fn sift_r3_rows_sort_put(
    sort: *mut u8,
    in_slot: *mut u8,
    n: i32,
    values: *const u64,
    isnull: *const bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaves::sift_pg_rows_bsort_put(
            i64::from(n),
            sort.cast(),
            in_slot.cast(),
            values.cast_mut().cast(),
            isnull.cast_mut().cast(),
            err,
        )
    }
}
pub unsafe fn sift_r3_rows_sort_finish(sort: *mut u8, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { super::leaves::sift_pg_rows_bsort_finish(sort.cast(), err) }
}
pub unsafe fn sift_r3_rows_sort_next(
    sort: *mut u8,
    out_slot: *mut HostSlot,
    n: i32,
    values: *mut u64,
    isnull: *mut bool,
    got_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut value = 0;
    unsafe {
        let status = super::leaves::sift_pg_rows_bsort_get(
            i64::from(n),
            sort.cast(),
            out_slot.cast(),
            values.cast(),
            isnull.cast(),
            &mut value,
            err,
        );
        if status.is_ok() {
            *got_out = value != 0;
        }
        status
    }
}
pub unsafe fn sift_r3_rows_sort_skip(sort: *mut u8, n: i64, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { super::leaves::sift_pg_rows_bsort_skip(n, sort.cast(), err) }
}
pub unsafe fn sift_r3_rows_sort_end(sort: *mut u8, in_slot: *mut u8, out_slot: *mut HostSlot) {
    unsafe {
        crate::leaf::bsort_end(sort);
        crate::leaf::release_slot(in_slot);
        crate::leaf::release_slot(out_slot.cast());
    }
}
pub unsafe fn sift_r3_rows_text_datum(
    p: *const u8,
    len: u32,
    sbuf: *mut u8,
    out: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut text_datum = 0;
    let st = unsafe {
        super::leaves::sift_pg_rows_datum_text(
            p.cast_mut().cast(),
            sbuf.cast(),
            u64::from(len),
            &mut text_datum,
            err,
        )
    };
    if st.is_ok() {
        {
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
    let mut datum = 0;
    let mut null_flag = 0;
    unsafe {
        let status = super::leaves::sift_pg_rows_datum_key(
            i64::from(k),
            spec.cast_mut().cast(),
            v.cast_mut().cast(),
            sbuf.cast(),
            u64::from(base_typid),
            u64::from(row),
            &mut datum,
            &mut null_flag,
            err,
        );
        if status.is_ok() {
            *val_out = datum;
            *isnull_out = null_flag != 0;
        }
        status
    }
}
pub unsafe fn sift_r3_rows_int_key_datum(typid: u32, val: i64) -> u64 {
    unsafe { crate::leaf::int_key_datum(core::ptr::with_exposed_provenance(typid as usize), val) }
}
pub unsafe fn sift_r3_rows_datum_f4_wide(d: u64) -> f64 {
    f64::from_bits(unsafe { crate::leaf::f4_datum_wide(d as i64) })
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
    dim: *mut u8,
    ps: *mut sift_abi::handles::PlanState,
    econtext: *mut sift_abi::PgExprContext,
    cx: *mut HostMemCtx,
    h: *mut CTwoHash,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaves::sift_pg_th_init(
            dim.cast(),
            ps.cast(),
            econtext.cast(),
            cx.cast(),
            h.cast(),
            err,
        )
    }
}
pub unsafe fn sift_r3_th_exec_proc_node(
    ps: *mut sift_abi::handles::PlanState,
    slot_out: *mut *mut HostSlot,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut tuple_slot = core::ptr::null_mut();
    let st = unsafe { super::leaves::sift_pg_exec_proc_node(ps.cast(), &mut tuple_slot, err) };
    if st.is_ok() {
        unsafe { *slot_out = tuple_slot.cast() };
    }
    st
}
pub unsafe fn sift_r3_th_plan_rows(ps: *const sift_abi::handles::PlanState) -> f64 {
    f64::from_bits(unsafe { crate::leaf::th_plan_rows(ps.cast()) })
}
#[derive(Debug)]
pub struct SiftR3ThEvalSpineRowArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub h: *mut CTwoHash,
    pub slot: *mut HostSlot,
    pub hash_out: &'a0 mut u64,
    pub tup_out: &'a1 mut *mut u8,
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
    let mut tuple = core::ptr::null_mut();
    let mut row_hash = 0;
    let mut tuple_len = 0;
    let mut byte_count = 0;
    let mut keep_row = 0;
    let st = unsafe {
        super::leaves::sift_pg_th_eval_spine(
            h.cast(),
            slot.cast(),
            &mut tuple,
            &mut row_hash,
            &mut tuple_len,
            &mut byte_count,
            &mut keep_row,
            err,
        )
    };
    if st.is_ok() {
        *hash_out = row_hash;
        *tup_out = tuple.cast();
        *tlen_out = tuple_len as u32;
        *bytes_out = byte_count as usize;
        *keep_out = keep_row != 0;
    }
    st
}
pub unsafe fn sift_r3_th_save_row_in_rows_cx(
    h: *mut CTwoHash,
    tmp_tup: *mut u8,
    tlen: u32,
    dst_row: *mut HashRow,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaves::sift_pg_th_save_row(
            h.cast(),
            tmp_tup.cast(),
            dst_row.cast(),
            u64::from(tlen),
            err,
        )
    }
}
pub unsafe fn sift_r3_th_finish_eval(h: *mut CTwoHash) {
    unsafe { crate::leaf::th_finish_eval(h.cast()) };
}
pub(crate) fn spine_rows_equal(
    hash: &CTwoHash,
    left: &HashRow,
    right: &HashRow,
) -> Result<bool, sift_host::SiftError> {
    let mut equal = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_th_eq_spine(
                ptr::from_ref(hash).cast_mut().cast(),
                ptr::from_ref(left).cast_mut().cast(),
                ptr::from_ref(right).cast_mut().cast(),
                &mut equal,
                eb,
            )
        })?
    };
    Ok(equal != 0)
}
pub unsafe fn sift_r3_th_row_equals_probe(
    h: *const CTwoHash,
    r: *const HashRow,
    eq_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut equal = 0;
    let st = unsafe {
        super::leaves::sift_pg_th_eq_probe(
            h.cast_mut().cast(),
            r.cast_mut().cast(),
            &mut equal,
            err,
        )
    };
    if st.is_ok() {
        *eq_out = equal != 0;
    }
    st
}
pub unsafe fn sift_r3_th_eval_match(
    h: *mut CTwoHash,
    tup: *mut u8,
    match_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut matched = 0;
    let st = unsafe { super::leaves::sift_pg_th_eq_match(h.cast(), tup.cast(), &mut matched, err) };
    if st.is_ok() {
        *match_out = matched != 0;
    }
    st
}
pub unsafe fn sift_r3_th_store_slot(h: *mut CTwoHash, tup: *mut u8) -> *mut u8 {
    unsafe { (crate::leaf::th_store_slot(h.cast(), tup) as usize as *mut u8).cast() }
}
pub unsafe fn sift_r3_th_probe_eval(
    h: *mut CTwoHash,
    cell: *mut u8,
    can_match_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut can_match = 0;
    let st =
        unsafe { super::leaves::sift_pg_th_probe_eval(h.cast(), cell.cast(), &mut can_match, err) };
    if st.is_ok() {
        *can_match_out = can_match != 0;
    }
    st
}
pub unsafe fn sift_r3_th_spill_row(
    h: *mut CTwoHash,
    r: *const HashRow,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::leaves::sift_pg_th_spill_row(h.cast(), r.cast_mut().cast(), err) }
}
pub unsafe fn sift_r3_th_spill_create(
    cx: *mut HostMemCtx,
    nparts: u32,
    out: &mut *mut u8,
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
    cell: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::leaves::sift_pg_th_put_cell(h.cast(), cell.cast(), err) }
}
pub unsafe fn sift_r3_th_close_pg(h: *mut CTwoHash) {
    unsafe { crate::leaf::th_close_pg(h.cast()) };
}
pub unsafe fn sift_r3_th_spill_rewind(
    sp: *mut crate::abi::handles::CSiftSpillSet,
    p: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status((*sp).rewind(p), err) }
}
#[derive(Debug)]
pub struct SiftR3ThSpillGetArgs<'a0, 'a1, 'a2, 'a3> {
    pub sp: *mut sift_abi::handles::SiftAggSpec,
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
    sp: *mut sift_abi::handles::SiftAggSpec,
    p: u32,
    hash: u64,
    data: *const u8,
    len: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            super::direct::sift_spill_put(sp.cast(), p, hash, data.cast_mut().cast(), len);
        })
    }
}
pub unsafe fn sift_r3_th_spill_drop(sp: *mut sift_abi::handles::SiftAggSpec, p: u32) {
    unsafe { crate::leaf::th_spill_drop(sp.cast(), i64::from(p)) };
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
    unsafe { super::leaves::sift_pg_th_restore_row(h.cast(), dst_row.cast(), hash, err) }
}
pub unsafe fn sift_r3_th_store_min_tup(buf: *const u8, slot: *mut HostSlot) {
    unsafe { crate::leaf::store_min_tup(buf.cast(), slot.cast()) };
}
pub unsafe fn sift_r3_th_call_emit(
    emit: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void),
    arg: *mut u8,
    cell_slot: *mut u8,
    spine_slot: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            emit(arg.cast(), cell_slot.cast(), spine_slot.cast());
        })
    }
}
