//! Live C-ABI exports for `src/agg/distinct/fused_spill.h`, replacing
//! `src/agg/distinct/fused_spill.c` (499 LOC).
//!
//! Pure Rust partitioned incremental spill for fused COUNT(DISTINCT) arms with
//! bounded hash-merge and fallback sort-merge (zero PG callbacks inside Rust).

use crate::agg::exec::spill::set::{
    sift_rs_spill_create, sift_rs_spill_drop, sift_rs_spill_drop_part, sift_rs_spill_flush,
    sift_rs_spill_mem_bytes, sift_rs_spill_nparts_of, sift_rs_spill_part_records,
    sift_rs_spill_put, sift_rs_spill_rewind, sift_rs_spill_total_bytes,
    sift_rs_spill_total_records,
};
use crate::agg2_planner_ffi::host_spill::SIFT_SPILL_MAX_PARTS;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::hash::fmix64;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::c_host::sift_host_hash_bytes_ext;
use crate::r3_apc_ffi::bsort::{
    CSiftBlockSort, sift_bsort_bytes_cmp, sift_rs_bsort_begin_raw, sift_rs_bsort_finish,
    sift_rs_bsort_put_bytes,
};

use crate::agg::exec::{abi::agg::CSiftAggBudget, consts::SIFT_AMEM_COUNT};

const FS_MIN_BUDGET: u64 = 32 * 1024;
const SIFT_AMEM_SPILL: usize = 5;
const FS_REC_HDR: usize = 16;

type GroupHashFn = unsafe extern "C" fn(*const u8) -> u64;
type KeyEqualSafeFn = unsafe extern "C" fn(
    *mut c_void,
    *const u8,
    u32,
    *const u8,
    u32,
    *mut bool,
    *mut SiftErrBuf,
) -> SiftStatus;

#[inline]
fn fs_nparts(budget: u64) -> u32 {
    let mut n = if budget <= 64 * 1024 { 2u32 } else { 4u32 };
    while n < SIFT_SPILL_MAX_PARTS
        && (u64::from(n) * 2 * 8192 + u64::from((n * 2).min(4)) * 8200) * 2 <= budget
    {
        n <<= 1;
    }
    n
}

#[inline]
const fn spill_part_of(hash: u64, nparts: u32) -> u32 {
    ((hash >> 32) as u32) & (nparts - 1)
}

