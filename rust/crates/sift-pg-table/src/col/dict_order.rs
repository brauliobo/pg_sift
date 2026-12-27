//! Format 1 string dictionary sorting, binary search, and pattern matching (`dict/order.c`).

use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::{
    SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_ICONTAINS,
    SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COL_CMP_NOTCONTAINS, SIFT_COL_CMP_PREFIX,
    SIFT_COL_CMP_SUFFIX,
};
use sift_pg_base::guard::opt_slice;

use crate::col::dict::{SiftCDictC, SiftCSortedC, SiftColValueC, cdict_len, cdict_slice};
use crate::host_helpers::host_alloc;
use sift_pg_core::shred::{sift_like_find, sift_like_needle_borrow};

const DICT_SORT_AFTER: u32 = 16;
const DICT_SORT_AFTER_SHARED: u32 = 1;
const DICT_SORT_MIN: u32 = 1024;
/// Compares two byte slices in lexicographic byte order (`sift_cstr_cmp`).
///
/// # Safety
/// `a` and `b` must be readable for `alen` and `blen` bytes respectively.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cstr_cmp(
    a: *const c_char,
    alen: u32,
    b: *const c_char,
    blen: u32,
) -> c_int {
    // SAFETY: `a` readable for `alen` bytes.
    // SAFETY: `b` readable for `blen` bytes.
    let (sa, sb) = unsafe {
        (
            opt_slice(a.cast::<u8>(), alen as usize),
            opt_slice(b.cast::<u8>(), blen as usize),
        )
    };
    match sa.cmp(sb) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// # Safety
/// `s` readable for `len` bytes; `c` valid `SiftColValueC`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cstr_matches(
    op: c_int,
    s: *const c_char,
    len: u32,
    c: *const SiftColValueC,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if c.is_null() {
            return false;
        }
        let (cr, sa) = (&*c, opt_slice(s.cast::<u8>(), len as usize));
        let sb = opt_slice(cr.as_str_ptr(), cr.len as usize);
        match op as u32 {
            SIFT_COL_CMP_LT => sa < sb,
            SIFT_COL_CMP_LE => sa <= sb,
            SIFT_COL_CMP_GT => sa > sb,
            SIFT_COL_CMP_GE => sa >= sb,
            SIFT_COL_CMP_SUFFIX => sa.ends_with(sb),
            _ => sa.starts_with(sb),
        }
    }
}

/// Sorts `d.sorted` in bytewise order of the dictionary's strings.
///
/// # Safety
/// `d` must be a valid `SiftCDictC`.
pub unsafe fn cdict_sort(d: *mut SiftCDictC) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if d.is_null() {
            return;
        }
        let dr = &mut *d;
        let n = dr.n as usize;
        let mut codes: Vec<u32> = (0..dr.n).collect();
        codes.sort_unstable_by(|&a, &b| cdict_slice(dr, a).cmp(cdict_slice(dr, b)));
        let sorted = host_alloc(dr.mcxt, n * 4, 4, false).cast::<u32>();
        if !sorted.is_null() && n > 0 {
            ptr::copy_nonoverlapping(codes.as_ptr(), sorted, n);
        }
        dr.sorted = sorted;
        if let Some(cb) = dr.built {
            cb(d, dr.built_arg);
        }
    }
}

/// # Safety
/// `s` and `c` must be valid pointers.
pub unsafe fn sift_csorted_bound(
    s: *const SiftCSortedC,
    c: *const SiftColValueC,
    after: bool,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if s.is_null() || c.is_null() {
            return 0;
        }
        let (sr, cr) = (&*s, &*c);
        let mut lo = 0u32;
        let mut hi = sr.n;
        while lo < hi {
            let m = lo + (hi - lo) / 2;
            let mut len = 0u32;
            let p = (sr.str_fn)(sr.ctx, m, &mut len);
            let cmp = sift_cstr_cmp(p, len, cr.as_str_ptr().cast::<c_char>(), cr.len);
            let go_right = if after { cmp <= 0 } else { cmp < 0 };
            if go_right {
                lo = m + 1;
            } else {
                hi = m;
            }
        }
        lo
    }
}

