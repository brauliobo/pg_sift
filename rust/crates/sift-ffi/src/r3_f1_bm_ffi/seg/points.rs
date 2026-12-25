//! Format 1 segment point directory lookups (`src/col/f1/seg/points.c` part 1:
//! list reads, packed/open probing, row & TID lookups, verification check).

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::f1_point::{SiftCPackParC, sift_cpoint_hash};
use crate::am_table_ffi::host_helpers::{host_alloc, host_free, host_realloc};
use crate::r3_f1_bm_ffi::abi::{
    SIFT_CPOINT_DENSE, SIFT_CPOINT_EMPTY, SIFT_CPOINT_LIST, SIFT_CPOINT_SEG_ROWS,
    SIFT_CPOINT_TID_LIST, SIFT_CPOINT_TID_MAXOFF, sift_r3_mcxt_current,
};
use crate::r3_f1_bm_ffi::seg::seg_core::{seg_read_impl, sift_cseg_unit_of_sb};
use crate::r3_f1_bm_ffi::seg::seg_points_read::seg_points_read_impl;
use crate::r3_f1_bm_ffi::seg::{PointLeafC, SIFT_SB_SHIFT, SiftColSegmentC, TidAccC, seg_corrupt};

pub const SIFT_CPOINT_MAX_ROWS: u32 = 65_536;
pub const SIFT_CPOINT_CHUNK_MIN: c_int = 65;
pub const SIFT_CPOINT_CHUNK_FIRST: c_int = 32;
pub const SIFT_CPOINT_CHUNK_LAST: c_int = 4096;
pub const SIFT_CPOINT_CHUNK_ROWS: u64 = 16u64 << 20;

#[inline]
fn cpoint_pos(hash: u64, nslots: u32, exact: bool) -> u32 {
    if exact {
        (((hash >> 32) * u64::from(nslots)) >> 32) as u32
    } else {
        ((hash >> 32) as u32) & (nslots - 1)
    }
}

#[inline]
fn cpoint_slot_is(slot: u64, hash: u64) -> bool {
    (slot >> 32) == (hash & 0xFFFF_FFFF)
}

#[inline]
fn cpoint_tid_slot_is(slot: u64, hash: u64) -> bool {
    (slot >> 48) == (hash & 0xFFFF)
}

#[inline]
fn cpoint_pk_locate(par: &SiftCPackParC, key: i64, hash: u64) -> Option<(u32, u64)> {
    let k = if par.dense != 0 {
        if key < par.kmin {
            return None;
        }
        let d = (key as u64).wrapping_sub(par.kmin as u64);
        if (d >> par.rbits) >= u64::from(par.nbuckets) {
            return None;
        }
        d
    } else {
        hash >> (64 - par.nbuckets.trailing_zeros() - u32::from(par.rbits))
    };
    let bucket = (k >> par.rbits) as u32;
    let rem = k & ((1u64 << par.rbits) - 1);
    Some((bucket, rem))
}

#[inline]
fn cpoint_pk_get(buf: &[u8], at: u64, n: u8) -> u64 {
    let byte = (at / 8) as usize;
    let w = u64::from_ne_bytes([
        buf[byte],
        buf[byte + 1],
        buf[byte + 2],
        buf[byte + 3],
        buf[byte + 4],
        buf[byte + 5],
        buf[byte + 6],
        buf[byte + 7],
    ]);
    (w >> (at % 8)) & ((1u64 << n) - 1)
}

#[inline]
pub(crate) fn tid_payload(slot: u64) -> u64 {
    slot & ((1u64 << 48) - 1)
}

#[inline]
pub(crate) fn cpoint_tid_key(code: u64) -> u64 {
    ((code >> 9) << 16) | (code & (SIFT_CPOINT_TID_MAXOFF - 1))
}

#[inline]
pub(crate) fn cpoint_pk_tid(par: &SiftCPackParC, code: u64) -> u64 {
    let pmul = u64::from(par.pmul);
    ((par.pbase + code / pmul) << 16) | (code % pmul)
}

