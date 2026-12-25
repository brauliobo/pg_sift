use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_manifest::bounds::SIFT_BOUND_BYTES;
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::col_delta_types::{
    CSiftColDeltaStage, CSiftStageColDelta, SIFT_CDENT_FLAG_SUBXID, hdr_tid,
};
use crate::ffi_guard;

use super::super::{
    SIFT_FIB64, err_from_buf_u32, internal_err, r3_alloc, r3_realloc, sift_r3_current_mcxt,
    sift_r3_gen_mcxt_create_try, sift_r3_mcxt_delete, sift_r3_mcxt_reset, sift_r3_pfree,
    sift_r3_top_xact_mcxt,
};
use super::*;

/* ---- per-transaction stage ---- */

#[inline]
const fn part_slot_of(part_id: u64, mask: u32) -> u32 {
    ((part_id.wrapping_mul(SIFT_FIB64) >> 32) as u32) & mask
}

fn part_slot_idx(tab: &[CSiftCdPartBytes], part_id: u64) -> usize {
    let mask = (tab.len() - 1) as u32;
    let mut p = part_slot_of(part_id, mask) as usize;
    loop {
        let e = &tab[p];
        if !e.used || e.part_id == part_id {
            return p;
        }
        p = (p + 1) & (mask as usize);
    }
}

unsafe fn grow_open_hash_table<T: Copy>(
    old_ptr: *mut T,
    old_cap: u32,
    new_cap: u32,
    mut insert: impl FnMut(&mut [T], T),
) -> Result<*mut T, SiftError> {
    // SAFETY: allocates zeroed table in TopTransactionContext and rehashes valid `old_ptr[0..old_cap]`.
    unsafe {
        let p: *mut T = r3_alloc(
            sift_r3_top_xact_mcxt(),
            (new_cap as usize) * size_of::<T>(),
            true,
            false,
        )?
        .cast();
        let dst = slice::from_raw_parts_mut(p, new_cap as usize);
        if !old_ptr.is_null() {
            for &entry in slice::from_raw_parts(old_ptr, old_cap as usize) {
                insert(dst, entry);
            }
            sift_r3_pfree(old_ptr.cast());
        }
        Ok(p)
    }
}

unsafe fn part_bytes_grow(st: &mut CSiftColDeltaStage) -> Result<(), SiftError> {
    let cap = (st.part_bytes_cap * 2).max(16);
    // SAFETY: rehashes `st.part_bytes_tab` into fresh `cap`-slot table.
    let tab = unsafe {
        grow_open_hash_table(
            st.part_bytes_tab.cast::<CSiftCdPartBytes>(),
            st.part_bytes_cap,
            cap,
            |dst, e| {
                if e.used {
                    let idx = part_slot_idx(dst, e.part_id);
                    dst[idx] = e;
                }
            },
        )?
    };
    st.part_bytes_tab = tab.cast();
    st.part_bytes_cap = cap;
    Ok(())
}

unsafe fn stage_book_inner(
    st: &mut CSiftColDeltaStage,
    it: &CSiftStageColDelta,
    bytes: i64,
    items: c_int,
) -> Result<(), SiftError> {
    if (st.part_bytes_n + 1) * 2 > st.part_bytes_cap {
        // SAFETY: grows open-addressing table safely.
        unsafe { part_bytes_grow(st)? };
    }
    // SAFETY: table has capacity >= 16 and load <= 0.5.
    let tab = unsafe {
        slice::from_raw_parts_mut(
            st.part_bytes_tab.cast::<CSiftCdPartBytes>(),
            st.part_bytes_cap as usize,
        )
    };
    let idx = part_slot_idx(tab, it.part_id);
    let ent = &mut tab[idx];
    if !ent.used {
        ent.used = true;
        ent.part_id = it.part_id;
        st.part_bytes_n += 1;
    }
    if bytes < 0 && ent.bytes < bytes.unsigned_abs() {
        return Err(internal_err(format!(
            "the books of a column delta stage hold fewer bytes for partition {} than a record leaving it",
            it.part_id
        )));
    }
    ent.bytes = ent.bytes.wrapping_add(bytes as u64);
    st.bytes = st.bytes.wrapping_add(bytes as u64);
    if it.subxid != TOP_SUBTRANSACTION_ID {
        st.sub_items += items;
    }
    Ok(())
}

