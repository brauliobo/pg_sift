use crate::abi::spec::CSiftAggSpec;

use crate::shared::exec_abi_vec::CSiftVec;
use crate::topn::rows::CSiftAggRows;
use crate::two::hash::{CTwoHash, HashRow};
use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::{HostMemCtx, HostSlot, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg::{MinimalTupleData, Node, PlanState};
pub unsafe fn sift_r3_rows_init_pg<'a>(
    cx: &'a HostMemCtx,
    r: &mut CSiftAggRows,
) -> Result<Option<PgRef<'a, sift_abi::PgTupleDesc>>, sift_host::SiftError> {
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
                cx.as_ptr().cast(),
                r.spec.cast(),
                r.base_typid.as_mut_ptr(),
                &mut tuple_desc,
                &mut sort_state,
                &mut input_slot,
                &mut output_slot,
                &mut temp_context,
                u64::from(r.bounded),
                u64::from(r.by_code),
                &mut text_count,
                &mut simd_first,
                &mut descending,
                eb,
            )
        })?;
        r.text_items = text_count as u32;
        r.simd_key0 = simd_first != 0;
        r.desc = descending != 0;
        r.sort = sort_state.cast();
        r.in_slot = input_slot.cast();
        r.out_slot = output_slot.cast();
        r.tmp = temp_context;
        Ok(PgRef::from_raw(tuple_desc))
    }
}
pub unsafe fn sift_r3_rows_sort_put(r: &CSiftAggRows) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = (*r.spec).keys.count() + 1;
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_rows_bsort_put(
                i64::from(n),
                r.sort.cast(),
                r.in_slot.cast(),
                r.values.as_ptr(),
                r.isnull.as_ptr(),
                eb,
            )
        })
    }
}
pub unsafe fn sift_r3_rows_sort_finish(r: &CSiftAggRows) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::host::sift_bsort_finish(r.sort.cast())) }
}
pub unsafe fn sift_r3_rows_sort_next(r: &mut CSiftAggRows) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let n = (*r.spec).keys.count() + 1;
        th_eval_flag(|flag, eb| {
            super::leaves::sift_pg_rows_bsort_get(
                i64::from(n),
                r.sort.cast(),
                r.out_slot.cast(),
                r.values.as_mut_ptr(),
                r.isnull.as_mut_ptr(),
                flag,
                eb,
            )
        })
    }
}
pub unsafe fn sift_r3_rows_sort_skip(r: &CSiftAggRows, n: i64) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::host::sift_bsort_skip(r.sort.cast(), n);
        })
    }
}
pub unsafe fn sift_r3_rows_sort_end(r: &mut CSiftAggRows) {
    unsafe {
        crate::host::sift_bsort_end(r.sort.cast());
        r.sort = ptr::null_mut();
        for slot in [r.in_slot, r.out_slot] {
            if !slot.is_null() {
                crate::abi::pg_sys::ExecDropSingleTupleTableSlot(slot.cast());
            }
        }
    }
}
pub unsafe fn sift_r3_rows_text_datum(text: &[u8], sbuf: &mut [u8; 127]) -> Result<u64, sift_host::SiftError> {
    let mut text_datum = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_rows_datum_text(
                text.as_ptr(),
                sbuf.as_mut_ptr().cast(),
                text.len() as u64,
                &mut text_datum,
                eb,
            )
        })?;
    }
    Ok(text_datum)
}
pub unsafe fn sift_r3_rows_key_datum(
    spec: &CSiftAggSpec,
    base_typid: u32,
    k: i32,
    v: &CSiftVec,
    row: u16,
    sbuf: &mut [u8; 127],
) -> Result<(u64, bool), sift_host::SiftError> {
    let mut datum = 0;
    let mut null_flag = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_rows_datum_key(
                i64::from(k),
                ptr::from_ref(spec).cast(),
                ptr::from_ref(v).cast(),
                sbuf.as_mut_ptr().cast(),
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
    pub fn sift_r3_rows_cand_compare_fn() -> unsafe extern "C" fn(*mut c_void, i32, u64, bool, *mut c_void) -> i32;
}
pub unsafe fn sift_r3_th_init_pg(
    dim: PgListRef<'_, Node>,
    ps: &mut PlanState,
    econtext: &sift_abi::PgExprContext,
    cx: &HostMemCtx,
    h: &mut CTwoHash,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_th_init(
                dim.as_ptr().cast(),
                ps,
                econtext.as_ptr().cast(),
                cx.as_ptr().cast(),
                ptr::from_mut(h).cast(),
                eb,
            )
        })
    }
}
pub unsafe fn sift_r3_th_exec_proc_node(ps: &mut PlanState) -> Result<Option<&HostSlot>, sift_host::SiftError> {
    use sift_pg_base::pg::executor::Slot;
    Ok(sift_pg_base::pg::guard(|| unsafe {
        if !ps.chgParam.is_null() {
            sift_pg_sys::pg::ExecReScan(ps);
        }
        (ps.ExecProcNode?)(ps).cast::<HostSlot>().as_ref().filter(|slot| !slot.is_empty())
    })?)
}
pub unsafe fn sift_r3_th_plan_rows(ps: Option<&PlanState>) -> f64 {
    unsafe { ps.and_then(|state| state.plan.as_ref()).map_or(0.0, |plan| plan.plan_rows) }
}
pub unsafe fn sift_r3_th_eval_spine_row(
    h: &mut CTwoHash,
    slot: &HostSlot,
) -> Result<Option<(u64, ptr::NonNull<MinimalTupleData>, u32, usize)>, sift_host::SiftError> {
    let mut tuple = core::ptr::null_mut();
    let mut row_hash = 0;
    let mut tuple_len = 0;
    let mut byte_count = 0;
    let mut keep_row = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_th_eval_spine(
                ptr::from_mut(h).cast(),
                slot.as_ptr().cast(),
                &mut tuple,
                &mut row_hash,
                &mut tuple_len,
                &mut byte_count,
                &mut keep_row,
                eb,
            )
        })?;
    }
    if keep_row == 0 {
        return Ok(None);
    }
    let tuple = ptr::NonNull::new(tuple).ok_or_else(|| sift_host::SiftError::invariant("missing hash tuple"))?;
    Ok(Some((row_hash, tuple, tuple_len as u32, byte_count as usize)))
}
pub unsafe fn sift_r3_th_save_row_in_rows_cx(
    h: &mut CTwoHash,
    tmp_tup: ptr::NonNull<MinimalTupleData>,
    tlen: u32,
    dst_row: &mut MaybeUninit<HashRow>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_th_save_row(
                ptr::from_mut(h).cast(),
                tmp_tup.as_ptr().cast(),
                dst_row.as_mut_ptr().cast(),
                u64::from(tlen),
                eb,
            )
        })
    }
}
pub unsafe fn sift_r3_th_finish_eval(h: &mut CTwoHash) {
    unsafe { super::direct::sift_leaf_finish_eval(ptr::from_mut(h).cast()) };
}
pub(crate) fn spine_rows_equal(hash: &CTwoHash, left: &HashRow, right: &HashRow) -> Result<bool, sift_host::SiftError> {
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
pub unsafe fn sift_r3_th_row_equals_probe(h: &CTwoHash, r: &HashRow) -> Result<bool, sift_host::SiftError> {
    let mut equal = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_th_eq_probe(ptr::from_ref(h).cast(), ptr::from_ref(r).cast(), &mut equal, eb)
        })?;
    }
    Ok(equal != 0)
}
fn th_eval_flag(f: impl FnOnce(&mut u64, &mut SiftErrBuf) -> SiftStatus) -> Result<bool, sift_host::SiftError> {
    let mut flag = 0u64;
    crate::guard::call_host(|eb| f(&mut flag, eb))?;
    Ok(flag != 0)
}
pub unsafe fn sift_r3_th_eval_match(h: &mut CTwoHash, row: &HashRow) -> Result<bool, sift_host::SiftError> {
    unsafe {
        th_eval_flag(|flag, eb| super::leaves::sift_pg_th_eq_match(ptr::from_mut(h).cast(), row.tuple.cast(), flag, eb))
    }
}
pub unsafe fn sift_r3_th_store_slot<'a>(h: &'a CTwoHash, row: &HashRow) -> &'a HostSlot {
    unsafe { &*super::direct::sift_leaf_hash_slot(ptr::from_ref(h).cast_mut().cast(), row.tuple.cast()).cast() }
}
pub unsafe fn sift_r3_th_probe_eval(h: &mut CTwoHash, cell: &HostSlot) -> Result<bool, sift_host::SiftError> {
    unsafe {
        th_eval_flag(|flag, eb| super::leaves::sift_pg_th_probe_eval(ptr::from_mut(h).cast(), cell.as_ptr(), flag, eb))
    }
}
pub unsafe fn sift_r3_th_spill_row(h: &mut CTwoHash, r: &HashRow) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_th_spill_row(ptr::from_mut(h).cast(), ptr::from_ref(r).cast(), eb)
        })
    }
}
pub unsafe fn sift_r3_th_put_cell_pg(h: &mut CTwoHash, cell: &HostSlot) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| super::leaves::sift_pg_th_put_cell(ptr::from_mut(h).cast(), cell.as_ptr(), eb))
    }
}
pub unsafe fn sift_r3_th_close_pg(h: &mut CTwoHash) {
    unsafe { super::direct::sift_leaf_close_hash(ptr::from_mut(h).cast()) };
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
    h: &mut CTwoHash,
    hash: u64,
    record: &[u8],
    dst_row: &mut MaybeUninit<HashRow>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_th_restore_row(
                ptr::from_mut(h).cast(),
                dst_row.as_mut_ptr().cast(),
                record.as_ptr(),
                hash,
                eb,
            )
        })
    }
}