#[inline]
fn get_varint64_n(buf: &[u8]) -> Option<(u64, &[u8])> {
    let mut v = 0u64;
    let mut sh = 0u32;
    for (i, &b) in buf.iter().enumerate() {
        if sh > 63 {
            return None;
        }
        v |= u64::from(b & 0x7F) << sh;
        if (b & 0x80) == 0 {
            return Some((v, &buf[i + 1..]));
        }
        sh += 7;
    }
    None
}

pub(crate) unsafe fn seg_point_list_read_vec(
    seg: *mut SiftColSegmentC,
    col: c_int,
    pl: &PointLeafC,
    off: u32,
    max: u64,
    room: u32,
    cnt_out: &mut u32,
    nwords_out: Option<&mut u32>,
) -> Result<Option<Vec<u64>>, SiftError> {
    if off >= pl.words || pl.words - off < 2 {
        return Err(seg_corrupt(format!(
            "The point directory of leaf {col} has a list at word {off} of {}.",
            pl.words
        )));
    }
    let base = pl.at + u64::from(pl.nslots) * 8 + u64::from(off) * 4;
    let mut hdr = [0u32; 2];
    // SAFETY: reads 8-byte list header.
    unsafe { seg_read_impl(seg, base, 8, hdr.as_mut_ptr().cast())? };
    let words_used = 2 + hdr[1].div_ceil(4);
    if hdr[0] < 2
        || hdr[0] > pl.count
        || hdr[1] < hdr[0]
        || hdr[1] > 6 * hdr[0]
        || u64::from(off) + u64::from(words_used) > u64::from(pl.words)
    {
        return Err(seg_corrupt(format!(
            "The point directory of leaf {col} has a list of {} codes in {} bytes at word {off} of {}.",
            hdr[0], hdr[1], pl.words
        )));
    }
    *cnt_out = hdr[0];
    if let Some(nw) = nwords_out {
        *nw = words_used;
    }
    if hdr[0] > room {
        return Ok(None);
    }
    let pad = (hdr[1].div_ceil(4) * 4) as usize;
    let mut buf = vec![0u8; pad];
    // SAFETY: reads padded varint payload.
    unsafe { seg_read_impl(seg, base + 8, pad, buf.as_mut_ptr())? };
    for &b in &buf[(hdr[1] as usize)..pad] {
        if b != 0 {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {col} has a list at word {off} whose padding is not zero."
            )));
        }
    }
    let mut code = Vec::with_capacity(hdr[0] as usize);
    let mut cur = &buf[..(hdr[1] as usize)];
    let mut prev = 0u64;
    for i in 0..hdr[0] {
        let Some((d, rest)) = get_varint64_n(cur) else {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {col} has a list at word {off} that does not hold {} ascending codes.",
                hdr[0]
            )));
        };
        if (i > 0 && d == 0) || d > max || prev + d > max {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {col} has a list at word {off} that does not hold {} ascending codes.",
                hdr[0]
            )));
        }
        prev += d;
        code.push(prev);
        cur = rest;
    }
    if !cur.is_empty() {
        return Err(seg_corrupt(format!(
            "The point directory of leaf {col} has a list at word {off} that is longer than its {} codes.",
            hdr[0]
        )));
    }
    Ok(Some(code))
}

pub(crate) unsafe fn seg_point_list_count_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    pl: &PointLeafC,
    off: u32,
) -> Result<u32, SiftError> {
    if off >= pl.words {
        return Err(seg_corrupt(format!(
            "The point directory of leaf {col} has a list at word {off} of {}.",
            pl.words
        )));
    }
    let mut cnt = 0u32;
    let at = pl.at + u64::from(pl.nslots) * 8 + u64::from(off) * 4;
    // SAFETY: reads 4-byte list count.
    unsafe { seg_read_impl(seg, at, 4, (&mut cnt as *mut u32).cast())? };
    if cnt < 2 || cnt > pl.count || u64::from(off) + 1 + u64::from(cnt) > u64::from(pl.words) {
        return Err(seg_corrupt(format!(
            "The point directory of leaf {col} has a list of {cnt} rows at word {off} of {}.",
            pl.words
        )));
    }
    Ok(cnt)
}

