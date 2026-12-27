//! Live C-ABI FFI exports replacing `src/col/f2/preagg/distinct.c`.

use core::mem::size_of;
use core::{ptr, slice};

use sift_f2_preagg::wire::{
    SIFT_PAG_DIST_BM_BITS, SIFT_PAG_DIST_LIST_MAX, SIFT_PAG_DIST_PACKED_MAX, SIFT_PDIST_C_ALL_ONE,
    SIFT_PDIST_C_FIXED, SIFT_PDIST_DICT_BM, SIFT_PDIST_EMPTY, SIFT_PDIST_I64_COUNTED,
    SIFT_PDIST_I64_DELTA_C, SIFT_PDIST_INLINE_I64, SIFT_PDIST_INLINE_U32, SIFT_PDIST_OVERFLOW,
    SIFT_PDIST_U32_LIST, put_varint, varint_len, zigzag,
};

use crate::host::host_alloc_bytes;
use crate::host::host_free_ptr;
use crate::host::part_buf_append;
use crate::shared::SiftPartBuf;
use crate::shared::SiftPreaggDistRef;

use super::distinct::{
    SIFT_PDIST_MULT_SAT, SiftDictEnc, SiftPreaggDistIter, SiftPreaggDistinct, SiftPreaggSetWriter,
    dist_grow, dist_mult_ptr, dist_probe, dist_slots_ptr, mult_add, sift_preagg_dist_iter_init,
    sift_preagg_dist_iter_next,
};

/// Inserts `(v, count)` into a mutable `SiftPreaggDistinct` accumulator.
///
/// # Safety
/// `a` must be valid and writable; `dict` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_distinct_add(
    a: *mut SiftPreaggDistinct,
    v: i64,
    dict: *const SiftDictEnc,
    count: u32,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let acc = &mut *a;
        if let Some(d) = dict.as_ref() {
            if acc.over {
                return;
            }
            if (d.n as usize) > SIFT_PAG_DIST_BM_BITS || (v as u64) >= u64::from(d.n) {
                acc.over = true;
                return;
            }
            let byte_idx = (v as usize) >> 3;
            if byte_idx >= usize::from(acc.bm_bytes) {
                let new_bytes = d.n.div_ceil(8) as u16;
                let new_bm = host_alloc_bytes(usize::from(new_bytes), true);
                if !acc.bm.is_null() && acc.bm_bytes > 0 {
                    ptr::copy_nonoverlapping(acc.bm, new_bm, usize::from(acc.bm_bytes));
                    host_free_ptr(acc.bm);
                }
                acc.bm = new_bm;
                acc.bm_bytes = new_bytes;
            }
            *acc.bm.add(byte_idx) |= 1u8 << ((v as u32) & 7);
            return;
        }
        if acc.over {
            return;
        }
        if acc.cap == 0 {
            dist_grow(acc);
        }
        let mut slot = 0usize;
        let pos = if acc.packed {
            slot = dist_probe(acc, v);
            let s = *dist_slots_ptr(acc).add(slot);
            if s == 0 {
                usize::from(acc.n)
            } else {
                usize::from(s - 1)
            }
        } else {
            let mut p = 0usize;
            while p < usize::from(acc.n) {
                if *acc.vals.add(p) == v {
                    break;
                }
                p += 1;
            }
            p
        };
        if pos < usize::from(acc.n) {
            let mp = dist_mult_ptr(acc).add(pos);
            *mp = mult_add(*mp, count);
            return;
        }
        let limit = if acc.packed {
            SIFT_PAG_DIST_PACKED_MAX
        } else {
            SIFT_PAG_DIST_LIST_MAX
        };
        if usize::from(acc.n) == limit {
            acc.over = true;
            return;
        }
        if acc.n == acc.cap {
            dist_grow(acc);
            if acc.packed {
                slot = dist_probe(acc, v);
            }
        }
        if acc.packed {
            *dist_slots_ptr(acc).add(slot) = acc.n + 1;
        }
        let idx = usize::from(acc.n);

        *dist_mult_ptr(acc).add(idx) = count;
        *acc.vals.add(idx) = v;

        acc.n += 1;
    }
}

