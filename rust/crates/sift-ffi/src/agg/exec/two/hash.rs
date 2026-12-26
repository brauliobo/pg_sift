//! Live C-ABI replacement for `src/agg/two/hash.c` (945 LOC) — core `TwoHash`
//! state, build, bucket indexing, probing, iteration, and accessors.

pub(crate) use crate::agg::exec::spill::set::sift_spill_nparts;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg::exec::common::{alloc_pg_bytes, realloc_pg_bytes};
use crate::c_host::{sift_host_check_interrupts, sift_host_free};

pub(crate) const TWO_HASH_MAX_LEVEL: u32 = 4;
pub(crate) use crate::agg::exec::consts::SIFT_SPILL_MIN_PARTS;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct HashRow {
    pub(crate) tuple: *mut c_void,
    pub(crate) hash: u64,
    pub(crate) matched: bool,
    pub(crate) next: i64,
    pub(crate) key: *mut u64,
    pub(crate) isnull: *mut bool,
}

/// Opaque PG-context-allocated `TwoHash`.
#[repr(C)]
#[derive(Debug)]
pub struct CTwoHash {
    pub(crate) nkeys: i32,
    pub(crate) pg_keys: *mut c_void,
    pub(crate) coll: *mut u32,
    pub(crate) null_safe: *mut bool,
    pub(crate) key_len: *mut i16,
    pub(crate) key_byval: *mut bool,
    pub(crate) spine_typid: *mut u32,
    pub(crate) cell_len: *mut i16,
    pub(crate) cell_byval: *mut bool,
    pub(crate) left: bool,
    pub(crate) allow_spill: bool,
    pub(crate) unique_keys: bool,
    pub(crate) has_match: bool,
    pub(crate) slot: *mut c_void,
    pub(crate) row: *mut HashRow,
    pub(crate) nrows: i64,
    pub(crate) bytes: usize,
    pub(crate) budget: u64,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) rows_cx: *mut HostMemCtx,
    pub(crate) eval_cx: *mut HostMemCtx,
    pub(crate) probe_cx: *mut HostMemCtx,
    pub(crate) spill: *mut c_void,
    pub(crate) cell_spill: *mut c_void,
    pub(crate) nparts: u32,
    pub(crate) buf: *mut u8,
    pub(crate) buf_cap: u32,
    pub(crate) cell_buf: *mut u8,
    pub(crate) cell_cap: u32,
    pub(crate) record: *mut u8,
    pub(crate) record_cap: usize,
    pub(crate) keys: *mut u64,
    pub(crate) key_nulls: *mut bool,
    pub(crate) bucket: *mut i64,
    pub(crate) mask: u64,
    pub(crate) probe: *mut u64,
    pub(crate) probe_null: *mut bool,
    pub(crate) probe_hash: u64,
    pub(crate) at: i64,
}

pub(crate) use crate::agg::exec::common::sift_r3_mcxt_reset;
pub(crate) use crate::agg::exec::leaf::{
    sift_r3_th_close_pg, sift_r3_th_eval_match, sift_r3_th_eval_spine_row,
    sift_r3_th_exec_proc_node, sift_r3_th_finish_eval, sift_r3_th_init_pg, sift_r3_th_plan_rows,
    sift_r3_th_probe_eval, sift_r3_th_put_cell_pg, sift_r3_th_row_equals_probe,
    sift_r3_th_save_row_in_rows_cx, sift_r3_th_spill_create, sift_r3_th_spill_row,
    sift_r3_th_spine_rows_eq, sift_r3_th_store_slot,
};