unsafe fn point_probe_packed<F>(
    seg: *mut SiftColSegmentC,
    col: c_int,
    pl: &PointLeafC,
    key: i64,
    h: u64,
    f: &mut F,
) -> Result<(), SiftError>
where
    F: FnMut(u64, u32) -> Result<(), SiftError>,
{
    let par = &pl.pk;
    let Some((bucket, rem)) = cpoint_pk_locate(par, key, h) else {
        return Ok(());
    };
    let mut se = [0u32; 2];
    // SAFETY: reads bucket range `[se[0], se[1])`.
    unsafe {
        seg_read_impl(
            seg,
            pl.at + u64::from(bucket) * 4,
            8,
            se.as_mut_ptr().cast(),
        )?
    };
    if se[0] > se[1] || se[1] > pl.nslots {
        return Err(seg_corrupt(format!(
            "The packed point directory of leaf {col} has the bucket {bucket} from entry {} to {} of {}.",
            se[0], se[1], pl.nslots
        )));
    }
    let nent = se[1] - se[0];
    if nent == 0 {
        return Ok(());
    }
    let width = u64::from(par.rbits) + u64::from(par.pbits);
    let dir = (u64::from(par.nbuckets + 1) * 4 + 7) & !7;
    let first = (u64::from(se[0]) * width) / 8;
    let last = (u64::from(se[1]) * width).div_ceil(8);
    let nbytes = (last - first) as usize;
    let mut buf = vec![0u8; nbytes + 8];
    // SAFETY: reads packed bucket entries.
    unsafe { seg_read_impl(seg, pl.at + dir + first, nbytes, buf.as_mut_ptr())? };
    for j in 0..nent {
        let at = u64::from(se[0] + j) * width - first * 8;
        let r = cpoint_pk_get(&buf, at, par.rbits);
        if r != rem {
            continue;
        }
        let code = cpoint_pk_get(&buf, at + u64::from(par.rbits), par.pbits);
        let slot = if pl.tids {
            ((h & 0xFFFF) << 48) | cpoint_pk_tid(par, code)
        } else {
            ((h & 0xFFFF_FFFF) << 32) | code
        };
        f(slot, se[0] + j)?;
    }
    Ok(())
}

pub(crate) unsafe fn point_probe<F>(
    seg: *mut SiftColSegmentC,
    col: c_int,
    pl: &PointLeafC,
    key: i64,
    mut f: F,
) -> Result<(), SiftError>
where
    F: FnMut(u64, u32) -> Result<(), SiftError>,
{
    let h = sift_cpoint_hash(key);
    if pl.packed {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `point_probe_packed`.
        return unsafe { point_probe_packed(seg, col, pl, key, h, &mut f) };
    }
    let mut p = cpoint_pos(h, pl.nslots, pl.exact);
    let max_steps = pl.nslots / 8 + 1;
    let mut win = [0u64; 8];
    for steps in 0.. {
        if steps > max_steps {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {col} has no empty slot."
            )));
        }
        let m = 8u32.min(pl.nslots - p);
        // SAFETY: reads up to 8 hash slots.
        unsafe {
            seg_read_impl(
                seg,
                pl.at + u64::from(p) * 8,
                (m as usize) * 8,
                win.as_mut_ptr().cast(),
            )?
        };
        let mut stop = false;
        for (j, &slot) in win.iter().take(m as usize).enumerate() {
            if slot == SIFT_CPOINT_EMPTY {
                stop = true;
                break;
            }
            let matched = if pl.tids {
                cpoint_tid_slot_is(slot, h)
            } else {
                cpoint_slot_is(slot, h)
            };
            if matched {
                f(slot, p + (j as u32))?;
            }
        }
        if stop {
            break;
        }
        p = if p + m == pl.nslots { 0 } else { p + m };
    }
    Ok(())
}