#[inline]
fn read_u64_ne(b: &[u8]) -> u64 {
    u64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

#[inline]
fn read_u64_be(b: &[u8]) -> u64 {
    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

#[derive(Clone, Debug)]
struct MergeRec {
    hash: u64,
    val: u64,
    mask: u64,
    gkey: Vec<u8>,
}

/// One emitted `(gkey_with_plen, mask)` entry ready for the C shell to pass to `emit`.
#[derive(Debug)]
struct PendingEmit {
    gkey: Vec<u8>,
    mask: u64,
}

/// Pure Rust `SiftFusedSpill` state.
#[derive(Debug)]
pub struct RsFusedSpill {
    cx: *mut HostMemCtx,
    spill: *mut c_void,
    exec_budget: *mut CSiftAggBudget,
    reserved: u64,
    group_hash: Option<GroupHashFn>,
    equal_fn: Option<KeyEqualSafeFn>,
    equal_arg: *mut c_void,
    scratch: Vec<u8>,
    spilled_records: u64,
    spilled_bytes: u64,
    passes: u64,
    peak_bytes: u64,
    finished: bool,
    emits: Vec<PendingEmit>,
    emit_pos: usize,
}

impl Drop for RsFusedSpill {
    fn drop(&mut self) {
        if !self.spill.is_null() {
            // SAFETY: drops owned `RsSpillSet`.
            unsafe { sift_rs_spill_drop(self.spill) };
            self.spill = ptr::null_mut();
        }
        if !self.exec_budget.is_null() && self.reserved > 0 {
            // SAFETY: releases tracked spill reservation.
            unsafe {
                let b = &mut *self.exec_budget;
                let rel = self.reserved;
                b.comp_cur[SIFT_AMEM_SPILL] = b.comp_cur[SIFT_AMEM_SPILL].saturating_sub(rel);
                b.reserved = b.reserved.saturating_sub(rel);
            }
            self.reserved = 0;
        }
        let _ = SIFT_AMEM_COUNT;
    }
}

impl RsFusedSpill {
    #[inline]
    fn mem_bytes(&self) -> u64 {
        let spill_b = if self.spill.is_null() {
            0
        } else {
            // SAFETY: `self.spill` is valid.
            unsafe { sift_rs_spill_mem_bytes(self.spill) }
        };
        (size_of::<Self>() as u64) + spill_b + (self.scratch.capacity() as u64)
    }

    fn sync_budget(&mut self, extra: u64) {
        let mem = self.mem_bytes() + extra;
        if mem > self.peak_bytes {
            self.peak_bytes = mem;
        }
        if !self.exec_budget.is_null() {
            // SAFETY: `self.exec_budget` is a valid `CSiftAggBudget *`.
            let b = unsafe { &mut *self.exec_budget };
            if mem > self.reserved {
                let add = mem - self.reserved;
                b.comp_cur[SIFT_AMEM_SPILL] = b.comp_cur[SIFT_AMEM_SPILL].wrapping_add(add);
                b.reserved = b.reserved.wrapping_add(add);
                if b.comp_cur[SIFT_AMEM_SPILL] > b.comp_peak[SIFT_AMEM_SPILL] {
                    b.comp_peak[SIFT_AMEM_SPILL] = b.comp_cur[SIFT_AMEM_SPILL];
                }
                if b.reserved > b.peak_total {
                    b.peak_total = b.reserved;
                }
                self.reserved = mem;
            } else if mem < self.reserved {
                let sub = self.reserved - mem;
                b.comp_cur[SIFT_AMEM_SPILL] = b.comp_cur[SIFT_AMEM_SPILL].saturating_sub(sub);
                b.reserved = b.reserved.saturating_sub(sub);
                self.reserved = mem;
            }
        }
    }

    #[inline]
    fn group_hash_of(&self, gkey: &[u8]) -> u64 {
        if gkey.is_empty() {
            return 0;
        }
        if let Some(f) = self.group_hash {
            // SAFETY: `group_hash` is a pure read-only hash function (`group_dist_key_hash`).
            unsafe { f(gkey.as_ptr()) }
        } else {
            // SAFETY: calls PG `hash_bytes_extended`.
            unsafe { sift_host_hash_bytes_ext(gkey.as_ptr(), gkey.len(), 0) }
        }
    }

    #[inline]
    fn pair_hash(&self, gkey: &[u8], val: u64) -> u64 {
        let h = self.group_hash_of(gkey) ^ fmix64(val ^ 0x9e37_79b9_7f4a_7c15);
        fmix64(h)
    }

    fn gkey_equal(&self, a: &[u8], b: &[u8], err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
        crate::agg::exec::distinct::exports::key_equal_with(
            self.equal_fn,
            self.equal_arg,
            a,
            b,
            err,
        )
    }
}

/// Creates a `RsFusedSpill` handle (`sift_rs_fused_spill_create`).
///
/// # Safety
/// `cx` must be valid; `exec_budget`, `group_hash`, `equal_fn`, `equal_arg` may be null.
pub unsafe extern "C" fn sift_rs_fused_spill_create(
    cx: *mut HostMemCtx,
    budget: u64,
    exec_budget: *mut CSiftAggBudget,
    group_hash: Option<GroupHashFn>,
    equal_fn: Option<KeyEqualSafeFn>,
    equal_arg: *mut c_void,
) -> *mut c_void {
    let nparts = fs_nparts(budget.max(FS_MIN_BUDGET));
    // SAFETY: creates Rust-owned `RsSpillSet`.
    let spill = unsafe { sift_rs_spill_create(cx, nparts) };
    let mut fs = Box::new(RsFusedSpill {
        cx,
        spill,
        exec_budget,
        reserved: 0,
        group_hash,
        equal_fn,
        equal_arg,
        scratch: Vec::new(),
        spilled_records: 0,
        spilled_bytes: 0,
        passes: 0,
        peak_bytes: 0,
        finished: false,
        emits: Vec::new(),
        emit_pos: 0,
    });
    fs.sync_budget(0);
    Box::into_raw(fs).cast()
}

/// Drops a `RsFusedSpill` handle (`sift_rs_fused_spill_drop`).
///
/// # Safety
/// `p` must be null or returned by `sift_rs_fused_spill_create`.
pub unsafe extern "C" fn sift_rs_fused_spill_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<RsFusedSpill>()) });
    }
}

