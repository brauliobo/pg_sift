use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_ht::hash::hash1;

use crate::core_runtime::shm_par::{CRadixOut, sift_radix_reserve_flush};

use crate::agg::exec::group::cmp::CSiftCompact;
use crate::agg::exec::par::tseries::CSiftParGroupBatch;

use crate::agg::exec::par::group_key::*;

/// Returns fixed byte size of a word-only record (`pgk_word_rec_size`).
///
/// # Safety
/// `sp` must be a valid pointer.
pub(crate) unsafe extern "C" fn pgk_word_rec_size(
    sp: *const CSiftParGroupSpec,
    partial: bool,
) -> u32 {
    // SAFETY: `sp` is valid.
    let s = unsafe { &*sp };
    let n = i32::from(s.nk) + i32::from(s.nsum);
    let words = if partial {
        (n + 1) as u32
    } else if n <= 1 {
        1
    } else {
        cmp_slot_words(n)
    };
    8 * words
}

/// Computes total record bytes and string payload bytes for a batch (`pgk_batch_bytes`).
///
/// # Safety
/// `sp`, `b`, and `strbytes` must be valid pointers.
pub unsafe extern "C" fn pgk_batch_bytes(
    sp: *const CSiftParGroupSpec,
    b: *const CSiftParGroupBatch,
    strbytes: *mut usize,
) -> u64 {
    // SAFETY: `sp` is valid.
    let s = unsafe { &*sp };
    // SAFETY: `b` is valid.
    let batch = unsafe { &*b };
    let base_rec = if s.strs != 0 {
        8 * (u64::from(s.nk) + u64::from(s.nsum))
    } else {
        // SAFETY: `sp` is valid.
        u64::from(unsafe { pgk_word_rec_size(sp, false) })
    };
    let mut bytes = u64::from(batch.n) * base_rec;
    let mut sb = 0usize;
    for j in 0..s.nk as usize {
        if !is_str(s, j) {
            continue;
        }
        // SAFETY: `batch.str_cols[j]` points to `batch.n` `CSiftStrRef`s.
        let col = unsafe {
            slice::from_raw_parts(batch.str_cols[j].cast::<CSiftStrRef>(), batch.n as usize)
        };
        for sr in col {
            bytes += u64::from(pad8(sr.len));
            if sr.len != SIFT_STR_NULL {
                sb += sr.len as usize;
            }
        }
    }
    // SAFETY: `strbytes` is writable.
    unsafe { *strbytes = sb };
    bytes
}

#[inline]
unsafe fn radix_reserve_local(o: *mut c_void, part: u32, len: u32) -> *mut u8 {
    let ro = o.cast::<CRadixOut>();
    let pi = part as usize;
    // SAFETY: `ro` points to a valid initialized `CRadixOut` and `pi < 64`.
    unsafe {
        let fill = u32::from((*ro).fill[pi]);
        if len > SIFT_RADIX_LINE as u32 - fill as u32 {
            return sift_radix_reserve_flush(ro, part, len).cast::<u8>();
        }
        (*ro).fill[pi] = (fill + len) as u8;
        (*ro).st[pi].nrec += 1;
        (*ro).line[pi].0.as_mut_ptr().add(fill as usize)
    }
}

unsafe fn put_words(
    o: *mut c_void,
    part: u32,
    sp: &CSiftParGroupSpec,
    partial: bool,
    r: &CSiftParGroupRow,
) -> bool {
    // SAFETY: `sp` is valid.
    let words = (unsafe { pgk_word_rec_size(sp, partial) } / 8) as usize;
    // SAFETY: reserves `8 * words` bytes in partition `part`.
    let dst = unsafe { radix_reserve_local(o, part, (8 * words) as u32) }.cast::<u64>();
    if dst.is_null() {
        return false;
    }
    let nk = sp.nk as usize;
    let nsum = sp.nsum as usize;
    // SAFETY: writes key words, optional count, sums, and zero padding.
    unsafe {
        ptr::copy_nonoverlapping(r.key.as_ptr(), dst, nk);
        let mut i = nk;
        if partial {
            *dst.add(i) = r.count;
            i += 1;
        }
        for m in 0..nsum {
            *dst.add(i) = r.sum[m];
            i += 1;
        }
        while i < words {
            *dst.add(i) = 0;
            i += 1;
        }
    }
    true
}