/// # Safety
/// `s`, `c`, `from`, `to` must be valid pointers.
pub unsafe fn sift_csorted_range(
    s: *const SiftCSortedC,
    op: c_int,
    c: *const SiftColValueC,
    from: &mut u32,
    to: &mut u32,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if s.is_null() || c.is_null() {
            return;
        }
        let sr = &*s;
        let (f, t) = match op as u32 {
            SIFT_COL_CMP_LT => (0, sift_csorted_bound(s, c, false)),
            SIFT_COL_CMP_LE => (0, sift_csorted_bound(s, c, true)),
            SIFT_COL_CMP_GT => (sift_csorted_bound(s, c, true), sr.n),
            SIFT_COL_CMP_GE => (sift_csorted_bound(s, c, false), sr.n),
            _ => {
                let mut lo = sift_csorted_bound(s, c, false);
                let start = lo;
                let mut hi = sr.n;
                while lo < hi {
                    let m = lo + (hi - lo) / 2;
                    let mut len = 0u32;
                    let p = (sr.str_fn)(sr.ctx, m, &mut len);
                    if sift_cstr_matches(SIFT_COL_CMP_PREFIX as c_int, p, len, c) {
                        lo = m + 1;
                    } else {
                        hi = m;
                    }
                }
                (start, lo)
            }
        };
        *from = f;
        *to = t;
    }
}

unsafe extern "C" fn mem_str(ctx: *const c_void, pos: u32, len: *mut u32) -> *const c_char {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let d = &*ctx.cast::<SiftCDictC>();
        let code = *d.sorted.add(pos as usize);
        sift_cdict_str(d, code, len)
    }
}

/// # Safety
/// `d` must have `d.sorted` populated; `s` must be readable for `len` bytes.
pub unsafe extern "C" fn sift_cdict_find_ordered(
    d: *const SiftCDictC,
    s: *const c_char,
    len: u32,
) -> i64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if d.is_null() {
            return -1;
        }
        let dr = &*d;
        let order = SiftCSortedC {
            n: dr.n,
            str_fn: mem_str,
            ctx: d.cast(),
        };
        let val = SiftColValueC {
            v: s as usize,
            len,
            lo: 0,
            isnull: false,
            overflow: false,
            xp: ptr::null(),
            xplen: 0,
            tag: 0,
        };
        let pos = sift_csorted_bound(&order, &val, false);
        if pos < dr.n {
            let mut slen = 0u32;
            let sp = mem_str(order.ctx, pos, &mut slen);
            if sift_cstr_cmp(sp, slen, s, len) == 0 {
                return i64::from(*dr.sorted.add(pos as usize));
            }
        }
        -1
    }
}

/// # Safety
/// `out` must have `ceil(n / 64)` writable u64s; `off` has `n + 1` entries into `bytes`;
/// `c` has `nvals` valid `SiftColValueC` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cstrs_contains(
    out: *mut u64,
    bytes: *const c_char,
    off: *const u32,
    n: u32,
    op: c_int,
    c: *const SiftColValueC,
    nvals: c_int,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if out.is_null() || c.is_null() {
            return;
        }
        let nw = (n as usize).div_ceil(64);
        if nw == 0 {
            return;
        }
        let out_words = core::slice::from_raw_parts_mut(out, nw);
        out_words.fill(0);
        let c0 = &*c;
        let fold = op as u32 == SIFT_COL_CMP_ICONTAINS;
        let needle_bytes = opt_slice(c0.as_str_ptr(), c0.len as usize);
        let mut needle_buf = needle_bytes.to_vec();
        let mut nd = core::mem::MaybeUninit::zeroed();

        sift_like_needle_borrow(
            nd.as_mut_ptr(),
            needle_buf.as_mut_ptr(),
            needle_buf.len() as u32,
            fold,
        );

        let nd = nd.assume_init();

        let mut scratch = Vec::new();
        let (c1, c2) = if nvals >= 3 {
            let v1 = &*c.add(1);
            let v2 = &*c.add(2);
            let s1 = if v1.len == 0 || v1.as_str_ptr().is_null() {
                &[][..]
            } else {
                core::slice::from_raw_parts(v1.as_str_ptr(), v1.len as usize)
            };
            let s2 = if v2.len == 0 || v2.as_str_ptr().is_null() {
                &[][..]
            } else {
                core::slice::from_raw_parts(v2.as_str_ptr(), v2.len as usize)
            };
            (Some(s1), Some(s2))
        } else {
            (None, None)
        };

        for s_idx in 0..(n as usize) {
            let (o0, o1) = (*off.add(s_idx) as usize, *off.add(s_idx + 1) as usize);
            let slen = o1 - o0;
            let hay = if slen == 0 || bytes.is_null() {
                &[][..]
            } else {
                core::slice::from_raw_parts(bytes.cast::<u8>().add(o0), slen)
            };
            let mut matched = if needle_buf.is_empty() {
                true
            } else {
                sift_like_find(&nd, hay.as_ptr(), hay.len()) >= 0
            };
            if let (Some(rep1), Some(rep2)) = (c1, c2) {
                let has_special = hay.windows(2).any(|w| w == [0xC4, 0xB0])
                    || hay.windows(3).any(|w| w == [0xE2, 0x84, 0xAA]);
                if has_special {
                    scratch.clear();
                    let mut i = 0usize;
                    while i < hay.len() {
                        if i + 1 < hay.len() && hay[i] == 0xC4 && hay[i + 1] == 0xB0 {
                            scratch.extend_from_slice(rep1);
                            i += 2;
                        } else if i + 2 < hay.len()
                            && hay[i] == 0xE2
                            && hay[i + 1] == 0x84
                            && hay[i + 2] == 0xAA
                        {
                            scratch.extend_from_slice(rep2);
                            i += 3;
                        } else {
                            scratch.push(hay[i]);
                            i += 1;
                        }
                    }
                    matched = sift_like_find(&nd, scratch.as_ptr(), scratch.len()) >= 0;
                }
            }
            if matched {
                out_words[s_idx >> 6] |= 1u64 << (s_idx & 63);
            }
        }
    }
}