/// Drops a `RsFusedSpill` handle's Rust heap memory without touching PG `BufFile`s or `exec_budget`.
///
/// # Safety
/// `p` must be null or returned by `sift_rs_fused_spill_create`.
pub unsafe extern "C" fn sift_rs_fused_spill_drop_mem(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw`.
        let mut fs = unsafe { Box::from_raw(p.cast::<RsFusedSpill>()) };
        if !fs.spill.is_null() {
            // SAFETY: frees nested `RsSpillSet` Rust memory without closing PG `BufFile`s.
            unsafe { crate::agg::exec::spill::set::sift_rs_spill_drop_mem(fs.spill) };
            fs.spill = ptr::null_mut();
        }
        fs.exec_budget = ptr::null_mut();
        drop(fs);
    }
}

/// Spills one fused `(gkey, val, mask)` record (`sift_rs_fused_spill_put`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_fused_spill_put(
    p: *mut c_void,
    gkey_ptr: *const u8,
    gkey_len: u32,
    val: u64,
    mask: u64,
    check_int: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if mask == 0 {
        // SAFETY: `check_int` is writable.
        unsafe { *check_int = false };
        return SiftStatus::Ok;
    }
    // SAFETY: `p` is valid.
    let fs = unsafe { &mut *p.cast::<RsFusedSpill>() };
    let gkey = if gkey_len > 0 {
        // SAFETY: `gkey_ptr` covers `gkey_len`.
        unsafe { slice::from_raw_parts(gkey_ptr, gkey_len as usize) }
    } else {
        &[]
    };
    let h = fs.pair_hash(gkey, val);
    // SAFETY: `fs.spill` is valid.
    let nparts = unsafe { sift_rs_spill_nparts_of(fs.spill) };
    let part = spill_part_of(h, nparts);
    let rlen = FS_REC_HDR + gkey.len();
    fs.scratch.clear();
    fs.scratch.reserve(rlen.max(256));
    fs.scratch.extend_from_slice(&val.to_ne_bytes());
    fs.scratch.extend_from_slice(&mask.to_ne_bytes());
    fs.scratch.extend_from_slice(gkey);
    // SAFETY: writes record into `fs.spill`.
    let st = unsafe {
        sift_rs_spill_put(
            fs.spill,
            part,
            h,
            fs.scratch.as_ptr(),
            rlen as u32,
            check_int,
            err,
        )
    };
    if !st.is_ok() {
        return st;
    }
    fs.sync_budget(0);
    SiftStatus::Ok
}

/// Finishes partition `part` (flushing spill on `part == 0`), merges duplicate `(gkey, val)` masks,
/// and stages merged records into `fs.emits` (`sift_rs_fused_spill_finish_part`).
/// Returns `nparts` via `nparts_out` when `part == 0`.
///
/// # Safety
/// `p`, `nparts_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_fused_spill_finish_part(
    p: *mut c_void,
    part: u32,
    budget: u64,
    nparts_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is valid.
    let fs = unsafe { &mut *p.cast::<RsFusedSpill>() };
    fs.emits.clear();
    fs.emit_pos = 0;

    if part == 0 {
        if fs.finished {
            // SAFETY: `nparts_out` is writable.
            unsafe { *nparts_out = 0 };
            return SiftStatus::Ok;
        }
        fs.finished = true;
        // SAFETY: flushes all staging buffers.
        let st = unsafe { sift_rs_spill_flush(fs.spill, err) };
        if !st.is_ok() {
            return st;
        }
        fs.sync_budget(0);
        // SAFETY: reads totals from `fs.spill`.
        unsafe {
            *nparts_out = sift_rs_spill_nparts_of(fs.spill);
            fs.spilled_records = sift_rs_spill_total_records(fs.spill);
            fs.spilled_bytes = sift_rs_spill_total_bytes(fs.spill);
        }
    }

    // SAFETY: reads partition count and record count.
    let nparts = unsafe { sift_rs_spill_nparts_of(fs.spill) };
    if part >= nparts {
        // SAFETY: final cleanup after last partition.
        unsafe { sift_rs_spill_drop(fs.spill) };
        fs.spill = ptr::null_mut();
        fs.sync_budget(0);
        return SiftStatus::Ok;
    }
    // SAFETY: reads record count for `part`.
    let records = unsafe { sift_rs_spill_part_records(fs.spill, part) };
    if records == 0 {
        return SiftStatus::Ok;
    }
    let open_bufs = u64::from(nparts - part) * 8192;
    let room = if budget > open_bufs + FS_MIN_BUDGET {
        budget - open_bufs
    } else {
        FS_MIN_BUDGET
    };
    let lim = room.min(PG_MAX_ALLOC_SIZE as u64);

    // Rewind partition and hash-merge in bounded memory (or sort-merge on overflow).
    // SAFETY: rewinds `part`.
    let st = unsafe { sift_rs_spill_rewind(fs.spill, part, err) };
    if !st.is_ok() {
        return st;
    }

    let mut buf = crate::agg::exec::distinct::exports::SpillReadBuf::new();
    let mut cap = 256usize;
    let mut tab: Vec<Option<MergeRec>> = vec![None; cap];
    let mut nent = 0usize;
    let mut arena_bytes = 0u64;
    let mut overflow = false;

    loop {
        // SAFETY: reads next record from `part`.
        let (tag, rec) = match unsafe { buf.next_rec(fs.spill, part, err) } {
            Ok(Some(v)) => v,
            Ok(None) => break,
            Err(st) => return st,
        };
        let val = read_u64_ne(&rec[0..8]);
        let mask = read_u64_ne(&rec[8..16]);
        let gkey = &rec[FS_REC_HDR..];

        let mut slot = (tag as usize) & (cap - 1);
        let mut merged = false;
        while let Some(existing) = &mut tab[slot] {
            if existing.hash == tag && existing.val == val {
                match fs.gkey_equal(&existing.gkey, gkey, err) {
                    Ok(true) => {
                        existing.mask |= mask;
                        merged = true;
                        break;
                    }
                    Ok(false) => {}
                    Err(st) => return st,
                }
            }
            slot = (slot + 1) & (cap - 1);
        }
        if merged {
            continue;
        }

        if (nent + 1) * 10 > cap * 7 {
            let ncap = cap * 2;
            let next_bytes = (ncap as u64) * 40 + arena_bytes;
            if next_bytes > lim {
                overflow = true;
                break;
            }
            let mut ntab: Vec<Option<MergeRec>> = vec![None; ncap];
            for item in tab.into_iter().flatten() {
                let mut j = (item.hash as usize) & (ncap - 1);
                while ntab[j].is_some() {
                    j = (j + 1) & (ncap - 1);
                }
                ntab[j] = Some(item);
            }
            tab = ntab;
            cap = ncap;
            slot = (tag as usize) & (cap - 1);
            while tab[slot].is_some() {
                slot = (slot + 1) & (cap - 1);
            }
        }
        if (cap as u64) * 40 + arena_bytes + (gkey.len() as u64) > lim && nent > 0 {
            overflow = true;
            break;
        }
        arena_bytes += gkey.len() as u64;
        tab[slot] = Some(MergeRec {
            hash: tag,
            val,
            mask,
            gkey: gkey.to_vec(),
        });
        nent += 1;
    }

    if !overflow {
        fs.sync_budget((cap as u64) * 40 + arena_bytes);
        // SAFETY: drops completed partition.
        unsafe { sift_rs_spill_drop_part(fs.spill, part) };
        for item in tab.into_iter().flatten() {
            fs.emits.push(PendingEmit {
                gkey: item.gkey,
                mask: item.mask,
            });
        }
    } else {
        // Fallback: bounded external sort-merge by `(group_hash, val, gkey)`.
        drop(tab);
        // SAFETY: rewinds `part`.
        let st = unsafe { sift_rs_spill_rewind(fs.spill, part, err) };
        if !st.is_ok() {
            return st;
        }
        let mut sort_raw: *mut CSiftBlockSort = ptr::null_mut();
        // SAFETY: initializes bounded external sort over `fs.cx`.
        let st = unsafe {
            sift_rs_bsort_begin_raw(
                fs.cx.cast(),
                room.max(FS_MIN_BUDGET),
                -1,
                false,
                true,
                Some(sift_bsort_bytes_cmp),
                ptr::null_mut(),
                &mut sort_raw,
                err,
            )
        };
        if !st.is_ok() {
            return st;
        }
        let sort = crate::agg::exec::distinct::exports::BsortGuard(sort_raw);
        let mut scratch: Vec<u8> = Vec::new();
        loop {
            // SAFETY: reads next record.
            let rec = match unsafe { buf.next_rec(fs.spill, part, err) } {
                Ok(Some((_, r))) => r,
                Ok(None) => break,
                Err(st) => return st,
            };
            let val = u64::from_ne_bytes([
                rec[0], rec[1], rec[2], rec[3], rec[4], rec[5], rec[6], rec[7],
            ]);
            let gkey = &rec[FS_REC_HDR..];
            let gh = fs.group_hash_of(gkey);
            scratch.clear();
            scratch.extend_from_slice(&gh.to_be_bytes());
            scratch.extend_from_slice(&val.to_be_bytes());
            scratch.extend_from_slice(&rec[8..16]);
            scratch.extend_from_slice(gkey);
            // SAFETY: feeds packed record to active external `sort`.
            let st = unsafe {
                sift_rs_bsort_put_bytes(sort.0, scratch.as_ptr(), scratch.len() as u32, err)
            };
            if !st.is_ok() {
                return st;
            }
        }
        // SAFETY: drops completed partition.
        unsafe { sift_rs_spill_drop_part(fs.spill, part) };
        // SAFETY: finalizes external sort runs for reading.
        let st = unsafe { sift_rs_bsort_finish(sort.0, err) };
        if !st.is_ok() {
            return st;
        }
        let mut cur_key: Option<(u64, u64)> = None;
        let mut run_groups: Vec<(Vec<u8>, u64)> = Vec::new();
        loop {
            // SAFETY: reads next sorted record from active `sort`.
            let rec = match unsafe { sort.next_raw(err) } {
                Ok(Some(r)) => r,
                Ok(None) => break,
                Err(st) => return st,
            };
            let gh = read_u64_be(&rec[0..8]);
            let val = read_u64_be(&rec[8..16]);
            let mask = read_u64_ne(&rec[16..24]);
            let gkey = &rec[24..];
            if cur_key != Some((gh, val)) {
                for (gk, mk) in run_groups.drain(..) {
                    fs.emits.push(PendingEmit { gkey: gk, mask: mk });
                }
                cur_key = Some((gh, val));
            }
            let mut hit = false;
            for (eg, em) in &mut run_groups {
                match fs.gkey_equal(eg, gkey, err) {
                    Ok(true) => {
                        *em |= mask;
                        hit = true;
                        break;
                    }
                    Ok(false) => {}
                    Err(st) => return st,
                }
            }
            if !hit {
                run_groups.push((gkey.to_vec(), mask));
            }
        }
        for (gk, mk) in run_groups.drain(..) {
            fs.emits.push(PendingEmit { gkey: gk, mask: mk });
        }
        // SAFETY: reads total spilled bytes from active `sort`.
        fs.spilled_bytes += unsafe { sort.spilled_bytes() };
    }

    fs.passes += 1;
    fs.sync_budget(0);
    SiftStatus::Ok
}

/// Pops the next merged `(prefix, plen, mask)` entry from `fs` (`sift_rs_fused_spill_next_emit`).
///
/// # Safety
/// `p`, `prefix_out`, `plen_out`, and `mask_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_fused_spill_next_emit(
    p: *mut c_void,
    prefix_out: *mut *const u8,
    plen_out: *mut u32,
    mask_out: *mut u64,
) -> bool {
    // SAFETY: `p` is valid.
    let fs = unsafe { &mut *p.cast::<RsFusedSpill>() };
    if fs.emit_pos >= fs.emits.len() {
        return false;
    }
    let e = &fs.emits[fs.emit_pos];
    fs.emit_pos += 1;
    if e.gkey.is_empty() {
        // SAFETY: outputs are writable.
        unsafe {
            *prefix_out = ptr::null();
            *plen_out = 0;
            *mask_out = e.mask;
        }
    } else {
        let plen = u32::from_ne_bytes([e.gkey[0], e.gkey[1], e.gkey[2], e.gkey[3]]);
        // SAFETY: `e.gkey` starts with `[plen: u32][prefix: plen]`.
        unsafe {
            *prefix_out = e.gkey.as_ptr().add(4);
            *plen_out = plen;
            *mask_out = e.mask;
        }
    }
    true
}