/// Begins a multi-pass integer set write into `dist`.
///
/// # Safety
/// `w` and `dist` must be valid.
pub(crate) unsafe fn sift_preagg_set_begin(w: &mut SiftPreaggSetWriter, dist: *mut SiftPartBuf) {
    // SAFETY: `dist` is valid per caller contract.
    let off = unsafe { (*dist).len as u32 };
    *w = SiftPreaggSetWriter {
        dist,
        r: SiftPreaggDistRef {
            off,
            len: 0,
            mode: 0,
            count: 0,
        },
        n: 0,
        i: 0,
        delta_bytes: 0,
        mult_bytes: 0,
        first: 0,
        last: 0,
        first_mult: 0,
        mbits: 0,
        pass: 0,
        all_one: true,
        saturated: false,
        fixed: false,
    };
}

fn set_put_varint(dist: &mut SiftPartBuf, v: u64) {
    let mut tmp = Vec::with_capacity(10);
    put_varint(&mut tmp, v);
    // SAFETY: `dist` is valid.
    let _ = unsafe { part_buf_append(dist, &tmp) };
}

/// Feeds one ascending `(value, mult)` entry to the active pass of `w`.
///
/// # Safety
/// `w` and `w.dist` must be valid.
pub(crate) fn sift_preagg_set_put(sw: &mut SiftPreaggSetWriter, value: i64, mult: u32) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let i = sw.i;
        sw.i += 1;
        if sw.pass == 0 {
            let delta = if i == 0 {
                zigzag(value)
            } else {
                (value as u64).wrapping_sub(sw.last as u64)
            };
            sw.delta_bytes += varint_len(delta) as u32;
            if mult != SIFT_PDIST_MULT_SAT {
                sw.mult_bytes += varint_len(u64::from(mult)) as u32;
            }
            sw.all_one &= mult == 1;
            sw.saturated |= mult == SIFT_PDIST_MULT_SAT;
            if i == 0 {
                sw.first_mult = mult;
            }
            sw.n += 1;
        } else if sw.pass == 1 {
            let dist = &mut *sw.dist;
            if sw.fixed {
                let _ = part_buf_append(dist, &value.to_le_bytes());
            } else {
                let delta = if i == 0 {
                    zigzag(value)
                } else {
                    (value as u64).wrapping_sub(sw.last as u64)
                };
                set_put_varint(dist, delta);
            }
            if sw.r.mode == SIFT_PDIST_I64_COUNTED {
                set_put_varint(dist, u64::from(mult));
            }
        } else {
            sw.mbits |= (mult.min(3) as u8) << ((i & 3) * 2);
            if (i & 3) == 3 {
                let _ = part_buf_append(&mut *sw.dist, &[sw.mbits]);
                sw.mbits = 0;
            }
        }
        if i == 0 {
            sw.first = value;
        }
        sw.last = value;
    }
}

fn set_finish(sw: &mut SiftPreaggSetWriter, mode: u8) -> bool {
    // SAFETY: `sw.dist` is valid.
    let dist_len = unsafe { (*sw.dist).len };
    let len = dist_len - u64::from(sw.r.off);
    debug_assert!(len <= u64::from(u16::MAX));
    sw.r.mode = mode;
    sw.r.len = len as u16;
    false
}

/// Advances `w` to its next encoding pass, returning true if another pass is needed.
///
/// # Safety
/// `w` and `w.dist` must be valid.
pub(crate) fn sift_preagg_set_next_pass(sw: &mut SiftPreaggSetWriter) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let fixed_bytes = sw.n * (size_of::<i64>() as u32);
        let two_bit = sw.saturated || sw.all_one;
        let nmult = if sw.all_one {
            0
        } else if two_bit {
            sw.n.div_ceil(4)
        } else {
            sw.mult_bytes
        };
        sw.i = 0;
        if sw.pass == 2 {
            if (sw.n & 3) != 0 {
                let _ = part_buf_append(&mut *sw.dist, &[sw.mbits]);
                sw.mbits = 0;
            }
            return set_finish(sw, SIFT_PDIST_I64_DELTA_C);
        }
        if sw.pass == 1 {
            sw.pass = 2;
            if sw.r.mode == SIFT_PDIST_I64_DELTA_C && nmult != 0 {
                return true;
            }
            let m = sw.r.mode;
            return set_finish(sw, m);
        }
        if sw.n == 0 {
            return set_finish(sw, SIFT_PDIST_EMPTY);
        }
        if sw.n == 1
            && sw.first >= i64::from(i32::MIN)
            && sw.first <= i64::from(i32::MAX)
            && (sw.first_mult <= 2 || sw.saturated)
        {
            sw.r = SiftPreaggDistRef {
                off: (sw.first as i32) as u32,
                len: 0,
                mode: SIFT_PDIST_INLINE_I64,
                count: sw.first_mult.min(3) as u8,
            };
            return false;
        }
        sw.fixed = fixed_bytes < sw.delta_bytes;
        let hdr_extra = if sw.n > 63 {
            varint_len(u64::from(sw.n)) as u64
        } else {
            0
        };
        let est = 1 + hdr_extra + u64::from(fixed_bytes.min(sw.delta_bytes)) + u64::from(nmult);
        if est > u64::from(u16::MAX) {
            return set_finish(sw, SIFT_PDIST_OVERFLOW);
        }
        sw.r.mode = if two_bit {
            SIFT_PDIST_I64_DELTA_C
        } else {
            SIFT_PDIST_I64_COUNTED
        };
        let hdr = (if sw.all_one { SIFT_PDIST_C_ALL_ONE } else { 0 })
            | (if sw.fixed { SIFT_PDIST_C_FIXED } else { 0 })
            | if sw.n <= 63 { (sw.n as u8) << 2 } else { 0 };
        let dist = &mut *sw.dist;
        let _ = part_buf_append(dist, &[hdr]);
        if sw.n > 63 {
            set_put_varint(dist, u64::from(sw.n));
        }
        sw.r.count = if sw.n <= 255 { sw.n as u8 } else { 0 };
        sw.pass = 1;
        true
    }
}