unsafe fn tid_push(a: &mut TidAccC, key: u64) -> Result<(), SiftError> {
    let seg = a.seg;
    let sb = ((key >> 16) as u32) >> SIFT_SB_SHIFT;
    let u = if a.seen && sb == a.last_sb {
        a.last_u
    } else {
        // SAFETY: maps superblock to unit index.
        let u = unsafe { sift_cseg_unit_of_sb(seg, sb) };
        // SAFETY: `seg` is valid and non-null per caller contract.
        if u >= unsafe { (*seg).nsb } {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {} lists the address {key:x}, which is in no unit of the segment.",
                a.col
            )));
        }
        a.last_sb = sb;
        a.last_u = u;
        a.seen = true;
        u
    };
    let off = (key & 0xFFFF) as u32;
    if u64::from(off) >= SIFT_CPOINT_TID_MAXOFF || off == 0 {
        return Err(seg_corrupt(format!(
            "The point directory of leaf {} lists the address {key:x}, which is in no unit of the segment.",
            a.col
        )));
    }
    if !a.keep.is_null() {
        // SAFETY: `a.keep` covers `seg.nsb` units.
        let keep_bit = unsafe { (*a.keep.add((u / 64) as usize) >> (u % 64)) & 1 };
        if keep_bit == 0 {
            return Ok(());
        }
    }
    if a.n == a.cap {
        let new_cap = if a.t.is_null() { 16 } else { a.cap * 2 };
        let bytes = (new_cap as usize) * size_of::<u64>();
        // SAFETY: allocates or regrows `a.t` in CurrentMemoryContext.
        a.t = unsafe { crate::r3_f1_bm_ffi::regrow_huge_in(ptr::null_mut(), a.t.cast(), bytes)? }
            .cast();
        a.cap = new_cap;
    }
    // SAFETY: `a.n < a.cap`.
    unsafe { *a.t.add(a.n as usize) = key };
    a.n += 1;
    Ok(())
}

