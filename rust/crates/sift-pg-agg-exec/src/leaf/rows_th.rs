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
) -> Result<usize, sift_host::SiftError> {
    unsafe { super::direct::try_pg(|| super::direct::BufFileReadMaybeEOF(f, dst, len, eof_ok)) }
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
                spec.cast(),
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
                values,
                isnull,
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
) -> Result<bool, sift_host::SiftError> {
    let mut value = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_rows_bsort_get(
                i64::from(n),
                sort.cast(),
                out_slot.cast(),
                values,
                isnull,
                &mut value,
                eb,
            )
        })?;
        Ok(value != 0)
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
) -> Result<u64, sift_host::SiftError> {
    let mut text_datum = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_rows_datum_text(
                p,
                sbuf.cast(),
                u64::from(len),
                &mut text_datum,
                eb,
            )
        })?;
    }
    Ok(text_datum)
}
pub unsafe fn sift_r3_rows_key_datum(
    spec: *const CSiftAggSpec,
    base_typid: u32,
    k: i32,
    v: *const CSiftVec,
    row: u16,
    sbuf: *mut u8,
) -> Result<(u64, bool), sift_host::SiftError> {
    let mut datum = 0;
    let mut null_flag = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_rows_datum_key(
                i64::from(k),
                spec.cast(),
                v.cast(),
                sbuf.cast(),
                u64::from(base_typid),
                u64::from(row),
                &mut datum,
                &mut null_flag,
                eb,
            )
        })?;
        Ok((datum, null_flag != 0))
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
) -> Result<*mut HostSlot, sift_host::SiftError> {
    unsafe {
        let mut tuple_slot = core::ptr::null_mut();
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_exec_proc_node(ps.cast(), &mut tuple_slot, eb)
        })?;
        Ok(tuple_slot.cast())
    }
}
pub unsafe fn sift_r3_th_plan_rows(ps: *const sift_abi::handles::PlanState) -> f64 {
    unsafe { super::direct::sift_leaf_rows(ps.cast()) }
}
pub unsafe fn sift_r3_th_eval_spine_row(
    h: *mut CTwoHash,
    slot: *mut HostSlot,
) -> Result<(u64, *mut u8, u32, usize, bool), sift_host::SiftError> {
    let mut tuple = core::ptr::null_mut();
    let mut row_hash = 0;
    let mut tuple_len = 0;
    let mut byte_count = 0;
    let mut keep_row = 0;
    unsafe {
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
        })?;
    }
    Ok((
        row_hash,
        tuple.cast(),
        tuple_len as u32,
        byte_count as usize,
        keep_row != 0,
    ))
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
                ptr::from_ref(hash).cast(),
                ptr::from_ref(left).cast(),
                ptr::from_ref(right).cast(),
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
) -> Result<bool, sift_host::SiftError> {
    let mut equal = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_th_eq_probe(h.cast(), r.cast(), &mut equal, eb)
        })?;
    }
    Ok(equal != 0)
}
fn th_eval_flag(
    f: impl FnOnce(&mut u64, *mut SiftErrBuf) -> SiftStatus,
) -> Result<bool, sift_host::SiftError> {
    let mut flag = 0u64;
    crate::guard::call_host(|eb| f(&mut flag, eb))?;
    Ok(flag != 0)
}
pub unsafe fn sift_r3_th_eval_match(
    h: *mut CTwoHash,
    tup: *mut u8,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        th_eval_flag(|flag, eb| super::leaves::sift_pg_th_eq_match(h.cast(), tup.cast(), flag, eb))
    }
}
pub unsafe fn sift_r3_th_store_slot(h: *mut CTwoHash, tup: *mut u8) -> *mut u8 {
    unsafe { super::direct::sift_leaf_hash_slot(h.cast(), tup.cast()).cast() }
}
pub unsafe fn sift_r3_th_probe_eval(
    h: *mut CTwoHash,
    cell: *mut u8,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        th_eval_flag(|flag, eb| {
            super::leaves::sift_pg_th_probe_eval(h.cast(), cell.cast(), flag, eb)
        })
    }
}
pub unsafe fn sift_r3_th_spill_row(
    h: *mut CTwoHash,
    r: *const HashRow,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| super::leaves::sift_pg_th_spill_row(h.cast(), r.cast(), eb))
    }
}
pub unsafe fn sift_r3_th_spill_create(
    cx: *mut HostMemCtx,
    nparts: u32,
) -> Result<*mut u8, sift_host::SiftError> {
    unsafe { super::direct::try_pg(|| crate::abi::handles::sift_spill_create(cx, nparts).cast()) }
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
    buf_io: *mut *mut u8,
    cap_io: *mut u32,
) -> Result<Option<(u64, u32)>, sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            let (mut hash, mut len) = (0, 0);
            let got = crate::abi::handles::sift_spill_get_in(
                sp.cast(),
                p,
                &mut hash,
                buf_io,
                cap_io,
                &mut len,
            );
            got.then_some((hash, len))
        })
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
            super::direct::sift_spill_put(sp.cast(), p, hash, data, len);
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
    unsafe { super::direct::sift_leaf_store(buf, slot) };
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