/// FFI entrypoint for `sift_col_delta_stage_book`.
///
/// # Safety
/// `st` and `it` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_col_delta_stage_book(
    st: *mut CSiftColDeltaStage,
    it: *const CSiftStageColDelta,
    bytes: i64,
    items: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { stage_book_inner(&mut *st, &*it, bytes, items) }
    })
}

#[inline]
fn tid_slot_idx(tab: &[u64], tid: u64) -> usize {
    let mask = tab.len() - 1;
    let mut i = ((tid.wrapping_mul(SIFT_FIB64) >> 40) as usize) & mask;
    loop {
        let v = tab[i];
        if v == 0 || v == tid + 1 {
            return i;
        }
        i = (i + 1) & mask;
    }
}

unsafe fn tids_add(st: &mut CSiftColDeltaStage, tid: u64) -> Result<(), SiftError> {
    if (st.tids_n + 1) * 2 > st.tids_cap {
        let cap = (st.tids_cap * 2).max(64);
        // SAFETY: rehashes `st.tids` into fresh `cap`-slot table.
        st.tids = unsafe {
            grow_open_hash_table(st.tids, st.tids_cap, cap, |dst, v| {
                if v != 0 {
                    let slot = tid_slot_idx(dst, v - 1);
                    dst[slot] = v;
                }
            })?
        };
        st.tids_cap = cap;
    }
    // SAFETY: `st.tids` has capacity `st.tids_cap` and load <= 0.5.
    let tids = unsafe { slice::from_raw_parts_mut(st.tids, st.tids_cap as usize) };
    let i = tid_slot_idx(tids, tid);
    if tids[i] == 0 {
        st.tids_n += 1;
    }
    tids[i] = tid + 1;
    Ok(())
}

/// Direct C-ABI export replacing `sift_col_delta_stage_holds_in`.
///
/// # Safety
/// `stage` must point to a valid `CSiftColDeltaStage`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_stage_holds_in(
    stage: *const c_void,
    lo: u64,
    hi: u64,
) -> bool {
    // SAFETY: caller provides a valid `CSiftColDeltaStage`.
    let st = unsafe { &*stage.cast::<CSiftColDeltaStage>() };
    if st.flushing || st.tids_n == 0 || lo > hi {
        return false;
    }
    // SAFETY: `st.tids` holds `st.tids_cap` valid u64 slots.
    let tids = unsafe { slice::from_raw_parts(st.tids, st.tids_cap as usize) };
    if hi - lo >= u64::from(st.tids_n) {
        return tids.iter().any(|&v| v != 0 && v > lo && v - 1 <= hi);
    }
    let mut tid = lo;
    loop {
        if tids[tid_slot_idx(tids, tid)] != 0 {
            return true;
        }
        if tid == hi {
            return false;
        }
        tid += 1;
    }
}