#[inline]
pub(crate) unsafe fn sift_spill_nparts_of(sp: *const c_void) -> u32 {
    unsafe { crate::agg::exec::abi::handles::sift_spill_nparts_of(sp.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_spill_part_records(sp: *const c_void, p: u32) -> u64 {
    unsafe { crate::agg::exec::abi::handles::sift_spill_part_records(sp.cast(), p) }
}
#[inline]
pub(crate) unsafe fn sift_spill_part_bytes(sp: *const c_void, p: u32) -> u64 {
    unsafe { crate::agg::exec::abi::handles::sift_spill_part_bytes(sp.cast(), p) }
}
#[inline]
pub(crate) unsafe fn sift_spill_free(sp: *mut c_void) {
    unsafe { crate::agg::exec::abi::handles::sift_spill_free(sp.cast()) };
}

#[inline]
pub(crate) fn two_spill_nparts(expect: u64, budget: u64) -> u32 {
    let n = sift_spill_nparts(expect, budget).max(SIFT_SPILL_MIN_PARTS as u32);
    let cap = u64::from(SIFT_SPILL_MIN_PARTS).max(budget / (2 * 8192)) as u32;
    n.min(cap)
}

pub(crate) unsafe fn build_buckets(h: &mut CTwoHash, err: *mut SiftErrBuf) -> SiftStatus {
    let nb = ((h.nrows.max(1) as u64) * 2).next_power_of_two();
    h.mask = nb - 1;
    h.unique_keys = true;
    // SAFETY: allocates bucket head array in `h.rows_cx` and chains rows.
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
                let mut eq = false;
                let st = sift_r3_th_spine_rows_eq(h, ri, h.row.add(j as usize), &mut eq, err);
                if !st.is_ok() {
                    return st;
                }
                if eq {
                    h.unique_keys = false;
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
    ps: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: creates spill set and writes all in-memory spine rows into it.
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
        let st = sift_r3_th_spill_create(h.cx, h.nparts, &mut h.spill, err);
        if !st.is_ok() {
            return st;
        }
        for i in 0..h.nrows {
            let st = sift_r3_th_spill_row(h, h.row.add(i as usize), err);
            if !st.is_ok() {
                return st;
            }
        }
        sift_r3_mcxt_reset(h.rows_cx);
        h.row = ptr::null_mut();
        h.nrows = 0;
        h.bytes = 0;
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_two_hash_new`.
///
/// # Safety
/// `dim`, `ps`, `econtext`, `out`, `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_two_hash_new(
    dim: *mut c_void,
    ps: *mut c_void,
    econtext: *mut c_void,
    cx: *mut HostMemCtx,
    allow_spill: bool,
    out: *mut *mut CTwoHash,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates `CTwoHash`, pulls spine tuples, spills or builds hash buckets.
    unsafe {
        let h_ptr = alloc_pg_bytes(cx, size_of::<CTwoHash>(), 8, true, err).cast::<CTwoHash>();
        if h_ptr.is_null() {
            return SiftStatus::ErrOom;
        }
        let h = &mut *h_ptr;
        h.allow_spill = allow_spill;
        h.cx = cx;
        let st = sift_r3_th_init_pg(dim, ps, econtext, cx, h_ptr, err);
        if !st.is_ok() {
            return st;
        }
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
            let st = sift_r3_th_exec_proc_node(ps, &mut slot, err);
            if !st.is_ok() {
                return st;
            }
            if slot.is_null() {
                break;
            }
            let st = sift_host_check_interrupts(err);
            if !st.is_ok() {
                return st;
            }
            let mut hash = 0u64;
            let mut tmp_tup = ptr::null_mut();
            let mut tlen = 0u32;
            let mut row_bytes = 0usize;
            let mut keep = false;
            let st = sift_r3_th_eval_spine_row(
                h_ptr,
                slot,
                &mut hash,
                &mut tmp_tup,
                &mut tlen,
                &mut row_bytes,
                &mut keep,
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
                let st = spill_begin(h, budget, ps, err);
                if !st.is_ok() {
                    sift_r3_th_finish_eval(h_ptr);
                    return st;
                }
            }
            if !h.spill.is_null() {
                let tmp_row = HashRow {
                    tuple: tmp_tup,
                    hash,
                    matched: false,
                    next: -1,
                    key: h.keys,
                    isnull: h.key_nulls,
                };
                let st = sift_r3_th_spill_row(h, &tmp_row, err);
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
                let st = sift_r3_th_save_row_in_rows_cx(h_ptr, tmp_tup, tlen, dst, err);
                sift_r3_th_finish_eval(h_ptr);
                if !st.is_ok() {
                    return st;
                }
                h.nrows += 1;
                h.bytes += row_bytes;
            }
        }
        if h.spill.is_null() {
            let st = build_buckets(h, err);
            if !st.is_ok() {
                return st;
            }
        }
        *out = h_ptr;
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_two_hash_probe`.
///
/// # Safety
/// `h_ptr`, `cell`, `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_two_hash_probe(
    h_ptr: *mut CTwoHash,
    cell: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: evaluates probe keys and positions `h.at` at bucket chain head.
    unsafe {
        let h = &mut *h_ptr;
        let mut can_match = false;
        let st = sift_r3_th_probe_eval(h_ptr, cell, &mut can_match, err);
        if !st.is_ok() {
            return st;
        }
        h.at = if h.nrows == 0 || !can_match {
            -1
        } else {
            *h.bucket.add((h.probe_hash & h.mask) as usize)
        };
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_two_hash_next`.
///
/// # Safety
/// `h_ptr`, `slot_out`, `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_two_hash_next(
    h_ptr: *mut CTwoHash,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: walks probe chain, checking key equality and optional match qual.
    unsafe {
        let h = &mut *h_ptr;
        while h.at >= 0 {
            let idx = h.at as usize;
            let r = h.row.add(idx);
            h.at = (*r).next;
            let mut eq = false;
            let st = sift_r3_th_row_equals_probe(h_ptr, r, &mut eq, err);
            if !st.is_ok() {
                return st;
            }
            if !eq {
                continue;
            }
            let mut matched = false;
            let st = sift_r3_th_eval_match(h_ptr, (*r).tuple, &mut matched, err);
            if !st.is_ok() {
                return st;
            }
            if !matched {
                continue;
            }
            (*r).matched = true;
            *slot_out = h.slot;
            return SiftStatus::Ok;
        }
        *slot_out = ptr::null_mut();
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_two_hash_collect`.
///
/// # Safety
/// `h_ptr`, `rows`, `n_io`, `cap_io`, `found_out`, `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_two_hash_collect(
    h_ptr: *mut CTwoHash,
    rows: *mut *mut i64,
    n_io: *mut u32,
    cap_io: *mut u32,
    cx: *mut HostMemCtx,
    found_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: collects all matching spine row indices for current probe.
    unsafe {
        let h = &mut *h_ptr;
        let mut found = 0u32;
        while h.at >= 0 {
            let idx = h.at;
            let r = h.row.add(idx as usize);
            h.at = (*r).next;
            let mut eq = false;
            let st = sift_r3_th_row_equals_probe(h_ptr, r, &mut eq, err);
            if !st.is_ok() {
                return st;
            }
            if !eq {
                continue;
            }
            if h.has_match {
                let mut matched = false;
                let st = sift_r3_th_eval_match(h_ptr, (*r).tuple, &mut matched, err);
                if !st.is_ok() {
                    return st;
                }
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

/// Pure accessors for `TwoHash`.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_hash_left(h: *const CTwoHash) -> bool {
    // SAFETY: `h` is valid.
    unsafe { (*h).left }
}

/// Returns whether `TwoHash` spilled to disk.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_hash_spilled(h: *const CTwoHash) -> bool {
    // SAFETY: `h` is valid.
    unsafe { !(*h).spill.is_null() }
}

/// Returns whether all in-memory spine keys are unique.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_hash_unique_keys(h: *const CTwoHash) -> bool {
    // SAFETY: `h` is valid.
    unsafe { (*h).spill.is_null() && (*h).unique_keys }
}

/// Returns whether `TwoHash` has an extra join match qual.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_hash_has_match(h: *const CTwoHash) -> bool {
    // SAFETY: `h` is valid.
    unsafe { (*h).has_match }
}

/// Returns number of buffered spine rows.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_hash_nrows(h: *const CTwoHash) -> i64 {
    // SAFETY: `h` is valid.
    unsafe { (*h).nrows }
}

/// Returns number of join key columns.
///
/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_hash_nkeys(h: *const CTwoHash) -> i32 {
    // SAFETY: `h` is valid.
    unsafe { (*h).nkeys }
}

/// Returns whether join key `k` is null-safe (`IS NOT DISTINCT FROM`).
///
/// # Safety
/// `h` must be valid and `k < nkeys`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_hash_null_safe(h: *const CTwoHash, k: i32) -> bool {
    // SAFETY: `k < h.nkeys`.
    unsafe { *(*h).null_safe.add(k as usize) }
}

/// Returns spine key type OID for key `k`.
///
/// # Safety
/// `h` must be valid and `k < nkeys`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_hash_spine_typid(h: *const CTwoHash, k: i32) -> u32 {
    // SAFETY: `k < h.nkeys`.
    unsafe { *(*h).spine_typid.add(k as usize) }
}

/// Returns collation OID for key `k`.
///
/// # Safety
/// `h` must be valid and `k < nkeys`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_hash_collid(h: *const CTwoHash, k: i32) -> u32 {
    // SAFETY: `k < h.nkeys`.
    unsafe { *(*h).coll.add(k as usize) }
}

/// Marks spine row `idx` as matched.
///
/// # Safety
/// `h` must be valid and `idx < nrows`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_hash_mark_matched(h: *mut CTwoHash, idx: i64) {
    // SAFETY: `idx < h.nrows`.
    unsafe { (*(*h).row.add(idx as usize)).matched = true };
}

/// Marks `row` matched and stores its tuple in `h.slot`.
///
/// # Safety
/// `h` must be valid and `row < nrows`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_hash_slot_at(h: *mut CTwoHash, row: i64) -> *mut c_void {
    // SAFETY: `row < h.nrows`.
    unsafe {
        let r = (*h).row.add(row as usize);
        (*r).matched = true;
        sift_r3_th_store_slot(h, (*r).tuple)
    }
}

/// Returns the next unmatched spine row tuple slot, or null.
///
/// # Safety
/// `h_ptr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_hash_unmatched(h_ptr: *mut CTwoHash) -> *mut c_void {
    // SAFETY: advances `h.at` over unmatched rows.
    unsafe {
        let h = &mut *h_ptr;
        h.at += 1;
        while h.at < h.nrows {
            let r = h.row.add(h.at as usize);
            if !(*r).matched {
                return sift_r3_th_store_slot(h_ptr, (*r).tuple);
            }
            h.at += 1;
        }
        ptr::null_mut()
    }
}

/// Returns tuple slot and optional key/null arrays for row `idx`.
///
/// # Safety
/// `h` must be valid and `idx < nrows`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_hash_row_at(
    h: *mut CTwoHash,
    idx: i64,
    keys_out: *mut *const u64,
    nulls_out: *mut *const bool,
) -> *mut c_void {
    // SAFETY: `idx < h.nrows`.
    unsafe {
        let r = &*(*h).row.add(idx as usize);
        if !keys_out.is_null() {
            *keys_out = r.key;
        }
        if !nulls_out.is_null() {
            *nulls_out = r.isnull;
        }
        sift_r3_th_store_slot(h, r.tuple)
    }
}

/// Closes `TwoHash` and frees all spill sets, scratch buffers, and contexts.
///
/// # Safety
/// `h_ptr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_hash_close(h_ptr: *mut CTwoHash) {
    // SAFETY: frees spill sets, buffers, and delegates PG slot/context teardown.
    unsafe {
        let h = &mut *h_ptr;
        if !h.spill.is_null() {
            sift_spill_free(h.spill);
        }
        if !h.cell_spill.is_null() {
            sift_spill_free(h.cell_spill);
        }
        if !h.buf.is_null() {
            sift_host_free(h.buf.cast());
        }
        if !h.cell_buf.is_null() {
            sift_host_free(h.cell_buf.cast());
        }
        if !h.record.is_null() {
            sift_host_free(h.record.cast());
        }
        sift_r3_th_close_pg(h_ptr);
    }
}