/// Returns current memory bytes (`sift_rs_fused_spill_mem_bytes`).
///
/// # Safety
/// `p` must be null or a valid `RsFusedSpill` handle.
pub unsafe extern "C" fn sift_rs_fused_spill_mem_bytes(p: *const c_void) -> u64 {
    if p.is_null() {
        0
    } else {
        // SAFETY: `p` is valid.
        unsafe { (*p.cast::<RsFusedSpill>()).mem_bytes() }
    }
}

/// Accumulates spill stats (`sift_rs_fused_spill_stats`).
///
/// # Safety
/// `p` must be null or valid; non-null stat pointers must be writable.
pub unsafe extern "C" fn sift_rs_fused_spill_stats(
    p: *const c_void,
    records: *mut u64,
    bytes: *mut u64,
    passes: *mut u64,
    peak_bytes: *mut u64,
) {
    if p.is_null() {
        return;
    }
    // SAFETY: `p` is valid.
    let fs = unsafe { &*p.cast::<RsFusedSpill>() };
    // SAFETY: non-null stat pointers are writable.
    unsafe {
        if !records.is_null() {
            *records += fs.spilled_records;
        }
        if !bytes.is_null() {
            *bytes += fs.spilled_bytes;
        }
        if !passes.is_null() {
            *passes += fs.passes;
        }
        if !peak_bytes.is_null() && fs.peak_bytes > *peak_bytes {
            *peak_bytes = fs.peak_bytes;
        }
    }
}