pub(crate) unsafe fn seg_tid_slot_read_impl(a: &mut TidAccC, slot: u64) -> Result<(), SiftError> {
    // SAFETY: `a.pl` is valid.
    let pl = unsafe { &*a.pl };
    let pay = tid_payload(slot);
    a.slots += 1;
    if (pay & 0xFFFF) != SIFT_CPOINT_TID_LIST {
        if a.limit != 0 && a.n + 1 > a.limit {
            a.over = true;
        } else {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `tid_push`.
            unsafe { tid_push(a, pay)? };
        }
        return Ok(());
    }
    if (pay >> 48) != 0 {
        return Err(seg_corrupt(format!(
            "The point directory of leaf {} has a list at word {} of {}.",
            a.col,
            pay >> 16,
            pl.words
        )));
    }
    let room = if a.limit != 0 {
        a.limit.saturating_sub(a.n)
    } else {
        u32::MAX
    };
    let mut cnt = 0u32;
    let mut nwords = 0u32;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_point_list_read_vec`.
    let codes = unsafe {
        seg_point_list_read_vec(
            a.seg,
            a.col,
            pl,
            (pay >> 16) as u32,
            (1u64 << 41) - 1,
            room,
            &mut cnt,
            Some(&mut nwords),
        )?
    };
    a.words += nwords;
    let Some(codes) = codes else {
        a.over = true;
        return Ok(());
    };
    for code in codes {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `tid_push`, `cpoint_tid_key`.
        unsafe { tid_push(a, cpoint_tid_key(code))? };
        if !a.keep.is_null() && a.last_u > a.last_keep {
            break;
        }
    }
    Ok(())
}

pub(crate) unsafe fn point_tids_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    keys: *const i64,
    nkeys: c_int,
    keep: *const u64,
    limit: u32,
    seen: *mut u64,
    tids_out: *mut *mut u64,
    ntids_out: *mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_points_read_impl`.
    let pl_arr = unsafe { seg_points_read_impl(seg)? };
    if pl_arr.is_null() {
        return Ok(false);
    }
    // SAFETY: `pl_arr.add` is valid and properly aligned per caller contract.
    let pl = unsafe { &*pl_arr.add(col as usize) };
    if pl.nslots == 0 || !pl.tids {
        return Ok(false);
    }
    // SAFETY: `seg` is valid and non-null per caller contract.
    let nsb = unsafe { (*seg).nsb };
    let mut a = TidAccC {
        seg,
        col,
        _pad0: 0,
        pl,
        t: ptr::null_mut(),
        n: 0,
        cap: 0,
        limit,
        over: false,
        _pad1: [0; 3],
        words: 0,
        slots: 0,
        last_sb: 0,
        last_u: 0,
        seen: false,
        some: false,
        _pad2: [0; 6],
        keep,
        last_keep: 0,
        _pad3: 0,
        slot_seen: seen,
    };
    if !keep.is_null() {
        let nw = nsb.div_ceil(64);
        let full = nsb / 64;
        let rem = nsb % 64;
        for w in 0..nw {
            // SAFETY: `keep.add` is valid and within bounds per caller contract.
            let raw = unsafe { *keep.add(w as usize) };
            let bits = if w == full {
                raw & ((1u64 << rem) - 1)
            } else {
                raw
            };
            if bits != 0 {
                a.last_keep = w * 64 + 63 - bits.leading_zeros();
                a.some = true;
            }
        }
        if !a.some {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `null_mut`.
            unsafe {
                *tids_out = ptr::null_mut();
                *ntids_out = 0;
            }
            return Ok(true);
        }
    }
    for k in 0..(nkeys as usize) {
        if a.over {
            break;
        }
        // SAFETY: `keys.add` is valid and within bounds per caller contract.
        let key = unsafe { *keys.add(k) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `point_probe`, `if`.
        unsafe {
            point_probe(seg, col, pl, key, |slot, pos| {
                if !a.slot_seen.is_null() {
                    let word = a.slot_seen.add((pos / 64) as usize);
                    let bit = 1u64 << (pos % 64);
                    if (*word & bit) != 0 {
                        return Ok(());
                    }
                    *word |= bit;
                }
                if !a.over {
                    seg_tid_slot_read_impl(&mut a, slot)?;
                }
                Ok(())
            })?
        };
    }
    if a.over {
        if !a.t.is_null() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_free`.
            unsafe { host_free(a.t.cast()) };
        }
        return Ok(false);
    }
    let u = if a.slots > 1 && a.n > 0 {
        // SAFETY: `a.t` is valid and writable for the slice length.
        let sl = unsafe { core::slice::from_raw_parts_mut(a.t, a.n as usize) };
        sl.sort_unstable();
        let mut prev: Option<u64> = None;
        let mut out = 0usize;
        for idx in 0..sl.len() {
            let val = sl[idx];
            if prev != Some(val) {
                sl[out] = val;
                out += 1;
                prev = Some(val);
            }
        }
        out as u32
    } else {
        a.n
    };
    // SAFETY: `tids_out` is valid and within bounds per caller contract.
    unsafe {
        *tids_out = a.t;
        *ntids_out = u;
    }
    Ok(true)
}

/* ---------- FFI entrypoints ---------- */

/// FFI entrypoint for `seg_point_list_read`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_seg_point_list_read(
    seg: *mut SiftColSegmentC,
    col: c_int,
    pl: *const PointLeafC,
    off: u32,
    max: u64,
    room: u32,
    cnt: *mut u32,
    nwords: *mut u32,
    out: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut c = 0u32;
        let mut nw = 0u32;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_point_list_read_vec`.
        let vec = unsafe {
            seg_point_list_read_vec(seg, col, &*pl, off, max, room, &mut c, Some(&mut nw))?
        };
        // SAFETY: Source and destination buffers are valid, non-overlapping, and sized for the copy.
        unsafe {
            *cnt = c;
            if !nwords.is_null() {
                *nwords = nw;
            }
            if let Some(v) = vec {
                let cx = sift_r3_mcxt_current();
                let dst: *mut u64 =
                    host_alloc(cx, v.len().max(1) * size_of::<u64>(), 8, false).cast();
                ptr::copy_nonoverlapping(v.as_ptr(), dst, v.len());
                *out = dst;
            } else {
                *out = ptr::null_mut();
            }
        }
        Ok(())
    })
}

/// FFI entrypoint for `seg_point_list_count`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_seg_point_list_count(
    seg: *mut SiftColSegmentC,
    col: c_int,
    pl: *const PointLeafC,
    off: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_point_list_count_impl`.
        let c = unsafe { seg_point_list_count_impl(seg, col, &*pl, off)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = c };
        Ok(())
    })
}

/// FFI entrypoint for `seg_tid_slot_read`.
///
/// # Safety
/// `a` and `err` must be valid.
pub unsafe extern "C" fn sift_rs_seg_tid_slot_read(
    a: *mut TidAccC,
    slot: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_tid_slot_read_impl`.
    crate::ffi_guard!(err, { unsafe { seg_tid_slot_read_impl(&mut *a, slot) } })
}