/// Retracts sorted `taken[..ntaken]` from an integer distinct set, writing the remainder to `out`.
///
/// # Safety
/// All pointers must be valid; `bytes` covers `ref_ptr.len`; `taken` holds `ntaken` `i64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_distinct_retract(
    out: *mut SiftPartBuf,
    ref_ptr: *const SiftPreaggDistRef,
    bytes: *const u8,
    taken: *const i64,
    ntaken: u32,
    kept: *mut SiftPreaggDistRef,
    saturated: *mut bool,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let taken_s = crate::guard::opt_slice(taken, ntaken as usize);
        let mut w = SiftPreaggSetWriter::zeroed();
        sift_preagg_set_begin(&mut w, out);
        loop {
            let mut it = SiftPreaggDistIter::zeroed();
            if !sift_preagg_dist_iter_init(&mut it, ref_ptr, bytes) {
                return false;
            }
            let mut t = 0usize;
            let mut v = 0i64;
            let mut m = 0u32;
            while sift_preagg_dist_iter_next(&mut it, &mut v, &mut m) {
                let mut k = 0u32;
                while t < taken_s.len() && taken_s[t] == v {
                    t += 1;
                    k += 1;
                }
                if m == SIFT_PDIST_MULT_SAT && k > 0 {
                    sift_pg_base::guard::write_opt(saturated, true);
                    if k > 2 {
                        return false;
                    }
                } else if k > m {
                    return false;
                } else {
                    m -= k;
                }
                if m != 0 {
                    sift_preagg_set_put(&mut w, v, m);
                }
            }
            if it.bad || t != taken_s.len() {
                return false;
            }
            if !sift_preagg_set_next_pass(&mut w) {
                break;
            }
        }
        *kept = w.r;
        true
    }
}