unsafe fn stage_add_inner(
    st: &mut CSiftColDeltaStage,
    part_id: u64,
    key_lo: *const u8,
    subxid: u32,
    rec: *const u8,
) -> Result<*mut CSiftStageColDelta, SiftError> {
    let mut h = SiftColDeltaEntryHdr::default();
    // SAFETY: `rec` holds a valid record.
    unsafe {
        ptr::copy_nonoverlapping(
            rec,
            (&raw mut h).cast::<u8>(),
            size_of::<SiftColDeltaEntryHdr>(),
        );
    }
    if st.n == st.cap {
        st.cap = (st.cap * 2).max(16);
        let bytes = (st.cap as usize) * size_of::<CSiftStageColDelta>();
        st.items = if st.items.is_null() {
            // SAFETY: allocates in TopTransactionContext.
            unsafe { r3_alloc(sift_r3_top_xact_mcxt(), bytes, false, false)?.cast() }
        } else {
            // SAFETY: reallocates existing array.
            unsafe { r3_realloc(st.items.cast(), bytes, false)?.cast() }
        };
    }
    // SAFETY: `st.n < st.cap`.
    let it_ptr = unsafe { st.items.add(st.n as usize) };
    st.n += 1;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let it = unsafe { &mut *it_ptr };
    it.part_id = part_id;
    it.manifest_gen = 0;
    it.anchor_tid = hdr_tid(&h);
    // SAFETY: `key_lo` has `SIFT_BOUND_BYTES` readable bytes.
    unsafe {
        ptr::copy_nonoverlapping(key_lo, it.key_lo.as_mut_ptr(), SIFT_BOUND_BYTES);
    }
    it.subxid = subxid;
    if st.records.is_null() {
        let mut eb = SiftErrBuf::default();
        // SAFETY: creates PG GenerationContext under TopTransactionContext.
        let rcx = unsafe {
            sift_r3_gen_mcxt_create_try(
                sift_r3_top_xact_mcxt(),
                c"sift staged column delta records".as_ptr(),
                &mut eb,
            )
        };
        if rcx.is_null() {
            return Err(err_from_buf_u32(eb.status, &eb));
        }
        st.records = rcx;
    }
    // SAFETY: allocates record copy in `st.records`.
    let rbuf = unsafe { r3_alloc(st.records, h.rec_bytes as usize, false, false)? };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::copy_nonoverlapping(rec, rbuf, h.rec_bytes as usize);
    }
    it.rec = rbuf;
    // SAFETY: updates tid set and bookkeeping.
    unsafe {
        tids_add(st, hdr_tid(&h))?;
        stage_book_inner(st, &*it_ptr, i64::from(h.rec_bytes), 1)?;
    }
    Ok(it_ptr)
}

/// FFI entrypoint for `sift_col_delta_stage_add`.
///
/// # Safety
/// All pointers must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_col_delta_stage_add(
    st: *mut CSiftColDeltaStage,
    part_id: u64,
    key_lo: *const u8,
    subxid: u32,
    rec: *const u8,
    out_it: *mut *mut CSiftStageColDelta,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let p = unsafe { stage_add_inner(&mut *st, part_id, key_lo, subxid, rec)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_it = p };
        Ok(())
    })
}

unsafe fn stage_release_inner(st: &mut CSiftColDeltaStage, i: c_int) -> Result<(), SiftError> {
    // SAFETY: `0 <= i < st.n`.
    let it_ptr = unsafe { st.items.add(i as usize) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let it = unsafe { &mut *it_ptr };
    let mut h = SiftColDeltaEntryHdr::default();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::copy_nonoverlapping(
            it.rec,
            (&raw mut h).cast::<u8>(),
            size_of::<SiftColDeltaEntryHdr>(),
        );
    }
    let rec_ptr = it.rec;
    let it_copy = *it;
    // SAFETY: updates books and frees record.
    unsafe { stage_book_inner(st, &it_copy, -i64::from(h.rec_bytes), -1)? };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_pfree(rec_ptr.cast()) };
    it.rec = ptr::null_mut();
    Ok(())
}

/// FFI entrypoint for `sift_col_delta_stage_release`.
///
/// # Safety
/// `st` must be valid with `0 <= i < st.n`; `err` valid or null.
pub unsafe extern "C" fn sift_rs_col_delta_stage_release(
    st: *mut CSiftColDeltaStage,
    i: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid stage and index.
        unsafe { stage_release_inner(&mut *st, i) }
    })
}

