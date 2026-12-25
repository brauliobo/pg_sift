//! Format 1 segment dictionary in-place search, hash/count/tsig verification, and substring scan
//! (`src/col/f1/seg/dict.c` part 2).

use core::cmp::Ordering;
use core::ffi::{c_char, c_int};
use core::ptr;

use sift_host::SiftError;

use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::am_table_ffi::f1_dict_order::{sift_cstr_matches, sift_cstrs_contains};
use crate::am_table_ffi::f1_dict_ser::sift_cdict_hash;
use crate::flip2_f1::ctest::{
    SIFT_COLOP_CONTAINS, SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_ICONTAINS,
    SIFT_COLOP_LE, SIFT_COLOP_LT, SIFT_COLOP_PREFIX, SIFT_COLOP_SUFFIX,
};
use crate::flip7_core_root::col_dictcache_api::{
    sift_cseg_bisect, sift_cseg_bisect_slots, sift_cseg_dict_heavy, sift_cseg_dict_spent,
};
use crate::r3_f1_bm_ffi::seg::dict::{
    BISECT_MIN, cdict_hash_cb, cdict_hash_pos, cdict_hash_slots, cseg_dict_perm_read_impl,
    dict_count_head, dict_count_nb, look_code_str_impl,
};
use crate::r3_f1_bm_ffi::seg::seg_core::seg_read_impl;
use crate::r3_f1_bm_ffi::seg::vers_live::look_load_impl;
use crate::r3_f1_bm_ffi::seg::{
    BISECT_NOSTR, BISECT_STR, BisectSlotC, DICT_BLOCK, DICT_PARSE_COST, DICT_READ_COST,
    DICT_ZSTD_COST, DictLookC, SiftCBisectSlotsC, head_cached, seg_corrupt,
};

pub(super) const DICT_PARSE_AFTER: u32 = 32;
pub(super) const HASH_WINDOW: u32 = 32;
pub(super) const SIG_CHUNK: u32 = 64 * 1024;
pub(super) const COUNT_PACKED_MAX: usize = DICT_BLOCK * 32 / 8;

#[inline]
pub(super) fn colop_scans(op: c_int) -> bool {
    (op as u32) == SIFT_COLOP_CONTAINS
        || (op as u32) == SIFT_COLOP_ICONTAINS
        || (op as u32) == SIFT_COLOP_SUFFIX
}

#[inline]
pub(super) fn tsig_bit(tri: &[u8], lg: u32) -> u32 {
    let x = u32::from(tri[0]) | (u32::from(tri[1]) << 8) | (u32::from(tri[2]) << 16);
    x.wrapping_mul(0x9E37_79B1u32) >> (32 - lg)
}

#[inline]
pub(super) unsafe fn look_slot(l: &DictLookC, pos: u32) -> *mut BisectSlotC {
    if l.slots.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `l.slots` points to `SiftCBisectSlotsC` followed by `mask + 1` `BisectSlotC`s.
    unsafe {
        let sl = l.slots.cast::<SiftCBisectSlotsC>();
        let idx = ((pos.wrapping_mul(0x9E37_79B1u32)) >> 8) & (*sl).mask;
        sl.cast::<u8>()
            .add(4)
            .cast::<BisectSlotC>()
            .add(idx as usize)
    }
}

