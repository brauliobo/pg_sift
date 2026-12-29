use crate::c::{sift_host_check_interrupts, sift_host_free};
use crate::common::{alloc_pg_bytes, realloc_pg_bytes};
pub use crate::spill::set::sift_spill_nparts;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::SiftSpillSet;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
pub const TWO_HASH_MAX_LEVEL: u32 = 4;
pub use crate::consts::SIFT_SPILL_MIN_PARTS;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct HashRow {
    pub tuple: *mut sift_abi::handles::MinimalTupleData,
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
    pub buf: *mut u8,
    pub buf_cap: u32,
    pub cell_buf: *mut u8,
    pub cell_cap: u32,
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
    sift_r3_th_close_pg, sift_r3_th_eval_match, sift_r3_th_eval_spine_row,
    sift_r3_th_exec_proc_node, sift_r3_th_finish_eval, sift_r3_th_init_pg, sift_r3_th_plan_rows,
    sift_r3_th_probe_eval, sift_r3_th_put_cell_pg, sift_r3_th_row_equals_probe,
    sift_r3_th_save_row_in_rows_cx, sift_r3_th_spill_create, sift_r3_th_spill_row,
    sift_r3_th_store_slot,
};
#[inline]
pub unsafe fn sift_spill_nparts_of(sp: *const sift_abi::handles::SiftAggSpec) -> u32 {
    unsafe { crate::abi::handles::sift_spill_nparts_of(sp.cast()) }
}
#[inline]
pub unsafe fn sift_spill_part_records(sp: *const sift_abi::handles::SiftAggSpec, p: u32) -> u64 {
    unsafe { crate::abi::handles::sift_spill_part_records(sp.cast(), p) }
}
#[inline]
pub unsafe fn sift_spill_part_bytes(sp: *const sift_abi::handles::SiftAggSpec, p: u32) -> u64 {
    unsafe { crate::abi::handles::sift_spill_part_bytes(sp.cast(), p) }
}
#[inline]
pub unsafe fn sift_spill_free(sp: *mut SiftSpillSet) {
    unsafe { crate::abi::handles::sift_spill_free(sp.cast()) };
}
#[inline]
pub fn two_spill_nparts(expect: u64, budget: u64) -> u32 {
    let n = sift_spill_nparts(expect, budget).max(SIFT_SPILL_MIN_PARTS);
    let cap = u64::from(SIFT_SPILL_MIN_PARTS).max(budget / (2 * 8192)) as u32;
    n.min(cap)
}
pub unsafe fn build_buckets(h: &mut CTwoHash, err: &mut SiftErrBuf) -> SiftStatus {
    let nb = ((h.nrows.max(1) as u64) * 2).next_power_of_two();
    h.mask = nb - 1;
    h.unique_keys = true;
    unsafe {
        let bp = alloc_pg_bytes(h.rows_cx, (nb as usize) * size_of::<i64>(), 8, false, err)
            .cast::<i64>();
        if bp.is_null() {
            return SiftStatus::ErrOom;
        }
        ptr::write_bytes(bp, 0xff, nb as usize);
        h.bucket = bp;
        for i in 0..h.nrows {
            let ri = h.row.add(i as usize);
            let b = ((*ri).hash & h.mask) as usize;
            let mut j = *h.bucket.add(b);
            while h.unique_keys && j >= 0 {
                match crate::leaf::spine_rows_equal(h, &*ri, &*h.row.add(j as usize)) {
                    Ok(equal) => h.unique_keys = !equal,
                    Err(e) => return crate::guard::write_error(err, &e),
                }
                j = (*h.row.add(j as usize)).next;
            }
            (*ri).next = *h.bucket.add(b);
            *h.bucket.add(b) = i;
        }
    }
    h.at = -1;
    SiftStatus::Ok
}
unsafe fn spill_begin(
    h: &mut CTwoHash,
    budget: u64,
    ps: *const sift_abi::handles::PlanState,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let row_bytes = if h.nrows > 0 {
            (h.bytes as u64 / h.nrows as u64).max(64)
        } else {
            128
        };
        let plan_rows = sift_r3_th_plan_rows(ps).max(0.0);
        let expect = ((h.bytes as u64) * 2)
            .max((plan_rows * (row_bytes as f64)).min((u64::MAX / 2) as f64) as u64);
        h.nparts = two_spill_nparts(expect, budget);
        (sift_r3_th_spill_create(h.cx, h.nparts, &mut *(&raw mut h.spill).cast()))?;
        for i in 0..h.nrows {
            (sift_r3_th_spill_row(h, h.row.add(i as usize)))?;
        }
        sift_r3_mcxt_reset(h.rows_cx);
        h.row = ptr::null_mut();
        h.nrows = 0;
        h.bytes = 0;
    }
    Ok(())
}
pub unsafe fn sift_rs_two_hash_new(
    dim: *mut sift_abi::PgList,
    ps: *mut sift_abi::handles::PlanState,
    econtext: *mut sift_abi::PgExprContext,
    cx: *mut HostMemCtx,
    allow_spill: bool,
    out: *mut *mut CTwoHash,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let h_ptr = alloc_pg_bytes(cx, size_of::<CTwoHash>(), 8, true, err).cast::<CTwoHash>();
        if h_ptr.is_null() {
            return SiftStatus::ErrOom;
        }
        let h = &mut *h_ptr;
        h.allow_spill = allow_spill;
        h.cx = cx;
        crate::try_status!(crate::common::status(
            sift_r3_th_init_pg(dim.cast(), ps.cast(), econtext, cx, h_ptr),
            err
        ));
        let mut cap = 64i64;
        let rows = alloc_pg_bytes(
            h.rows_cx,
            (cap as usize) * size_of::<HashRow>(),
            8,
            false,
            err,
        );
        if rows.is_null() {
            return SiftStatus::ErrOom;
        }
        h.row = rows.cast();
        let budget = h.budget;
        loop {
            let mut slot = ptr::null_mut();
            crate::try_status!(crate::common::status(
                sift_r3_th_exec_proc_node(ps.cast(), &mut slot),
                err
            ));
            if slot.is_null() {
                break;
            }
            crate::try_status!(sift_host_check_interrupts(err));
            let mut hash = 0u64;
            let mut tmp_tup = ptr::null_mut();
            let mut tlen = 0u32;
            let mut row_bytes = 0usize;
            let mut keep = false;
            let st = crate::common::status(
                sift_r3_th_eval_spine_row(
                    h_ptr,
                    slot,
                    &mut hash,
                    &mut tmp_tup,
                    &mut tlen,
                    &mut row_bytes,
                    &mut keep,
                ),
                err,
            );
            if !st.is_ok() {
                sift_r3_th_finish_eval(h_ptr);
                return st;
            }
            if !keep {
                sift_r3_th_finish_eval(h_ptr);
                continue;
            }
            let grow = if h.nrows == cap {
                (cap as usize) * size_of::<HashRow>()
            } else {
                0
            };
            if h.allow_spill
                && h.spill.is_null()
                && (h.bytes as u64) + (row_bytes as u64) + (grow as u64) > budget
            {
                let st = crate::common::status(spill_begin(h, budget, ps.cast()), err);
                if !st.is_ok() {
                    sift_r3_th_finish_eval(h_ptr);
                    return st;
                }
            }
            if !h.spill.is_null() {
                let tmp_row = HashRow {
                    tuple: tmp_tup.cast(),
                    hash,
                    matched: false,
                    next: -1,
                    key: h.keys,
                    isnull: h.key_nulls,
                };
                let st = crate::common::status(sift_r3_th_spill_row(h, &tmp_row), err);
                sift_r3_th_finish_eval(h_ptr);
                if !st.is_ok() {
                    return st;
                }
            } else {
                if h.nrows == cap {
                    cap *= 2;
                    let nr =
                        realloc_pg_bytes(h.row.cast(), (cap as usize) * size_of::<HashRow>(), err);
                    if nr.is_null() {
                        sift_r3_th_finish_eval(h_ptr);
                        return SiftStatus::ErrOom;
                    }
                    h.row = nr.cast();
                }
                let dst = h.row.add(h.nrows as usize);
                (*dst).hash = hash;
                (*dst).matched = false;
                (*dst).next = -1;
                let st = crate::common::status(
                    sift_r3_th_save_row_in_rows_cx(h_ptr, tmp_tup, tlen, dst),
                    err,
                );
                sift_r3_th_finish_eval(h_ptr);
                if !st.is_ok() {
                    return st;
                }
                h.nrows += 1;
                h.bytes += row_bytes;
            }
        }
        if h.spill.is_null() {
            crate::try_status!(build_buckets(h, err));
        }
        *out = h_ptr;
    }
    SiftStatus::Ok
}
pub unsafe fn sift_rs_two_hash_probe(
    h_ptr: *mut CTwoHash,
    cell: *mut sift_abi::HostSlot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let h = &mut *h_ptr;
        let mut can_match = false;
        crate::try_status!(crate::common::status(
            sift_r3_th_probe_eval(h_ptr, cell.cast(), &mut can_match),
            err
        ));
        h.at = if h.nrows == 0 || !can_match {
            -1
        } else {
            *h.bucket.add((h.probe_hash & h.mask) as usize)
        };
    }
    SiftStatus::Ok
}
pub unsafe fn sift_rs_two_hash_next(
    h_ptr: *mut CTwoHash,
    slot_out: *mut *mut sift_abi::HostSlot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let h = &mut *h_ptr;
        while h.at >= 0 {
            let idx = h.at as usize;
            let r = h.row.add(idx);
            h.at = (*r).next;
            let mut eq = false;
            crate::try_status!(crate::common::status(
                sift_r3_th_row_equals_probe(h_ptr, r, &mut eq),
                err
            ));
            if !eq {
                continue;
            }
            let mut matched = false;
            crate::try_status!(crate::common::status(
                sift_r3_th_eval_match(h_ptr, (*r).tuple.cast(), &mut matched),
                err
            ));
            if !matched {
                continue;
            }
            (*r).matched = true;
            *slot_out = h.slot.cast();
            return SiftStatus::Ok;
        }
        *slot_out = ptr::null_mut();
    }
    SiftStatus::Ok
}
pub unsafe fn sift_rs_two_hash_collect(
    h_ptr: *mut CTwoHash,
    rows: &mut *mut i64,
    n_io: &mut u32,
    cap_io: &mut u32,
    cx: *mut HostMemCtx,
    found_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let h = &mut *h_ptr;
        let mut found = 0u32;
        while h.at >= 0 {
            let idx = h.at;
            let r = h.row.add(idx as usize);
            h.at = (*r).next;
            let mut eq = false;
            crate::try_status!(crate::common::status(
                sift_r3_th_row_equals_probe(h_ptr, r, &mut eq),
                err
            ));
            if !eq {
                continue;
            }
            if h.has_match {
                let mut matched = false;
                crate::try_status!(crate::common::status(
                    sift_r3_th_eval_match(h_ptr, (*r).tuple.cast(), &mut matched),
                    err
                ));
                if !matched {
                    continue;
                }
            }
            (*r).matched = true;
            if *n_io == *cap_io {
                let ncap = (*cap_io * 2).max(64);
                let bytes = (ncap as usize) * size_of::<i64>();
                let p = if (*rows).is_null() {
                    alloc_pg_bytes(cx, bytes, 8, false, err)
                } else {
                    realloc_pg_bytes((*rows).cast(), bytes, err)
                };
                if p.is_null() {
                    return SiftStatus::ErrOom;
                }
                *rows = p.cast();
                *cap_io = ncap;
            }
            *(*rows).add(*n_io as usize) = idx;
            *n_io += 1;
            found += 1;
        }
        *found_out = found;
    }
    SiftStatus::Ok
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
        (*r).matched = true;
        sift_r3_th_store_slot(h, (*r).tuple.cast()).cast()
    }
}
pub unsafe fn sift_two_hash_unmatched(h_ptr: *mut CTwoHash) -> *mut sift_abi::HostSlot {
    unsafe {
        let h = &mut *h_ptr;
        h.at += 1;
        while h.at < h.nrows {
            let r = h.row.add(h.at as usize);
            if !(*r).matched {
                return sift_r3_th_store_slot(h_ptr, (*r).tuple.cast()).cast();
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
        sift_r3_th_store_slot(h, r.tuple.cast()).cast()
    }
}
pub unsafe fn sift_two_hash_close(h_ptr: *mut CTwoHash) {
    unsafe {
        let h = &mut *h_ptr;
        if !h.spill.is_null() {
            sift_spill_free(h.spill.cast());
        }
        if !h.cell_spill.is_null() {
            sift_spill_free(h.cell_spill.cast());
        }
        if !h.buf.is_null() {
            sift_host_free(h.buf);
        }
        if !h.cell_buf.is_null() {
            sift_host_free(h.cell_buf);
        }
        if !h.record.is_null() {
            sift_host_free(h.record);
        }
        sift_r3_th_close_pg(h_ptr);
    }
}