unsafe fn put_mixed(
    o: *mut c_void,
    part: u32,
    sp: &CSiftParGroupSpec,
    partial: bool,
    r: &CSiftParGroupRow,
    h32: &[u32; 32],
) -> bool {
    let mut size = 8u64 * (u64::from(sp.nk) + u64::from(sp.nsum) + u64::from(partial));
    for j in 0..sp.nk as usize {
        if is_str(sp, j) {
            size += u64::from(pad8(r.str_vals[j].len));
        }
    }
    if size > u64::from(u32::MAX) {
        return false;
    }
    // SAFETY: reserves `size` bytes in partition `part`.
    let mut q = unsafe { radix_reserve_local(o, part, size as u32) };
    if q.is_null() {
        return false;
    }
    for (j, &hv) in h32.iter().enumerate().take(sp.nk as usize) {
        let text = is_str(sp, j);
        let t = r.str_vals[j];
        let body = if text { pad8(t.len) as usize } else { 0 };
        let hdr = if text {
            (u64::from(t.len) << 32) | u64::from(hv)
        } else {
            r.key[j]
        };
        // SAFETY: writes 8-byte header and optional padded string body.
        unsafe {
            ptr::copy_nonoverlapping(hdr.to_ne_bytes().as_ptr(), q, 8);
            q = q.add(8);
            if body > 0 {
                let len = t.len as usize;
                ptr::copy_nonoverlapping(t.p, q, len);
                ptr::write_bytes(q.add(len), 0, body - len);
                q = q.add(body);
            }
        }
    }
    if partial {
        // SAFETY: writes count word.
        unsafe {
            ptr::copy_nonoverlapping(r.count.to_ne_bytes().as_ptr(), q, 8);
            q = q.add(8);
        }
    }
    let sum_bytes = (sp.nsum as usize) * size_of::<u64>();
    if sum_bytes > 0 {
        // SAFETY: writes sum words.
        unsafe { ptr::copy_nonoverlapping(r.sum.as_ptr().cast::<u8>(), q, sum_bytes) };
    }
    true
}

/// Writes row `r` to its hash partition in `SiftRadixOut` `o` (`pgk_put`).
///
/// # Safety
/// `c`, `sp`, `o`, and `r` must be valid pointers.
pub unsafe extern "C" fn pgk_put(
    c: *const CSiftCompact,
    sp: *const CSiftParGroupSpec,
    o: *mut c_void,
    partial: bool,
    r: *const CSiftParGroupRow,
) -> bool {
    // SAFETY: `c` is valid.
    let t = unsafe { &*c };
    // SAFETY: `sp` is valid.
    let spec = unsafe { &*sp };
    // SAFETY: `r` is valid.
    let row = unsafe { &*r };
    let mut h32 = [0u32; 32];
    let h = if spec.strs == 0 {
        // SAFETY: hashes integer key words.
        unsafe { cmp_key_hash_local(t, row.key.as_ptr()) }
    } else {
        let mut acc = 0u64;
        for (j, hslot) in h32.iter_mut().enumerate().take(spec.nk as usize) {
            let text = is_str(spec, j);
            let x = if !text {
                row.key[j]
            } else if row.str_vals[j].len == SIFT_STR_NULL {
                0
            } else {
                // SAFETY: hashes string key `j`.
                unsafe { cmp_str_hash(row.str_vals[j].p, row.str_vals[j].len) }
            };
            if text {
                *hslot = cmp_h32(x);
            }
            acc = if spec.nk == 1 { x } else { hash1(x ^ acc) };
        }
        acc
    };
    let part = (h >> (64 - SIFT_RADIX_BITS)) as u32;
    if spec.strs != 0 {
        // SAFETY: writes mixed record to `o`.
        unsafe { put_mixed(o, part, spec, partial, row, &h32) }
    } else {
        // SAFETY: writes word record to `o`.
        unsafe { put_words(o, part, spec, partial, row) }
    }
}

/// Writes row `r` to explicit partition `part` of `SiftRadixOut` `o` (`pgk_put_to`).
///
/// # Safety
/// `sp`, `o`, and `r` must be valid pointers.
pub unsafe extern "C" fn pgk_put_to(
    sp: *const CSiftParGroupSpec,
    o: *mut c_void,
    part: u32,
    partial: bool,
    r: *const CSiftParGroupRow,
) -> bool {
    // SAFETY: `sp` is valid.
    let spec = unsafe { &*sp };
    // SAFETY: `r` is valid.
    let row = unsafe { &*r };
    let h32 = [0u32; 32];
    if spec.strs != 0 {
        // SAFETY: writes mixed record to `part`.
        unsafe { put_mixed(o, part, spec, partial, row, &h32) }
    } else {
        // SAFETY: writes word record to `part`.
        unsafe { put_words(o, part, spec, partial, row) }
    }
}