pub(super) unsafe fn look_perm(l: *const DictLookC, pos: u32) -> Result<u32, SiftError> {
    // SAFETY: `l` is valid.
    let lr = unsafe { &*l };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_slot`.
    let s = unsafe { look_slot(lr, pos) };
    // SAFETY: `s` is valid and non-null per caller contract.
    if !s.is_null() && unsafe { (*s).pos1 } == pos + 1 {
        // SAFETY: `s` is valid and non-null per caller contract.
        return Ok(unsafe { (*s).code });
    }
    if !lr.bc.is_null() {
        // SAFETY: updates spent cost in bisect cache.
        unsafe { (*lr.bc).spent += DICT_READ_COST };
    }
    let mut code = 0u32;
    // SAFETY: reads 1 code from perm array.
    unsafe { cseg_dict_perm_read_impl(l, pos, 1, &mut code)? };
    if code >= lr.n {
        return Err(seg_corrupt(format!(
            "The order of the dictionary of leaf {} names code {code} of {}.",
            lr.col, lr.n
        )));
    }
    Ok(code)
}

pub(super) unsafe fn look_sorted_bytes(
    l: *mut DictLookC,
    pos: u32,
) -> Result<(*const u8, usize), SiftError> {
    // SAFETY: `l` is valid.
    let lr = unsafe { &mut *l };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_slot`.
    let s = unsafe { look_slot(lr, pos) };
    // SAFETY: `s` is valid and non-null per caller contract.
    if !s.is_null() && unsafe { (*s).pos1 } == pos + 1 {
        // SAFETY: `s` is valid and properly aligned per caller contract.
        let sr = unsafe { &mut *s };
        sr.hits = sr.hits.saturating_add(1);
        if sr.len != BISECT_NOSTR {
            return Ok((sr.str_buf.as_ptr().cast(), usize::from(sr.len)));
        }
        let mut slen = 0u32;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_code_str_impl`.
        let ptr = unsafe { look_code_str_impl(l, sr.code, &mut slen, lr.buf.as_mut_ptr())? };
        return Ok((ptr.cast(), slen as usize));
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_perm`.
    let code = unsafe { look_perm(l, pos)? };
    let mut slen = 0u32;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_code_str_impl`.
    let ptr = unsafe { look_code_str_impl(l, code, &mut slen, lr.buf.as_mut_ptr())? };
    if !s.is_null() {
        // SAFETY: `s` is valid and properly aligned per caller contract.
        let sr = unsafe { &mut *s };
        if sr.pos1 == 0 || sr.hits == 0 {
            sr.pos1 = pos + 1;
            sr.code = code;
            sr.hits = 0;
            sr.len = if (slen as usize) <= BISECT_STR {
                slen as u16
            } else {
                BISECT_NOSTR
            };
            if sr.len != BISECT_NOSTR {
                // SAFETY: `slen <= BISECT_STR`.
                unsafe {
                    ptr::copy_nonoverlapping(
                        ptr.cast::<u8>(),
                        sr.str_buf.as_mut_ptr().cast(),
                        slen as usize,
                    );
                }
            }
        } else {
            sr.hits -= 1;
        }
    }
    Ok((ptr.cast(), slen as usize))
}

pub(super) unsafe fn look_cache(l: *mut DictLookC) {
    // SAFETY: `l` is valid.
    let lr = unsafe { &mut *l };
    if !lr.bc_tried {
        lr.bc_tried = true;
        if lr.n >= BISECT_MIN && head_cached() {
            if lr.bc.is_null() {
                // SAFETY: obtains backend bisect entry.
                lr.bc = unsafe { sift_cseg_bisect(lr.seg.cast(), lr.col) }.cast();
            }
            // SAFETY: obtains backend bisect slots table.
            lr.slots = unsafe { sift_cseg_bisect_slots(lr.seg.cast(), lr.col, lr.n) };
        }
    }
}

pub(super) unsafe fn sorted_cmp(
    l: *mut DictLookC,
    pos: u32,
    key: &[u8],
) -> Result<Ordering, SiftError> {
    // SAFETY: fetches string at `pos`.
    let (p, n) = unsafe { look_sorted_bytes(l, pos)? };
    // SAFETY: `p` is valid for `n` bytes until next `look_sorted_bytes`.
    let s = unsafe { core::slice::from_raw_parts(p, n) };
    Ok(s.cmp(key))
}

pub(super) unsafe fn sorted_bound(
    l: *mut DictLookC,
    key: &[u8],
    upper: bool,
) -> Result<u32, SiftError> {
    // SAFETY: `l` is valid.
    let mut lo = 0u32;
    // SAFETY: `l` is valid and non-null per caller contract.
    let mut hi = unsafe { (*l).n };
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sorted_cmp`.
        let ord = unsafe { sorted_cmp(l, mid, key)? };
        let go_right = if upper {
            ord != Ordering::Greater
        } else {
            ord == Ordering::Less
        };
        if go_right {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(lo)
}

pub(super) unsafe fn sorted_range(
    l: *mut DictLookC,
    op: c_int,
    c: &SiftColValueC,
) -> Result<(u32, u32), SiftError> {
    // SAFETY: `c.as_str_ptr()` is valid for `c.len` bytes.
    let key = if c.len == 0 {
        &[][..]
    } else {
        // SAFETY: `c.as_str_ptr()` is valid and readable for the slice length.
        unsafe { core::slice::from_raw_parts(c.as_str_ptr(), c.len as usize) }
    };
    // SAFETY: `l` is valid and non-null per caller contract.
    let n = unsafe { (*l).n };
    match op as u32 {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sorted_bound`.
        SIFT_COLOP_LT => Ok((0, unsafe { sorted_bound(l, key, false)? })),
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sorted_bound`.
        SIFT_COLOP_LE => Ok((0, unsafe { sorted_bound(l, key, true)? })),
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sorted_bound`.
        SIFT_COLOP_GT => Ok((unsafe { sorted_bound(l, key, true)? }, n)),
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sorted_bound`.
        SIFT_COLOP_GE => Ok((unsafe { sorted_bound(l, key, false)? }, n)),
        SIFT_COLOP_PREFIX => {
            if key.is_empty() {
                return Ok((0, n));
            }
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sorted_bound`.
            let from = unsafe { sorted_bound(l, key, false)? };
            // Next lexicographic prefix (increment last byte < 0xFF).
            let mut next = key.to_vec();
            while let Some(last) = next.last_mut() {
                if *last < u8::MAX {
                    *last += 1;
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sorted_bound`.
                    let to = unsafe { sorted_bound(l, &next, false)? };
                    return Ok((from, to));
                }
                next.pop();
            }
            Ok((from, n))
        }
        _ => Ok((0, n)),
    }
}