/// FFI entrypoint for `sift_cseg_point_rows`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_point_rows(
    seg: *mut SiftColSegmentC,
    col: c_int,
    keys: *const i64,
    nkeys: c_int,
    rows_out: *mut *mut u32,
    nrows_out: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: resolves non-TID point leaf for `col`.
        let Some(pl) = (unsafe { row_point_leaf(seg, col)? }) else {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        };
        // SAFETY: `seg` is valid and properly aligned per caller contract.
        let s = unsafe { &*seg };
        // SAFETY: `s.sbdir.add` is valid and properly aligned per caller contract.
        let last = unsafe { &*s.sbdir.add((s.nsb - 1) as usize) };
        let total = (last.rank_base + u64::from(last.nrows)) as u32;
        let mut r: Vec<u32> = Vec::with_capacity(16);
        let mut over = false;
        for k in 0..(nkeys as usize) {
            if over {
                break;
            }
            // SAFETY: `keys.add` is valid and within bounds per caller contract.
            let key = unsafe { *keys.add(k) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `point_probe`, `if`.
            unsafe {
                point_probe(seg, col, pl, key, |slot, _pos| {
                    if over {
                        return Ok(());
                    }
                    let payload = slot as u32;
                    if payload == SIFT_CPOINT_DENSE {
                        over = true;
                        return Ok(());
                    }
                    let start = r.len();
                    if (payload & SIFT_CPOINT_LIST) != 0 && pl.zrows {
                        let mut cnt = 0u32;
                        let room = SIFT_CPOINT_MAX_ROWS.saturating_sub(r.len() as u32);
                        let code = seg_point_list_read_vec(
                            seg,
                            col,
                            pl,
                            payload & !SIFT_CPOINT_LIST,
                            u64::from(total - 1),
                            room,
                            &mut cnt,
                            None,
                        )?;
                        let Some(code) = code else {
                            over = true;
                            return Ok(());
                        };
                        if r.len() + code.len() > (SIFT_CPOINT_MAX_ROWS as usize) {
                            over = true;
                            return Ok(());
                        }
                        for c in code {
                            r.push(c as u32);
                        }
                    } else if (payload & SIFT_CPOINT_LIST) != 0 {
                        let off = payload & !SIFT_CPOINT_LIST;
                        let cnt = seg_point_list_count_impl(seg, col, pl, off)?;
                        if r.len() + (cnt as usize) > (SIFT_CPOINT_MAX_ROWS as usize) {
                            over = true;
                            return Ok(());
                        }
                        r.resize(start + (cnt as usize), 0);
                        let at = pl.at + u64::from(pl.nslots) * 8 + u64::from(off + 1) * 4;
                        seg_read_impl(seg, at, (cnt as usize) * 4, r[start..].as_mut_ptr().cast())?;
                    } else {
                        if r.len() + 1 > (SIFT_CPOINT_MAX_ROWS as usize) {
                            over = true;
                            return Ok(());
                        }
                        r.push(payload);
                    }
                    for &row in &r[start..] {
                        if row >= total {
                            return Err(seg_corrupt(format!(
                                "The point directory of leaf {col} lists row {row} of {total}."
                            )));
                        }
                    }
                    Ok(())
                })?
            };
        }
        if over {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        r.sort_unstable();
        r.dedup();
        // SAFETY: copies sorted rows into host allocation and writes output pointers.
        unsafe { copy_slice_to_host_out(&r, 4, rows_out, nrows_out, out) };
        let _ = host_realloc;
        Ok(())
    })
}

pub(super) unsafe fn copy_slice_to_host_out<T: Copy>(
    items: &[T],
    align: usize,
    out_ptr: *mut *mut T,
    out_len: *mut u32,
    out_ok: *mut bool,
) {
    // SAFETY: allocates in current PG memory context and copies `items`.
    unsafe {
        let cx = sift_r3_mcxt_current();
        let dst: *mut T = host_alloc(cx, items.len().max(1) * size_of::<T>(), align, false).cast();
        if !items.is_empty() {
            ptr::copy_nonoverlapping(items.as_ptr(), dst, items.len());
        }
        *out_ptr = dst;
        *out_len = items.len() as u32;
        *out_ok = true;
    }
}