/// # Safety
/// `d`, `c` (`nvals`), and `lut` (`ceil(d.n / 64)` u64s) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdict_match(
    d: *mut SiftCDictC,
    op: c_int,
    c: *const SiftColValueC,
    nvals: c_int,
    lut: *mut u64,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if d.is_null() || c.is_null() || lut.is_null() {
            return 0;
        }
        let dr = &mut *d;
        let nw = (dr.n as usize).div_ceil(64);
        if op as u32 == SIFT_COL_CMP_NOTCONTAINS {
            let count = sift_cdict_match(d, SIFT_COL_CMP_CONTAINS as c_int, c, nvals, lut);
            let words = core::slice::from_raw_parts_mut(lut, nw);
            for w in words.iter_mut() {
                *w = !*w;
            }
            if dr.n % 64 != 0 && nw > 0 {
                words[(dr.n / 64) as usize] &= (1u64 << (dr.n % 64)) - 1;
            }
            return dr.n - count;
        }
        if !dr.look.is_null() {
            return ((*dr.look).match_fn)(dr.look, op, c, nvals, lut);
        }
        if op as u32 == SIFT_COL_CMP_CONTAINS || op as u32 == SIFT_COL_CMP_ICONTAINS {
            sift_cstrs_contains(lut, dr.bytes.cast::<c_char>(), dr.off, dr.n, op, c, nvals);

            let words = core::slice::from_raw_parts(lut, nw);
            return words.iter().map(|w| w.count_ones()).sum();
        }
        let sort_after = if dr.built.is_some() {
            DICT_SORT_AFTER_SHARED
        } else {
            DICT_SORT_AFTER
        };
        if op as u32 != SIFT_COL_CMP_SUFFIX && dr.sorted.is_null() && dr.n >= DICT_SORT_MIN {
            let prev = dr.tests;
            dr.tests += 1;
            if prev >= sort_after {
                cdict_sort(d);
            }
        }
        let words = core::slice::from_raw_parts_mut(lut, nw);
        if dr.sorted.is_null() || op as u32 == SIFT_COL_CMP_SUFFIX {
            let mut count = 0u32;
            for k in 0..dr.n {
                let s = cdict_slice(dr, k);
                let ok = sift_cstr_matches(op, s.as_ptr().cast::<c_char>(), s.len() as u32, c);
                if ok {
                    words[(k >> 6) as usize] |= 1u64 << (k & 63);
                    count += 1;
                }
            }
            return count;
        }
        let order = SiftCSortedC {
            n: dr.n,
            str_fn: mem_str,
            ctx: d.cast(),
        };
        let mut from = 0u32;
        let mut to = 0u32;
        sift_csorted_range(&order, op, c, &mut from, &mut to);
        for i in from..to {
            let code = *dr.sorted.add(i as usize);
            words[(code >> 6) as usize] |= 1u64 << (code & 63);
        }
        to - from
    }
}

/// # Safety
/// `d` must be valid with `code < d.n`; `len` must be valid writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdict_str(
    d: *const SiftCDictC,
    code: u32,
    len: *mut u32,
) -> *const c_char {
    // SAFETY: caller guarantees valid `d`, `code < d.n`, and writable `len`.
    unsafe {
        let dr = &*d;
        *len = cdict_len(dr, code);
        dr.bytes
            .add(*dr.off.add(code as usize) as usize)
            .cast::<c_char>()
    }
}

/// # Safety
/// `d` must be valid with `code < d.n`; `len` must be valid writable.
pub unsafe extern "C" fn sift_cdict_get(
    d: *const SiftCDictC,
    code: u32,
    len: *mut u32,
) -> *const c_char {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let dr = &*d;
        if !dr.look.is_null() {
            ((*dr.look).str_fn)(dr.look, code, len)
        } else {
            sift_cdict_str(d, code, len)
        }
    }
}
