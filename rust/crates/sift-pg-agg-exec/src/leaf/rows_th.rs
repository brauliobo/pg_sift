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
pub unsafe fn sift_r3_rows_init_pg(
    cx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
    base_typid_out: *mut u32,
    text_items_out: *mut u32,
    simd_key0_out: *mut bool,
    desc_out: *mut bool,
    bounded: bool,
    by_code: bool,
    desc_tup_out: &mut *mut u8,
    sort_out: *mut *mut u8,
    in_out: *mut *mut u8,
    out_slot_out: *mut *mut u8,
    tmp_out: *mut *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    let mut tuple_desc = core::ptr::null_mut();
    let mut sort_state = core::ptr::null_mut();
    let mut input_slot = core::ptr::null_mut();
    let mut output_slot = core::ptr::null_mut();
    let mut temp_context = core::ptr::null_mut();
    let mut text_count = 0;
    let mut simd_first = 0;
    let mut descending = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_rows_init(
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
                eb,
            )
        })?;
        *text_items_out = text_count as u32;
        *simd_key0_out = simd_first != 0;
        *desc_out = descending != 0;
        *desc_tup_out = tuple_desc.cast();
        *sort_out = sort_state.cast();
        *in_out = input_slot.cast();
        *out_slot_out = output_slot.cast();
        *tmp_out = temp_context.cast();
        Ok(())
    }
}
pub unsafe fn sift_r3_rows_sort_put(
    sort: *mut u8,
    in_slot: *mut u8,
    n: i32,
    values: *const u64,
    isnull: *const bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_rows_bsort_put(
                i64::from(n),
                sort.cast(),
                in_slot.cast(),
                values.cast_mut().cast(),
                isnull.cast_mut().cast(),
                eb,
            )
        })
    }
}
pub unsafe fn sift_r3_rows_sort_finish(sort: *mut u8) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::host::sift_bsort_finish(sort.cast())) }
}
pub unsafe fn sift_r3_rows_sort_next(
    sort: *mut u8,
    out_slot: *mut HostSlot,
    n: i32,
    values: *mut u64,
    isnull: *mut bool,
    got_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut value = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_rows_bsort_get(
                i64::from(n),
                sort.cast(),
                out_slot.cast(),
                values.cast(),
                isnull.cast(),
                &mut value,
                eb,
            )
        })?;
        *got_out = value != 0;
        Ok(())
    }
}
pub unsafe fn sift_r3_rows_sort_skip(sort: *mut u8, n: i64) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let _ = crate::host::sift_bsort_skip(sort.cast(), n);
        })
    }
}
pub unsafe fn sift_r3_rows_sort_end(sort: *mut u8, in_slot: *mut u8, out_slot: *mut HostSlot) {
    unsafe {
        if !sort.is_null() {
            crate::host::sift_bsort_end(sort.cast());
        }
        if !in_slot.is_null() {
            crate::abi::pg_sys::ExecDropSingleTupleTableSlot(in_slot.cast());
        }
        if !out_slot.is_null() {
            crate::abi::pg_sys::ExecDropSingleTupleTableSlot(out_slot);
        }
    }
}
pub unsafe fn sift_r3_rows_text_datum(
    p: *const u8,
    len: u32,
    sbuf: *mut u8,
    out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    let mut text_datum = 0;
    let st = unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_rows_datum_text(
                p.cast_mut().cast(),
                sbuf.cast(),
                u64::from(len),
                &mut text_datum,
                eb,
            )
        })
    };
    if st.is_ok() {
        *out = text_datum;
    }
    st
}
pub unsafe fn sift_r3_rows_key_datum(
    spec: *const CSiftAggSpec,
    base_typid: u32,
    k: i32,
    v: *const CSiftVec,
    row: u16,
    sbuf: *mut u8,
    val_out: &mut u64,
    isnull_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut datum = 0;
    let mut null_flag = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_rows_datum_key(
                i64::from(k),
                spec.cast_mut().cast(),
                v.cast_mut().cast(),
                sbuf.cast(),
                u64::from(base_typid),
                u64::from(row),
                &mut datum,
                &mut null_flag,
                eb,
            )
        })?;
        *val_out = datum;
        *isnull_out = null_flag != 0;
        Ok(())
    }
}
pub unsafe fn sift_r3_rows_int_key_datum(typid: u32, val: i64) -> u64 {
    unsafe { super::direct::sift_leaf_int_key(typid, val) }
}
pub unsafe fn sift_r3_rows_datum_f4_wide(d: u64) -> f64 {
    unsafe { crate::host::sift_f4_datum_wide(d as usize) }
}
pub(crate) use super::direct::sift_leaf_text as sift_r3_rows_text_worst_bytes;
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_th_init(
                dim.cast(),
                ps.cast(),
                econtext.cast(),
                cx.cast(),
                h.cast(),
                eb,
            )
        })
    }
}
pub unsafe fn sift_r3_th_exec_proc_node(
    ps: *mut sift_abi::handles::PlanState,
    slot_out: *mut *mut HostSlot,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut tuple_slot = core::ptr::null_mut();
        let st = crate::guard::call_host(|eb| {
            super::leaves::sift_pg_exec_proc_node(ps.cast(), &mut tuple_slot, eb)
        });
        if st.is_ok() {
            *slot_out = tuple_slot.cast();
        }
        st
    }
}
pub unsafe fn sift_r3_th_plan_rows(ps: *const sift_abi::handles::PlanState) -> f64 {
    unsafe { super::direct::sift_leaf_rows(ps.cast()) }
}
pub unsafe fn sift_r3_th_eval_spine_row(
    h: *mut CTwoHash,
    slot: *mut HostSlot,
    hash_out: &mut u64,
    tup_out: &mut *mut u8,
    tlen_out: &mut u32,
    bytes_out: &mut usize,
    keep_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut tuple = core::ptr::null_mut();
    let mut row_hash = 0;
    let mut tuple_len = 0;
    let mut byte_count = 0;
    let mut keep_row = 0;
    let st = unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_th_eval_spine(
                h.cast(),
                slot.cast(),
                &mut tuple,
                &mut row_hash,
                &mut tuple_len,
                &mut byte_count,
                &mut keep_row,
                eb,
            )
        })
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_th_save_row(
                h.cast(),
                tmp_tup.cast(),
                dst_row.cast(),
                u64::from(tlen),
                eb,
            )
        })
    }
}
pub unsafe fn sift_r3_th_finish_eval(h: *mut CTwoHash) {
    unsafe { super::direct::sift_leaf_finish_eval(h.cast()) };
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
) -> Result<(), sift_host::SiftError> {
    let mut equal = 0;
    let st = unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_th_eq_probe(
                h.cast_mut().cast(),
                r.cast_mut().cast(),
                &mut equal,
                eb,
            )
        })
    };
    if st.is_ok() {
        *eq_out = equal != 0;
    }
    st
}
fn th_eval_flag(
    flag_out: &mut bool,
    f: impl FnOnce(&mut u64, *mut SiftErrBuf) -> SiftStatus,
) -> Result<(), sift_host::SiftError> {
    let mut flag = 0u64;
    crate::guard::call_host(|eb| f(&mut flag, eb))?;
    *flag_out = flag != 0;
    Ok(())
}
pub unsafe fn sift_r3_th_eval_match(
    h: *mut CTwoHash,
    tup: *mut u8,
    match_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        th_eval_flag(match_out, |flag, eb| {
            super::leaves::sift_pg_th_eq_match(h.cast(), tup.cast(), flag, eb)
        })
    }
}
pub unsafe fn sift_r3_th_store_slot(h: *mut CTwoHash, tup: *mut u8) -> *mut u8 {
    unsafe { super::direct::sift_leaf_hash_slot(h.cast(), tup.cast()).cast() }
}
pub unsafe fn sift_r3_th_probe_eval(
    h: *mut CTwoHash,
    cell: *mut u8,
    can_match_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        th_eval_flag(can_match_out, |flag, eb| {
            super::leaves::sift_pg_th_probe_eval(h.cast(), cell.cast(), flag, eb)
        })
    }
}
pub unsafe fn sift_r3_th_spill_row(
    h: *mut CTwoHash,
    r: *const HashRow,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_th_spill_row(h.cast(), r.cast_mut().cast(), eb)
        })
    }
}
pub unsafe fn sift_r3_th_spill_create(
    cx: *mut HostMemCtx,
    nparts: u32,
    out: &mut *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_out(
            || crate::abi::handles::sift_spill_create(cx, nparts).cast(),
            |result_out| *out = result_out,
        )
    }
}
pub unsafe fn sift_r3_th_put_cell_pg(
    h: *mut CTwoHash,
    cell: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| super::leaves::sift_pg_th_put_cell(h.cast(), cell.cast(), eb))
    }
}
pub unsafe fn sift_r3_th_close_pg(h: *mut CTwoHash) {
    unsafe { super::direct::sift_leaf_close_hash(h.cast()) };
}
pub unsafe fn sift_r3_th_spill_rewind(
    sp: *mut crate::abi::handles::CSiftSpillSet,
    p: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { (*sp).rewind(p) }
}
pub unsafe fn sift_r3_th_spill_get(
    sp: *mut sift_abi::handles::SiftAggSpec,
    p: u32,
    hash_out: &mut u64,
    buf_io: *mut *mut u8,
    cap_io: *mut u32,
    len_out: &mut u32,
    got_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_out(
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            super::direct::sift_spill_put(sp.cast(), p, hash, data.cast_mut().cast(), len);
        })
    }
}
pub unsafe fn sift_r3_th_spill_drop(sp: *mut sift_abi::handles::SiftAggSpec, p: u32) {
    unsafe { crate::abi::handles::sift_spill_drop(sp.cast(), p) };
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_th_restore_row(h.cast(), dst_row.cast(), hash, eb)
        })
    }
}
pub unsafe fn sift_r3_th_store_min_tup(buf: *const u8, slot: *mut HostSlot) {
    unsafe { super::direct::sift_leaf_store(buf.cast_mut().cast(), slot) };
}
pub unsafe fn sift_r3_th_call_emit(
    emit: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void),
    arg: *mut u8,
    cell_slot: *mut u8,
    spine_slot: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            emit(arg.cast(), cell_slot.cast(), spine_slot.cast());
        })
    }
}