pub(super) unsafe fn point_leaf_field(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut u32,
    err: *mut SiftErrBuf,
    field: fn(&PointLeafC) -> u32,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: reads point leaf directory for `seg`.
        let pl = unsafe { seg_points_read_impl(seg)? };
        // SAFETY: `out` is valid and `col` is within `pl`.
        unsafe {
            *out = if pl.is_null() {
                0
            } else {
                field(&*pl.add(col as usize))
            };
        }
        Ok(())
    })
}

unsafe fn row_point_leaf<'a>(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<Option<&'a PointLeafC>, SiftError> {
    // SAFETY: reads point leaf directory for `seg`.
    let pl_arr = unsafe { seg_points_read_impl(seg)? };
    if pl_arr.is_null() {
        return Ok(None);
    }
    // SAFETY: `col` indexes into `pl_arr`.
    let pl = unsafe { &*pl_arr.add(col as usize) };
    Ok((pl.nslots != 0 && !pl.tids).then_some(pl))
}

/// FFI entrypoint for `sift_cseg_point_ndense`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_point_ndense(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `ndense` from point leaf `col`.
    unsafe { point_leaf_field(seg, col, out, err, |pl| pl.ndense) }
}

/// FFI entrypoint for `sift_cseg_point_has`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_point_has(
    seg: *mut SiftColSegmentC,
    col: c_int,
    key: i64,
    row: u32,
    dense_out: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: resolves non-TID point leaf for `col`.
        let Some(pl) = (unsafe { row_point_leaf(seg, col)? }) else {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        };
        let mut found = false;
        let mut dense = false;
        let base = pl.at + u64::from(pl.nslots) * 8;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `point_probe`, `if`.
        unsafe {
            point_probe(seg, col, pl, key, |slot, _pos| {
                let payload = slot as u32;
                if payload == SIFT_CPOINT_DENSE {
                    found = true;
                    dense = true;
                    return Ok(());
                }
                if (payload & SIFT_CPOINT_LIST) == 0 {
                    found |= payload == row;
                    return Ok(());
                }
                let off = payload & !SIFT_CPOINT_LIST;
                if pl.zrows {
                    let mut cnt = 0u32;
                    let code = seg_point_list_read_vec(
                        seg,
                        col,
                        pl,
                        off,
                        SIFT_CPOINT_SEG_ROWS - 1,
                        u32::MAX,
                        &mut cnt,
                        None,
                    )?
                    .unwrap_or_default();
                    found |= code.binary_search(&u64::from(row)).is_ok();
                    return Ok(());
                }
                let cnt = seg_point_list_count_impl(seg, col, pl, off)?;
                let mut lo = 0u32;
                let mut hi = cnt;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let mut v = 0u32;
                    seg_read_impl(
                        seg,
                        base + u64::from(off + 1 + mid) * 4,
                        4,
                        (&mut v as *mut u32).cast(),
                    )?;
                    if v < row {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                if lo < cnt {
                    let mut v = 0u32;
                    seg_read_impl(
                        seg,
                        base + u64::from(off + 1 + lo) * 4,
                        4,
                        (&mut v as *mut u32).cast(),
                    )?;
                    found |= v == row;
                }
                Ok(())
            })?
        };
        // SAFETY: `dense_out` is valid and within bounds per caller contract.
        unsafe {
            *dense_out = dense;
            *out = found;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_point_is_tid`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_point_is_tid(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_points_read_impl`.
        let pl = unsafe { seg_points_read_impl(seg)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe {
            *out = !pl.is_null()
                && (*pl.add(col as usize)).nslots != 0
                && (*pl.add(col as usize)).tids;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_point_tids`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_point_tids(
    seg: *mut SiftColSegmentC,
    col: c_int,
    keys: *const i64,
    nkeys: c_int,
    keep: *const u64,
    tids: *mut *mut u64,
    ntids: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `point_tids_impl`, `null_mut`.
        let ok = unsafe {
            point_tids_impl(
                seg,
                col,
                keys,
                nkeys,
                keep,
                SIFT_CPOINT_MAX_ROWS,
                ptr::null_mut(),
                tids,
                ntids,
            )?
        };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = ok };
        Ok(())
    })
}