/// FFI entrypoint for `sift_col_delta_stage_drop_sub`.
///
/// # Safety
/// `st` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_col_delta_stage_drop_sub(
    st: *mut CSiftColDeltaStage,
    sub: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid stage.
        let stage = unsafe { &mut *st };
        if stage.sub_items <= 0 {
            return Ok(());
        }
        let mut i = stage.n;
        while i > 0 {
            // SAFETY: `i - 1 < stage.n`.
            let it = unsafe { &*stage.items.add((i - 1) as usize) };
            if !(it.rec.is_null() || it.subxid == sub) {
                break;
            }
            i -= 1;
        }
        for k in i..stage.n {
            // SAFETY: `k < stage.n`.
            let it = unsafe { &*stage.items.add(k as usize) };
            if !it.rec.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { stage_release_inner(stage, k)? };
            }
        }
        stage.n = i;
        if !stage.tids.is_null() {
            stage.tids_n = 0;
            // SAFETY: `stage.tids` has `stage.tids_cap` u64 entries.
            unsafe { ptr::write_bytes(stage.tids, 0, stage.tids_cap as usize) };
            for k in 0..stage.n {
                // SAFETY: `k < stage.n`.
                let it = unsafe { &*stage.items.add(k as usize) };
                if !it.rec.is_null() {
                    let mut h = SiftColDeltaEntryHdr::default();
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            it.rec,
                            (&raw mut h).cast::<u8>(),
                            size_of::<SiftColDeltaEntryHdr>(),
                        );
                        tids_add(stage, hdr_tid(&h))?;
                    }
                }
            }
        }
        Ok(())
    })
}

/// Direct C-ABI export replacing `sift_col_delta_stage_promote_sub`.
///
/// # Safety
/// `st` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_stage_promote_sub(
    st: *mut CSiftColDeltaStage,
    sub: u32,
    parent: u32,
) {
    // SAFETY: caller provides valid stage with `items[0..n]`.
    let (stage, items) = unsafe {
        let stage = &mut *st;
        if stage.sub_items == 0 || stage.n <= 0 {
            return;
        }
        let items = slice::from_raw_parts_mut(stage.items, stage.n as usize);
        (stage, items)
    };
    for it in items.iter_mut().rev() {
        if !(it.rec.is_null() || it.subxid == sub) {
            break;
        }
        if !it.rec.is_null() {
            it.subxid = parent;
            if parent == TOP_SUBTRANSACTION_ID {
                stage.sub_items -= 1;
            }
        }
    }
}

/// Direct C-ABI export replacing `sift_col_delta_stage_normalize_top`.
///
/// # Safety
/// `st` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_stage_normalize_top(
    st: *mut CSiftColDeltaStage,
    top_xid: u32,
) {
    // SAFETY: caller provides valid stage with `items[0..n]`.
    let items = unsafe {
        let stage = &*st;
        if stage.n <= 0 {
            return;
        }
        slice::from_raw_parts(stage.items, stage.n as usize)
    };
    for it in items {
        if it.rec.is_null() {
            continue;
        }
        let mut h = SiftColDeltaEntryHdr::default();
        // SAFETY: `it.rec` holds a valid writable `SiftColDeltaEntryHdr`.
        unsafe {
            ptr::copy_nonoverlapping(
                it.rec,
                (&raw mut h).cast::<u8>(),
                size_of::<SiftColDeltaEntryHdr>(),
            );
            h.xmin = top_xid;
            h.flags &= !SIFT_CDENT_FLAG_SUBXID;
            ptr::copy_nonoverlapping(
                (&raw const h).cast::<u8>(),
                it.rec,
                size_of::<SiftColDeltaEntryHdr>(),
            );
        }
    }
}

/// Direct C-ABI export replacing `sift_col_delta_stage_part_bytes`.
///
/// # Safety
/// `st` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_stage_part_bytes(
    st: *const CSiftColDeltaStage,
    part_id: u64,
) -> u64 {
    // SAFETY: caller provides valid stage with `part_bytes_tab[0..part_bytes_cap]`.
    let tab = unsafe {
        let stage = &*st;
        if stage.part_bytes_cap == 0 {
            return 0;
        }
        slice::from_raw_parts(
            stage.part_bytes_tab.cast::<CSiftCdPartBytes>(),
            stage.part_bytes_cap as usize,
        )
    };
    let ent = &tab[part_slot_idx(tab, part_id)];
    if ent.used { ent.bytes } else { 0 }
}