pub(super) unsafe fn look_find_hash(
    l: *mut DictLookC,
    s: *const c_char,
    len: u32,
) -> Result<i64, SiftError> {
    // SAFETY: `l` and `s` are valid.
    let lr = unsafe { &mut *l };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cdict_hash`.
    let h = unsafe { sift_cdict_hash(s, len) };
    let ns = cdict_hash_slots(lr.n);
    let cb = cdict_hash_cb(lr.n);
    let fp = (h as u32) & (u32::MAX >> cb);
    let mut i = cdict_hash_pos(h, ns);
    let mut win = [0u32; HASH_WINDOW as usize];
    let needle = if len == 0 {
        &[][..]
    } else {
        // SAFETY: `s.cast::<u8>()` is valid and readable for the slice length.
        unsafe { core::slice::from_raw_parts(s.cast::<u8>(), len as usize) }
    };
    let mut probed = 0u32;
    while probed < ns {
        let k = HASH_WINDOW.min(ns - i);
        // SAFETY: reads hash slot window.
        unsafe {
            seg_read_impl(
                lr.seg,
                lr.hash_at + u64::from(i) * 4,
                (k as usize) * 4,
                win.as_mut_ptr().cast(),
            )?
        };
        for &slot in win.iter().take(k as usize) {
            probed += 1;
            if slot == 0 {
                return Ok(-1);
            }
            if (slot >> cb) != fp {
                continue;
            }
            let code = (slot & (u32::MAX >> (32 - cb))) - 1;
            if code >= lr.n {
                return Err(seg_corrupt(format!(
                    "The hash of the dictionary of leaf {} names code {code} of {}.",
                    lr.col, lr.n
                )));
            }
            let loads = lr.loads;
            let mut slen = 0u32;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_code_str_impl`.
            let str_ptr = unsafe { look_code_str_impl(l, code, &mut slen, lr.buf.as_mut_ptr())? };
            let cost = if lr.loads != loads {
                DICT_ZSTD_COST
            } else {
                DICT_READ_COST
            };
            // SAFETY: accounts lookup cost.
            unsafe { sift_cseg_dict_spent(lr.seg.cast(), lr.col, cost) };
            if slen == len {
                let hay = if slen == 0 {
                    &[][..]
                } else {
                    // SAFETY: `str_ptr.cast::<u8>()` is valid and readable for the slice length.
                    unsafe { core::slice::from_raw_parts(str_ptr.cast::<u8>(), slen as usize) }
                };
                if hay == needle {
                    return Ok(i64::from(code));
                }
            }
        }
        i = if i + k == ns { 0 } else { i + k };
    }
    Ok(-1)
}