/// Parses one serialized radix record at `b` into `r` and `h32` (`pgk_parse`).
///
/// # Safety
/// `sp`, `b`, `r`, and `h32` must be valid pointers.
pub unsafe extern "C" fn pgk_parse(
    sp: *const CSiftParGroupSpec,
    partial: bool,
    b: *const u8,
    r: *mut CSiftParGroupRow,
    h32: *mut u32,
) -> u32 {
    // SAFETY: `sp` is valid.
    let spec = unsafe { &*sp };
    // SAFETY: `r` is valid.
    let row = unsafe { &mut *r };
    let mut q = b;
    for j in 0..spec.nk as usize {
        let mut x_b = [0u8; 8];
        // SAFETY: reads 8 bytes at `q`.
        unsafe {
            ptr::copy_nonoverlapping(q, x_b.as_mut_ptr(), 8);
            q = q.add(8);
        }
        let x = u64::from_ne_bytes(x_b);
        if !is_str(spec, j) {
            row.key[j] = x;
        } else {
            let len = (x >> 32) as u32;
            row.str_vals[j] = CSiftStrRef { p: q, len };
            // SAFETY: `h32` has room for `spec.nk` entries.
            unsafe { *h32.add(j) = x as u32 };
            // SAFETY: advances past padded string payload.
            q = unsafe { q.add(pad8(len) as usize) };
        }
    }
    row.count = 1;
    if partial {
        let mut cnt_b = [0u8; 8];
        // SAFETY: reads count word.
        unsafe { ptr::copy_nonoverlapping(q, cnt_b.as_mut_ptr(), 8) };
        row.count = u64::from_ne_bytes(cnt_b);
    }
    let sum_bytes = (spec.nsum as usize) * size_of::<u64>();
    if sum_bytes > 0 {
        // SAFETY: copies sum words after optional count word.
        unsafe {
            ptr::copy_nonoverlapping(
                q.add(if partial { 8 } else { 0 }),
                row.sum.as_mut_ptr().cast::<u8>(),
                sum_bytes,
            );
        }
    }
    if spec.strs != 0 {
        // SAFETY: `q >= b` within same record buffer.
        let diff = (unsafe { q.offset_from(b) }) as u32;
        diff + 8 * (u32::from(partial) + spec.nsum as u32)
    } else {
        // SAFETY: `sp` is valid.
        unsafe { pgk_word_rec_size(sp, partial) }
    }
}

/// Compares two parallel group keys (`pgk_cmp`).
///
/// # Safety
/// `sp` and pointer fields inside `a` and `b` must be valid.
pub(crate) unsafe extern "C" fn pgk_cmp(
    sp: *const CSiftParGroupSpec,
    a: CSiftParGroupKey,
    b: CSiftParGroupKey,
) -> c_int {
    // SAFETY: `sp` is valid.
    let s = unsafe { &*sp };
    let nkeys = (i32::from(s.nk) - i32::from(s.has_knulls)) as usize;
    let anulls = if s.has_knulls {
        // SAFETY: `a.word[nkeys]` holds null bitmask.
        unsafe { *a.word.add(nkeys) }
    } else {
        0
    };
    let bnulls = if s.has_knulls {
        // SAFETY: `b.word[nkeys]` holds null bitmask.
        unsafe { *b.word.add(nkeys) }
    } else {
        0
    };
    for j in 0..nkeys {
        let ord = if !is_str(s, j) {
            let na = ((anulls >> j) & 1) != 0;
            let nb = ((bnulls >> j) & 1) != 0;
            if na || nb {
                if na == nb {
                    Ordering::Equal
                } else if na == s.str_nulls_last {
                    Ordering::Greater
                } else {
                    Ordering::Less
                }
            } else {
                // SAFETY: reads key word `j` from `a` and `b`.
                unsafe { (*a.word.add(j)).cmp(&*b.word.add(j)) }
            }
        } else {
            // SAFETY: reads `SiftStrRef` `j` from `a` and `b`.
            let (x, y) = unsafe { (*a.str_vals.add(j), *b.str_vals.add(j)) };
            if x.len == SIFT_STR_NULL || y.len == SIFT_STR_NULL {
                if x.len == y.len {
                    Ordering::Equal
                } else if (x.len == SIFT_STR_NULL) == s.str_nulls_last {
                    Ordering::Greater
                } else {
                    Ordering::Less
                }
            } else {
                let xb = if x.len == 0 {
                    &[]
                } else {
                    // SAFETY: `x.p` has `x.len` readable bytes.
                    unsafe { slice::from_raw_parts(x.p, x.len as usize) }
                };
                let yb = if y.len == 0 {
                    &[]
                } else {
                    // SAFETY: `y.p` has `y.len` readable bytes.
                    unsafe { slice::from_raw_parts(y.p, y.len as usize) }
                };
                xb.cmp(yb)
            }
        };
        if ord != Ordering::Equal {
            return match ord {
                Ordering::Less => -1,
                Ordering::Greater => 1,
                Ordering::Equal => 0,
            };
        }
    }
    0
}