/// Serializes a `SiftPreaggDistinct` accumulator into `dist` and returns its `SiftPreaggDistRef`.
///
/// # Safety
/// `dist` and `a` must be valid; `dict` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_distinct_write(
    dist: *mut SiftPartBuf,
    a: *mut SiftPreaggDistinct,
    dict: *const SiftDictEnc,
) -> SiftPreaggDistRef {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (dbuf, acc) = (&mut *dist, &mut *a);
        let mut r = SiftPreaggDistRef {
            off: dbuf.len as u32,
            len: 0,
            mode: 0,
            count: 0,
        };
        if let Some(d) = dict.as_ref() {
            if acc.over {
                r.mode = SIFT_PDIST_OVERFLOW;
                return r;
            }
            let bm = if acc.bm_bytes == 0 || acc.bm.is_null() {
                &[]
            } else {
                slice::from_raw_parts(acc.bm, usize::from(acc.bm_bytes))
            };
            let cnt: u32 = bm.iter().map(|&b| b.count_ones()).sum();
            let bytes = d.n.div_ceil(8);
            if cnt == 0 {
                r.mode = SIFT_PDIST_EMPTY;
            } else if cnt == 1 {
                for (i, &b) in bm.iter().enumerate() {
                    if b != 0 {
                        r.off = (i as u32) * 8 + b.trailing_zeros();
                        r.len = 0;
                        r.mode = SIFT_PDIST_INLINE_U32;
                        r.count = 1;
                        return r;
                    }
                }
            } else if (cnt as usize) <= SIFT_PAG_DIST_LIST_MAX && cnt * 4 < bytes {
                let mut codes = Vec::with_capacity((cnt as usize) * 4);
                let mut k = 0u32;
                for (i, &b) in bm.iter().enumerate() {
                    let mut bits = u32::from(b);
                    while bits != 0 && k < cnt {
                        let code = (i as u32) * 8 + bits.trailing_zeros();
                        codes.extend_from_slice(&code.to_le_bytes());
                        k += 1;
                        bits &= bits - 1;
                    }
                }
                let _ = part_buf_append(dbuf, &codes);
                r.mode = SIFT_PDIST_U32_LIST;
            } else if bytes <= u32::from(u16::MAX) {
                let _ = part_buf_append(dbuf, bm);
                let pad = (bytes as usize).saturating_sub(bm.len());
                if pad > 0 {
                    let zeros = vec![0u8; pad];
                    let _ = part_buf_append(dbuf, &zeros);
                }
                r.mode = SIFT_PDIST_DICT_BM;
            } else {
                acc.over = true;
                r.mode = SIFT_PDIST_OVERFLOW;
            }
        } else if acc.over {
            r.mode = SIFT_PDIST_OVERFLOW;
        } else {
            let n = usize::from(acc.n);
            let mut items: Vec<(i64, u32)> = Vec::with_capacity(n);
            if n > 0 && !acc.vals.is_null() {
                let mults = dist_mult_ptr(acc);
                for (i, &v) in sift_pg_base::guard::opt_slice(acc.vals, n)
                    .iter()
                    .enumerate()
                {
                    let c = *mults.add(i);
                    items.push((v, c));
                }
            }
            items.sort_unstable_by_key(|&(v, _)| v);
            let mut w = SiftPreaggSetWriter::zeroed();
            sift_preagg_set_begin(&mut w, dist);
            loop {
                for &(v, c) in &items {
                    sift_preagg_set_put(&mut w, v, c);
                }
                if !sift_preagg_set_next_pass(&mut w) {
                    break;
                }
            }
            return w.r;
        }
        let len = dbuf.len - u64::from(r.off);
        debug_assert!(len <= u64::from(u16::MAX));
        r.len = len as u16;
        r
    }
}

/// Remaps a dictionary-coded distinct set through `dict->row_codes`.
///
/// # Safety
/// `dist`, `ref_ptr`, `dict`, and `dict->row_codes` must be valid; `bytes` covers `ref_ptr.len`.
pub unsafe fn sift_preagg_distinct_remap(
    dist: *mut SiftPartBuf,
    ref_ptr: *const SiftPreaggDistRef,
    bytes: *const u8,
    dict: *const SiftDictEnc,
) -> SiftPreaggDistRef {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (r, d) = (*ref_ptr, &*dict);
        let mut remapped = SiftPreaggDistinct {
            n: 0,
            cap: 0,
            packed: false,
            over: false,
            bm_bytes: 0,
            vals: ptr::null_mut(),
            bm: ptr::null_mut(),
        };
        if r.mode == SIFT_PDIST_INLINE_U32 {
            let mapped = *d.row_codes.add(r.off as usize);
            sift_preagg_distinct_add(&mut remapped, i64::from(mapped), dict, 1);
        } else if r.mode == SIFT_PDIST_DICT_BM {
            let bslice = slice::from_raw_parts(bytes, usize::from(r.len));
            for (i, &b) in bslice.iter().enumerate() {
                let mut bits = u32::from(b);
                while bits != 0 {
                    let code = i * 8 + (bits.trailing_zeros() as usize);
                    let mapped = *d.row_codes.add(code);
                    sift_preagg_distinct_add(&mut remapped, i64::from(mapped), dict, 1);
                    bits &= bits - 1;
                }
            }
        } else {
            let bslice = slice::from_raw_parts(bytes, usize::from(r.len));
            for chunk in bslice.chunks_exact(4) {
                let code = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                let mapped = *d.row_codes.add(code as usize);
                sift_preagg_distinct_add(&mut remapped, i64::from(mapped), dict, 1);
            }
        }
        let res = sift_preagg_distinct_write(dist, &mut remapped, dict);
        if !remapped.bm.is_null() {
            host_free_ptr(remapped.bm);
        }
        res
    }
}
