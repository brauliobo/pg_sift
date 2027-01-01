use crate::c::sift_host_free;
use crate::common::{pg_alloc_bytes, pg_realloc_bytes};
use crate::spill::set::SpillPartitions;
pub use crate::spill::set::sift_spill_nparts;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::PgList;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgOwned, check_interrupts};
pub const TWO_HASH_MAX_LEVEL: u32 = 4;
pub use crate::consts::SIFT_SPILL_MIN_PARTS;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct HashRow {
    pub tuple: *mut sift_pg_base::sys::pg::MinimalTupleData,
    pub hash: u64,
    pub matched: bool,
    pub next: i64,
    pub key: *mut u64,
    pub isnull: *mut bool,
}
#[repr(C)]
#[derive(Debug)]
pub struct CTwoHash {
    pub nkeys: i32,
    pub pg_keys: *mut c_void,
    pub coll: *mut u32,
    pub null_safe: *mut bool,
    pub key_len: *mut i16,
    pub key_byval: *mut bool,
    pub spine_typid: *mut u32,
    pub cell_len: *mut i16,
    pub cell_byval: *mut bool,
    pub left: bool,
    pub allow_spill: bool,
    pub unique_keys: bool,
    pub has_match: bool,
    pub slot: *mut sift_abi::HostSlot,
    pub row: *mut HashRow,
    pub nrows: i64,
    pub bytes: usize,
    pub budget: u64,
    pub cx: *mut HostMemCtx,
    pub rows_cx: *mut HostMemCtx,
    pub eval_cx: *mut HostMemCtx,
    pub probe_cx: *mut HostMemCtx,
    pub spill: *mut c_void,
    pub cell_spill: *mut c_void,
    pub nparts: u32,
    pub record: *mut u8,
    pub record_cap: usize,
    pub keys: *mut u64,
    pub key_nulls: *mut bool,
    pub bucket: *mut i64,
    pub mask: u64,
    pub probe: *mut u64,
    pub probe_null: *mut bool,
    pub probe_hash: u64,
    pub at: i64,
}
pub use crate::common::sift_r3_mcxt_reset;
pub use crate::leaf::{
    sift_r3_th_close_pg, sift_r3_th_eval_match, sift_r3_th_eval_spine_row, sift_r3_th_exec_proc_node,
    sift_r3_th_finish_eval, sift_r3_th_init_pg, sift_r3_th_plan_rows, sift_r3_th_probe_eval, sift_r3_th_put_cell_pg,
    sift_r3_th_row_equals_probe, sift_r3_th_save_row_in_rows_cx, sift_r3_th_spill_level_part, sift_r3_th_spill_row,
    sift_r3_th_store_slot,
};
#[inline]
pub fn two_spill_nparts(expect: u64, budget: u64) -> u32 {
    let n = sift_spill_nparts(expect, budget).max(SIFT_SPILL_MIN_PARTS);
    let cap = u64::from(SIFT_SPILL_MIN_PARTS).max(budget / (2 * 8192)) as u32;
    n.min(cap)
}
pub unsafe fn build_buckets(h: &mut CTwoHash) -> Result<(), SiftError> {
    let nb = ((h.nrows.max(1) as u64) * 2).next_power_of_two();
    h.mask = nb - 1;
    h.unique_keys = true;
    unsafe {
        let bp = pg_alloc_bytes(h.rows_cx, (nb as usize) * size_of::<i64>(), 8, false)?.cast::<i64>();
        sift_pg_base::guard::opt_slice_mut(bp, nb as usize).fill(-1);
        h.bucket = bp;
        for i in 0..h.nrows {
            let ri = h.row.add(i as usize);
            let ri = &mut *ri;
            let b = (ri.hash & h.mask) as usize;
            let mut j = *h.bucket.add(b);
            while h.unique_keys && j >= 0 {
                h.unique_keys = !crate::leaf::spine_rows_equal(h, &*ri, &*h.row.add(j as usize))?;
                j = (*h.row.add(j as usize)).next;
            }
            ri.next = *h.bucket.add(b);
            *h.bucket.add(b) = i;
        }
    }
    h.at = -1;
    Ok(())
}
unsafe fn new_spill_set(h: &CTwoHash) -> Result<*mut c_void, SiftError> {
    let cx = unsafe { McxtRef::from_raw(h.cx) };
    Ok(cx.own(SpillPartitions::new(h.nparts)?)?.as_opaque())
}
/// Moves the records out of the hash. `None` when it has none, or gave them away before.
pub(super) unsafe fn take_spill_set(set: *mut c_void) -> Option<SpillPartitions> {
    unsafe { PgOwned::<SpillPartitions>::from_opaque(set) }.ok()?.take()
}
/// Writes the record of a cell or of a row of the spine to the partition of its hash.
pub unsafe extern "C" fn sift_rs_two_hash_spill(
    h: *mut CTwoHash,
    is_cell: bool,
    hash: u64,
    record: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let put = || unsafe {
        let h = &mut *h;
        if is_cell && h.cell_spill.is_null() {
            h.cell_spill = new_spill_set(h)?;
        }
        let set = PgOwned::<SpillPartitions>::from_opaque(if is_cell { h.cell_spill } else { h.spill })?;
        let set = set.into_mut().ok_or_else(|| SiftError::invariant("a hash join spills after its end"))?;
        set.put(sift_r3_th_spill_level_part(hash, 0, h.nparts), hash, crate::guard::opt_slice(record, len))
    };
    unsafe { crate::common::status(put(), err) }
}
unsafe fn spill_begin(
    h: &mut CTwoHash,
    budget: u64,
    ps: *const sift_pg_base::sys::pg::PlanState,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let row_bytes = if h.nrows > 0 { (h.bytes as u64 / h.nrows as u64).max(64) } else { 128 };
        let plan_rows = sift_r3_th_plan_rows(ps.as_ref()).max(0.0);
        let expect = ((h.bytes as u64) * 2).max((plan_rows * (row_bytes as f64)).min((u64::MAX / 2) as f64) as u64);
        h.nparts = two_spill_nparts(expect, budget);
        h.spill = new_spill_set(h)?;
        for i in 0..h.nrows {
            (sift_r3_th_spill_row(h, &*h.row.add(i as usize)))?;
        }
        sift_r3_mcxt_reset(h.rows_cx);
        h.row = ptr::null_mut();
        h.nrows = 0;
        h.bytes = 0;
    }
    Ok(())
}
pub(crate) unsafe fn two_hash_new(
    dim: *mut PgList,
    ps: *mut sift_pg_base::sys::pg::PlanState,
    econtext: *mut sift_abi::PgExprContext,
    cx: *mut HostMemCtx,
    allow_spill: bool,
) -> Result<*mut CTwoHash, SiftError> {
    unsafe {
        let h_ptr = pg_alloc_bytes(cx, size_of::<CTwoHash>(), 8, true)?.cast::<CTwoHash>();
        (*h_ptr).allow_spill = allow_spill;
        (*h_ptr).cx = cx;
        sift_r3_th_init_pg(
            sift_pg_base::pg::borrow::PgListRef::from_raw(dim.cast()),
            &mut *ps,
            &*econtext,
            &*cx,
            &mut *h_ptr,
        )?;
        let mut cap = 64i64;
        (*h_ptr).row = pg_alloc_bytes((*h_ptr).rows_cx, (cap as usize) * size_of::<HashRow>(), 8, false)?.cast();
        let budget = (*h_ptr).budget;
        loop {
            let Some(slot) = sift_r3_th_exec_proc_node(&mut *ps)? else { break };
            check_interrupts()?;
            let step = (|| -> Result<(), SiftError> {
                let Some((hash, tmp_tup, tlen, row_bytes)) = sift_r3_th_eval_spine_row(&mut *h_ptr, slot)? else {
                    return Ok(());
                };
                let grow = if (*h_ptr).nrows == cap { (cap as usize) * size_of::<HashRow>() } else { 0 };
                if (*h_ptr).allow_spill
                    && (*h_ptr).spill.is_null()
                    && ((*h_ptr).bytes as u64) + (row_bytes as u64) + (grow as u64) > budget
                {
                    spill_begin(&mut *h_ptr, budget, ps.cast())?;
                }
                if !(*h_ptr).spill.is_null() {
                    let tmp_row = HashRow {
                        tuple: tmp_tup.as_ptr().cast(),
                        hash,
                        matched: false,
                        next: -1,
                        key: (*h_ptr).keys,
                        isnull: (*h_ptr).key_nulls,
                    };
                    sift_r3_th_spill_row(&mut *h_ptr, &tmp_row)?;
                } else {
                    if (*h_ptr).nrows == cap {
                        cap *= 2;
                        (*h_ptr).row =
                            pg_realloc_bytes((*h_ptr).row.cast(), (cap as usize) * size_of::<HashRow>())?.cast();
                    }
                    let dst = (*h_ptr).row.add((*h_ptr).nrows as usize);
                    (*dst).hash = hash;
                    (*dst).matched = false;
                    (*dst).next = -1;
                    sift_r3_th_save_row_in_rows_cx(&mut *h_ptr, tmp_tup, tlen, &mut *dst.cast())?;
                    (*h_ptr).nrows += 1;
                    (*h_ptr).bytes += row_bytes;
                }
                Ok(())
            })();
            sift_r3_th_finish_eval(&mut *h_ptr);
            step?;
        }
        if (*h_ptr).spill.is_null() {
            build_buckets(&mut *h_ptr)?;
        }
        Ok(h_ptr)
    }
}
pub unsafe fn sift_rs_two_hash_new(
    dim: *mut PgList,
    ps: *mut sift_pg_base::sys::pg::PlanState,
    econtext: *mut sift_abi::PgExprContext,
    cx: *mut HostMemCtx,
    allow_spill: bool,
    out: *mut *mut CTwoHash,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(two_hash_new(dim, ps, econtext, cx, allow_spill).map(|h| *out = h), err) }
}
pub unsafe fn two_hash_probe(h_ptr: *mut CTwoHash, cell: *mut sift_abi::HostSlot) -> Result<(), SiftError> {
    unsafe {
        let can_match = sift_r3_th_probe_eval(&mut *h_ptr, &*cell)?;
        let h = &mut *h_ptr;
        h.at = if h.nrows == 0 || !can_match { -1 } else { *h.bucket.add((h.probe_hash & h.mask) as usize) };
    }
    Ok(())
}
pub unsafe fn two_hash_next(h_ptr: *mut CTwoHash) -> Result<*mut sift_abi::HostSlot, SiftError> {
    unsafe {
        while (*h_ptr).at >= 0 {
            let idx = (*h_ptr).at as usize;
            let r = (*h_ptr).row.add(idx);
            (*h_ptr).at = (*r).next;
            if !sift_r3_th_row_equals_probe(&*h_ptr, &*r)? || !sift_r3_th_eval_match(&mut *h_ptr, &*r)? {
                continue;
            }
            (*r).matched = true;
            return Ok((*h_ptr).slot.cast());
        }
        Ok(ptr::null_mut())
    }
}
pub unsafe fn sift_rs_two_hash_collect(
    h_ptr: *mut CTwoHash,
    rows: &mut *mut i64,
    n_io: &mut u32,
    cap_io: &mut u32,
    cx: *mut HostMemCtx,
) -> Result<u32, SiftError> {
    unsafe {
        let mut found = 0u32;
        while (*h_ptr).at >= 0 {
            let idx = (*h_ptr).at;
            let r = (*h_ptr).row.add(idx as usize);
            (*h_ptr).at = (*r).next;
            if !sift_r3_th_row_equals_probe(&*h_ptr, &*r)? {
                continue;
            }
            if (*h_ptr).has_match && !sift_r3_th_eval_match(&mut *h_ptr, &*r)? {
                continue;
            }
            (*r).matched = true;
            if *n_io == *cap_io {
                let ncap = (*cap_io * 2).max(64);
                let bytes = (ncap as usize) * size_of::<i64>();
                let p = if (*rows).is_null() {
                    pg_alloc_bytes(cx, bytes, 8, false)?
                } else {
                    pg_realloc_bytes((*rows).cast(), bytes)?
                };
                *rows = p.cast();
                *cap_io = ncap;
            }
            *(*rows).add(*n_io as usize) = idx;
            *n_io += 1;
            found += 1;
        }
        Ok(found)
    }
}
pub unsafe fn sift_two_hash_left(h: *const CTwoHash) -> bool {
    unsafe { (*h).left }
}
pub unsafe fn sift_two_hash_spilled(h: *const CTwoHash) -> bool {
    unsafe { !(*h).spill.is_null() }
}
pub unsafe fn sift_two_hash_unique_keys(h: *const CTwoHash) -> bool {
    unsafe { (*h).spill.is_null() && (*h).unique_keys }
}
pub unsafe fn sift_two_hash_has_match(h: *const CTwoHash) -> bool {
    unsafe { (*h).has_match }
}
pub unsafe fn sift_two_hash_nrows(h: *const CTwoHash) -> i64 {
    unsafe { (*h).nrows }
}
pub unsafe fn sift_two_hash_nkeys(h: *const CTwoHash) -> i32 {
    unsafe { (*h).nkeys }
}
pub unsafe fn sift_two_hash_null_safe(h: *const CTwoHash, k: i32) -> bool {
    unsafe { *(*h).null_safe.add(k as usize) }
}
pub unsafe fn sift_two_hash_spine_typid(h: *const CTwoHash, k: i32) -> u32 {
    unsafe { *(*h).spine_typid.add(k as usize) }
}
pub unsafe fn sift_two_hash_collid(h: *const CTwoHash, k: i32) -> u32 {
    unsafe { *(*h).coll.add(k as usize) }
}
pub unsafe fn sift_two_hash_mark_matched(h: *mut CTwoHash, idx: i64) {
    unsafe { (*(*h).row.add(idx as usize)).matched = true };
}
pub unsafe fn sift_two_hash_slot_at(h: *mut CTwoHash, row: i64) -> *mut sift_abi::HostSlot {
    unsafe {
        let r = (*h).row.add(row as usize);
        let r = &mut *r;
        r.matched = true;
        sift_r3_th_store_slot(&*h, r).as_ptr()
    }
}
pub unsafe fn sift_two_hash_unmatched(h_ptr: *mut CTwoHash) -> *mut sift_abi::HostSlot {
    unsafe {
        let h = &mut *h_ptr;
        h.at += 1;
        while h.at < h.nrows {
            let r = h.row.add(h.at as usize);
            let r = &*r;
            if !r.matched {
                return sift_r3_th_store_slot(h, r).as_ptr();
            }
            h.at += 1;
        }
        ptr::null_mut()
    }
}
pub unsafe fn sift_two_hash_row_at(
    h: *mut CTwoHash,
    idx: i64,
    keys_out: *mut *const u64,
    nulls_out: *mut *const bool,
) -> *mut sift_abi::HostSlot {
    unsafe {
        let r = &*(*h).row.add(idx as usize);
        if !keys_out.is_null() {
            *keys_out = r.key;
        }
        if !nulls_out.is_null() {
            *nulls_out = r.isnull;
        }
        sift_r3_th_store_slot(&*h, r).as_ptr()
    }
}
pub unsafe fn sift_two_hash_close(h_ptr: *mut CTwoHash) {
    unsafe {
        let h = &mut *h_ptr;
        drop([take_spill_set(h.spill), take_spill_set(h.cell_spill)]);
        if !h.record.is_null() {
            sift_host_free(h.record);
        }
        sift_r3_th_close_pg(h);
    }
}