/// FFI entrypoint for `sift_col_delta_stage_by_part`.
///
/// # Safety
/// `st`, `nlive`, `out_ord` must be valid; `err` valid or null.
pub(crate) unsafe extern "C" fn sift_rs_col_delta_stage_by_part(
    st: *const CSiftColDeltaStage,
    pressure: bool,
    nlive: *mut c_int,
    out_ord: *mut *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let stage = unsafe { &*st };
        let cap = (stage.n.max(1) as usize) * size_of::<c_int>();
        let ord: *mut c_int =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { r3_alloc(sift_r3_current_mcxt(), cap, false, false)?.cast() };
        let mut live = 0usize;
        let mut largest = 0u64;
        for i in 0..stage.n {
            // SAFETY: `i < stage.n`.
            let it = unsafe { &*stage.items.add(i as usize) };
            let bytes = if pressure {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_col_delta_stage_part_bytes(st, it.part_id) }
            } else {
                0
            };
            if it.rec.is_null() {
                continue;
            }
            if bytes > largest {
                live = 0;
                largest = bytes;
            }
            if bytes == largest {
                // SAFETY: `live < stage.n`.
                unsafe { *ord.add(live) = i };
                live += 1;
            }
        }
        // SAFETY: `ord[0..live]` is initialized.
        let ord_slice = unsafe { slice::from_raw_parts_mut(ord, live) };
        ord_slice.sort_by(|&a, &b| {
            // SAFETY: `a` and `b` are valid indices in `0..stage.n`.
            let ia = unsafe { (*stage.items.add(a as usize)).part_id };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let ib = unsafe { (*stage.items.add(b as usize)).part_id };
            ia.cmp(&ib).then_with(|| a.cmp(&b))
        });
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *nlive = live as c_int;
            *out_ord = ord;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_col_delta_stage_compact`.
///
/// # Safety
/// `st` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_col_delta_stage_compact(
    st: *mut CSiftColDeltaStage,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid stage.
        let stage = unsafe { &mut *st };
        let records: *mut HostMemCtx = stage.records;
        let n = stage.n;
        stage.n = 0;
        stage.sub_items = 0;
        stage.tids_n = 0;
        stage.part_bytes_n = 0;
        if !stage.tids.is_null() {
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::write_bytes(stage.tids, 0, stage.tids_cap as usize) };
        }
        if !stage.part_bytes_tab.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::write_bytes(
                    stage.part_bytes_tab.cast::<CSiftCdPartBytes>(),
                    0,
                    stage.part_bytes_cap as usize,
                );
            }
        }
        if stage.bytes == 0 {
            if !records.is_null() {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_mcxt_reset(records) };
            }
            return Ok(());
        }
        stage.bytes = 0;
        stage.records = ptr::null_mut();
        for i in 0..n as usize {
            // SAFETY: `i < n <= stage.cap`.
            let it = unsafe { *stage.items.add(i) };
            if !it.rec.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let d = unsafe {
                    stage_add_inner(stage, it.part_id, it.key_lo.as_ptr(), it.subxid, it.rec)?
                };
                // SAFETY: `d` is valid pointer returned by `stage_add_inner`.
                unsafe {
                    (*d).anchor_tid = it.anchor_tid;
                    (*d).manifest_gen = it.manifest_gen;
                }
            }
        }
        if !records.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_mcxt_delete(records) };
        }
        Ok(())
    })
}

/// Direct C-ABI export replacing `sift_col_delta_stage_free`.
///
/// # Safety
/// `st` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_stage_free(st: *mut CSiftColDeltaStage) {
    // SAFETY: caller provides valid stage.
    let stage = unsafe { &mut *st };
    if !stage.records.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_mcxt_delete(stage.records) };
    }
    if !stage.items.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_pfree(stage.items.cast()) };
    }
    if !stage.part_bytes_tab.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_pfree(stage.part_bytes_tab) };
    }
    if !stage.tids.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_pfree(stage.tids.cast()) };
    }
    // SAFETY: zero entire struct.
    unsafe { ptr::write_bytes(st, 0, 1) };
}