pub(super) unsafe fn look_contains(
    l: *mut DictLookC,
    op: c_int,
    c: *const SiftColValueC,
    nvals: c_int,
    lut: *mut u64,
    passed_out: &mut u32,
) -> Result<u32, SiftError> {
    // SAFETY: `l` and `c` are valid.
    let lr = unsafe { &mut *l };
    // SAFETY: `c` is valid and properly aligned per caller contract.
    let cr = unsafe { &*c };
    let nbits = if lr.sig_at != 0 && (op as u32) == SIFT_COLOP_CONTAINS && cr.len >= 3 {
        (cr.len - 2) as usize
    } else {
        0
    };
    let sigbytes = if lr.sig_at != 0 {
        (1u32 << lr.sig_lg) / 8
    } else {
        0
    };
    let per = if nbits > 0 {
        (SIG_CHUNK / sigbytes).max(1)
    } else {
        1
    };
    let mut bits = Vec::new();
    let mut sig = Vec::new();
    if nbits > 0 {
        // SAFETY: `cr.as_str_ptr()` has `cr.len >= 3` bytes.
        let s = unsafe { core::slice::from_raw_parts(cr.as_str_ptr(), cr.len as usize) };
        bits.reserve(nbits);
        for j in 0..nbits {
            bits.push(tsig_bit(&s[j..j + 3], lr.sig_lg));
        }
        sig.resize((per as usize) * (sigbytes as usize), 0u8);
    }
    let nblks = lr.n.div_ceil(DICT_BLOCK as u32);
    let mut count = 0u32;
    let mut first = 0u32;
    let mut got = 0u32;
    *passed_out = 0;
    let mut off = [0u32; DICT_BLOCK + 1];
    for b in 0..nblks {
        let cnt = (DICT_BLOCK as u32).min(lr.n - b * (DICT_BLOCK as u32));
        if nbits > 0 {
            if b >= first + got {
                first = b;
                got = per.min(nblks - b);
                // SAFETY: reads trigram signature chunk.
                unsafe {
                    seg_read_impl(
                        lr.seg,
                        lr.sig_at + u64::from(b) * u64::from(sigbytes),
                        (got as usize) * (sigbytes as usize),
                        sig.as_mut_ptr(),
                    )?
                };
            }
            let sbase = ((b - first) as usize) * (sigbytes as usize);
            let sb = &sig[sbase..sbase + (sigbytes as usize)];
            let mut may = true;
            for &bit in &bits {
                if ((sb[(bit >> 3) as usize] >> (bit & 7)) & 1) == 0 {
                    may = false;
                    break;
                }
            }
            if !may {
                continue;
            }
        }
        *passed_out += 1;
        if lr.blkno != b {
            // SAFETY: decodes block `b`.
            unsafe { look_load_impl(lr, b)? };
        }
        for (slot, &boff) in off
            .iter_mut()
            .zip(lr.blkoff.iter())
            .take((cnt as usize) + 1)
        {
            *slot = u32::from(boff);
        }
        if (op as u32) == SIFT_COLOP_SUFFIX {
            let mut w = 0u64;
            for i in 0..(cnt as usize) {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cstr_matches`.
                let ok = unsafe {
                    sift_cstr_matches(
                        op,
                        lr.blkraw.as_ptr().add(off[i] as usize).cast(),
                        off[i + 1] - off[i],
                        c,
                    )
                };
                if ok {
                    w |= 1u64 << i;
                }
            }
            // SAFETY: `lut.add` is valid and within bounds per caller contract.
            unsafe { *lut.add(b as usize) = w };
        } else {
            // SAFETY: scans block strings into `lut[b]`.
            unsafe {
                sift_cstrs_contains(
                    lut.add(b as usize),
                    lr.blkraw.as_ptr().cast(),
                    off.as_ptr(),
                    cnt,
                    op,
                    c,
                    nvals,
                );
            }
        }
        // SAFETY: `lut.add` is valid and within bounds per caller contract.
        count += unsafe { *lut.add(b as usize) }.count_ones();
    }
    if lr.sig_at != 0 && (*passed_out) * 2 > nblks {
        // SAFETY: notifies dict cache that tsig filtering was ineffective.
        unsafe { sift_cseg_dict_heavy(lr.seg.cast(), lr.col, u64::from(lr.n) * DICT_PARSE_COST) };
    }
    Ok(count)
}

pub(super) unsafe fn count_block(
    l: &DictLookC,
    b: u32,
    base_out: &mut u32,
    vals: &mut [u32; DICT_BLOCK],
) -> Result<(), SiftError> {
    let mut rec = [0u32; 4];
    let mut cmin = 0u8;
    // SAFETY: reads block count header and minimum.
    unsafe {
        seg_read_impl(
            l.seg,
            l.cum_at + u64::from(b) * 8,
            16,
            rec.as_mut_ptr().cast(),
        )?;
        seg_read_impl(
            l.seg,
            l.cum_at + 8 * u64::from(dict_count_nb(l.n) + 1) + u64::from(b),
            1,
            &mut cmin,
        )?;
    }
    let bytes = rec[3].wrapping_sub(rec[1]);
    if rec[3] < rec[1]
        || !bytes.is_multiple_of(8)
        || (bytes as usize) > COUNT_PACKED_MAX
        || rec[2] < rec[0]
    {
        return Err(seg_corrupt(format!(
            "The row counts of the dictionary of leaf {} are malformed at block {b}.",
            l.col
        )));
    }
    let mut buf = [0u8; COUNT_PACKED_MAX + 8];
    if bytes > 0 {
        // SAFETY: reads packed bit deltas.
        unsafe {
            seg_read_impl(
                l.seg,
                l.cum_at + dict_count_head(l.n) + u64::from(rec[1]),
                bytes as usize,
                buf.as_mut_ptr(),
            )?
        };
    }
    *base_out = rec[0];
    vals.fill(u32::from(cmin));
    let w = bytes / 8;
    if w > 0 {
        let mask = ((1u64 << w) - 1) as u32;
        for (i, slot) in vals.iter_mut().enumerate() {
            let bit = (i as u32) * w;
            let byte = (bit / 8) as usize;
            let x = u64::from_ne_bytes([
                buf[byte],
                buf[byte + 1],
                buf[byte + 2],
                buf[byte + 3],
                buf[byte + 4],
                buf[byte + 5],
                buf[byte + 6],
                buf[byte + 7],
            ]);
            *slot += ((x >> (bit % 8)) as u32) & mask;
        }
    }
    Ok(())
}

pub(super) unsafe fn look_cum(l: &DictLookC, pos: u32) -> Result<u32, SiftError> {
    let b = pos / (DICT_BLOCK as u32);
    if pos.is_multiple_of(DICT_BLOCK as u32) {
        let mut base = 0u32;
        // SAFETY: reads cumulative base for block `b`.
        unsafe {
            seg_read_impl(
                l.seg,
                l.cum_at + u64::from(b) * 8,
                4,
                (&mut base as *mut u32).cast(),
            )?
        };
        return Ok(base);
    }
    let mut base = 0u32;
    let mut vals = [0u32; DICT_BLOCK];
    // SAFETY: decodes block `b`.
    unsafe { count_block(l, b, &mut base, &mut vals)? };
    for &v in vals.iter().take((pos % (DICT_BLOCK as u32)) as usize) {
        base += v;
    }
    Ok(base)
}

pub(super) unsafe fn dict_places(
    l: *mut DictLookC,
    op: c_int,
    c: &SiftColValueC,
) -> Result<(u32, u32), SiftError> {
    // SAFETY: initializes bisect cache.
    unsafe { look_cache(l) };
    if (op as u32) == SIFT_COLOP_EQ {
        let key = if c.len == 0 {
            &[][..]
        } else {
            // SAFETY: `c.as_str_ptr()` is valid and readable for the slice length.
            unsafe { core::slice::from_raw_parts(c.as_str_ptr(), c.len as usize) }
        };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sorted_bound`.
        let from = unsafe { sorted_bound(l, key, false)? };
        // SAFETY: `l` is valid and non-null per caller contract.
        let to = if from < unsafe { (*l).n }
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sorted_cmp`.
            && unsafe { sorted_cmp(l, from, key)? } == Ordering::Equal
        {
            from + 1
        } else {
            from
        };
        Ok((from, to))
    } else {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sorted_range`.
        unsafe { sorted_range(l, op, c) }
    }
}

pub use super::dict_search_ffi::*;
