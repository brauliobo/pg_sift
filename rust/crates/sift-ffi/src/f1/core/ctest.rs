//! C-ABI FFI exports for Format 1 chunk tests (`src/col/f1/enc/enc.h`, `src/col/api/predicate.h`),
//! replacing `src/col/f1/ctest.c`.

use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLS_VAR;

use sift_codec::f8_key;

use crate::am_table_ffi::col_api::SiftColDef;
use crate::am_table_ffi::f1_dict::{SiftCDictC, SiftColValueC, sift_cdict_find};
use crate::am_table_ffi::f1_dict_order::sift_cdict_match;
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::f1::core::{
    SIFT_COLZ_INLINE, SIFT_COLZ_OVERFLOW, SiftCZoneC, bit_test, str_prefix, swar_popcount64,
};

pub(crate) use sift_abi::col::SIFT_COLOP_CONTAINS;
pub(crate) use sift_abi::col::SIFT_COLOP_EQ;
pub(crate) use sift_abi::col::SIFT_COLOP_GE;
pub(crate) use sift_abi::col::SIFT_COLOP_GT;
pub(crate) use sift_abi::col::SIFT_COLOP_ICONTAINS;
pub(crate) use sift_abi::col::SIFT_COLOP_IN;
pub(crate) use sift_abi::col::SIFT_COLOP_ISNULL;
pub(crate) use sift_abi::col::SIFT_COLOP_LE;
pub(crate) use sift_abi::col::SIFT_COLOP_LT;
pub(crate) use sift_abi::col::SIFT_COLOP_NE;
pub(crate) use sift_abi::col::SIFT_COLOP_NOTCONTAINS;
pub(crate) use sift_abi::col::SIFT_COLOP_NOTIN;
pub(crate) use sift_abi::col::SIFT_COLOP_NOTNULL;
pub(crate) use sift_abi::col::SIFT_COLOP_PREFIX;
pub(crate) use sift_abi::col::SIFT_COLOP_SUFFIX;

pub(crate) const SIFT_CT_NONE: u32 = 0;
pub(crate) const SIFT_CT_NONNULL: u32 = 1;
pub(crate) const SIFT_CT_RANGE: u32 = 2;
pub(crate) const SIFT_CT_NRANGE: u32 = 3;
pub(crate) const SIFT_CT_LUT: u32 = 4;
pub(crate) const SIFT_CT_ISNULL: u32 = 5;
pub(crate) const SIFT_CT_NOTNULL: u32 = 6;
pub(crate) const SIFT_CT_SET: u32 = 7;
pub(crate) const SIFT_CT_NSET: u32 = 8;
pub(crate) const SIFT_CT_STRS: u32 = 9;

const SIFT_CSTRSET_MIN: usize = 8;

/// C-ABI mirror of `SiftColPred` in `src/col/api/source.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColPredC {
    pub col: c_int,
    pub op: c_int,
    pub nvals: c_int,
    pub vals: *const SiftColValueC,
    pub collid: u32,
    pub exc_pass: bool,
}

/// C-ABI mirror of `SiftCStrSet` in `src/col/f1/ctest.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCStrSetC {
    pub n: c_int,
    pub v: *mut *const SiftColValueC,
}

/// C-ABI mirror of `SiftCTest` in `src/col/api/predicate.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCTestC {
    pub kind: u32,
    pub lo: i64,
    pub hi: i64,
    pub set: *const i64,
    pub nset: u32,
    pub chain: bool,
    pub chain_c: u64,
    pub chain_flip: u64,
    pub chain_bmin: u64,
    pub chain_bmax: u64,
    pub lut: *const u64,
    pub lutbits: u32,
    pub fold: [u64; 4],
    pub fold_valid: bool,
    pub pred: *const SiftColPredC,
    pub strset: *const SiftCStrSetC,
}

#[inline]
pub(crate) const fn col_nwords(n: u32) -> usize {
    (n as usize).div_ceil(512) * 8
}

#[inline]
fn set_has(t: &SiftCTestC, k: i64) -> bool {
    if t.set.is_null() || t.nset == 0 {
        return false;
    }
    // SAFETY: `t.set` holds `t.nset` sorted `i64` entries.
    let s = unsafe { slice::from_raw_parts(t.set, t.nset as usize) };
    s.binary_search(&k).is_ok()
}

fn ctest_range(t: &mut SiftCTestC, lo: i64, hi: i64) {
    t.kind = if lo > hi { SIFT_CT_NONE } else { SIFT_CT_RANGE };
    t.lo = lo;
    t.hi = hi;
}

fn ctest_chain(t: &mut SiftCTestC) {
    t.chain = false;
    let n = t.nset as usize;
    if n < 9 || t.set.is_null() {
        return;
    }
    // SAFETY: `t.set` holds `n` sorted `i64` entries.
    let s = unsafe { slice::from_raw_parts(t.set, n) };
    if (s[n - 1] < 0) != (s[0] < 0) {
        return;
    }
    let flip = if s[0] < 0 { 1u64 << 63 } else { 0u64 };
    let mut bits = 0u64;
    let mut bmin = u64::MAX;
    let mut bmax = 0u64;
    let mut c = 0u64;
    for &val in s {
        let x = (val as u64) ^ flip;
        let b = x & 0u64.wrapping_sub(x);
        if x == 0 || b > (1u64 << 62) {
            return;
        }
        bits |= b;
        if b < bmin {
            bmin = b;
            c = (x - b) >> 1;
        }
        bmax = bmax.max(b);
    }
    if swar_popcount64(bits) != t.nset || bits != (bmax << 1) - bmin {
        return;
    }
    for &val in s {
        let x = (val as u64) ^ flip;
        let b = x & 0u64.wrapping_sub(x);
        if x != ((c & 0u64.wrapping_sub(b)) << 1) + b {
            return;
        }
    }
    t.chain = true;
    t.chain_c = c;
    t.chain_flip = flip;
    t.chain_bmin = bmin;
    t.chain_bmax = bmax;
}

fn ctest_keys(t: &mut SiftCTestC, keys_ptr: *mut i64, n: usize, negate: bool) {
    let m = if n == 0 || keys_ptr.is_null() {
        0
    } else {
        // SAFETY: `keys_ptr` holds `n` writable `i64` entries.
        let ks = unsafe { slice::from_raw_parts_mut(keys_ptr, n) };
        let mut asc = 1usize;
        while asc < n && ks[asc - 1] < ks[asc] {
            asc += 1;
        }
        if asc < n {
            ks.sort_unstable();
            let mut out = 0usize;
            for i in 0..n {
                if out == 0 || ks[out - 1] != ks[i] {
                    ks[out] = ks[i];
                    out += 1;
                }
            }
            out
        } else {
            n
        }
    };
    if m == 0 {
        t.kind = if negate {
            SIFT_CT_NONNULL
        } else {
            SIFT_CT_NONE
        };
    } else if m == 1 {
        // SAFETY: `m == 1` implies `keys_ptr` has at least 1 element.
        let k0 = unsafe { *keys_ptr };
        ctest_range(t, k0, k0);
        t.kind = if negate {
            SIFT_CT_NRANGE
        } else {
            SIFT_CT_RANGE
        };
    } else {
        // SAFETY: `m >= 2` implies `keys_ptr[0..m]` is valid.
        let ks = unsafe { slice::from_raw_parts(keys_ptr, m) };
        t.kind = if negate { SIFT_CT_NSET } else { SIFT_CT_SET };
        t.set = keys_ptr;
        t.nset = m as u32;
        t.lo = ks[0];
        t.hi = ks[m - 1];
        t.chain = false;
        if !negate {
            ctest_chain(t);
        }
    }
}

#[inline]
fn val_as_i64(v: &SiftColValueC) -> i64 {
    v.v as i64
}

#[inline]
fn val_as_f64(v: &SiftColValueC) -> f64 {
    f64::from_bits(v.v as u64)
}

#[inline]
fn const_span(def: &SiftColDef, v: &SiftColValueC) -> (i64, i64) {
    if def.store == SIFT_COLS_INT {
        let k = val_as_i64(v);
        (k, k)
    } else {
        let f = val_as_f64(v);
        if f == 0.0 {
            (f8_key(-0.0), f8_key(0.0))
        } else {
            let k = f8_key(f);
            (k, k)
        }
    }
}

fn ctest_lut_finish(t: &mut SiftCTestC, lut: *mut u64, ncodes: u32) {
    let nw = col_nwords(ncodes);
    // SAFETY: `lut` has `nw` readable words.
    let s = unsafe { slice::from_raw_parts(lut, nw) };
    let mut count = 0u32;
    t.kind = SIFT_CT_LUT;
    t.lo = i64::MAX;
    t.hi = i64::MIN;
    for (w, &word) in s.iter().enumerate() {
        if word != 0 {
            count += swar_popcount64(word);
            let lo = (w as i64) * 64 + i64::from(word.trailing_zeros());
            let hi = (w as i64) * 64 + i64::from(63 - word.leading_zeros());
            t.lo = t.lo.min(lo);
            t.hi = t.hi.max(hi);
            t.fold[w & 3] |= word;
        }
    }
    t.fold_valid = true;
    t.lut = lut;
    t.lutbits = (nw as u32) * 64;
    if count == 0 {
        t.kind = SIFT_CT_NONE;
    } else if count == ncodes {
        t.kind = SIFT_CT_NONNULL;
    }
}

fn cstrset_make(vals: *const SiftColValueC, n: c_int) -> *mut SiftCStrSetC {
    let n_u = n.max(0) as usize;
    // SAFETY: allocates `SiftCStrSetC` in `CurrentMemoryContext`.
    let s = unsafe { host_alloc(ptr::null_mut(), size_of::<SiftCStrSetC>(), 8, false) }
        .cast::<SiftCStrSetC>();
    if s.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: allocates pointer array in `CurrentMemoryContext`.
    let v = unsafe {
        host_alloc(
            ptr::null_mut(),
            n_u.max(1) * size_of::<*const SiftColValueC>(),
            8,
            false,
        )
    }
    .cast::<*const SiftColValueC>();
    if v.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `v` holds `n_u.max(1)` writable pointers.
    let vp = unsafe { slice::from_raw_parts_mut(v, n_u) };
    for (i, slot) in vp.iter_mut().enumerate() {
        // SAFETY: `vals` holds `n_u` entries.
        *slot = unsafe { vals.add(i) };
    }
    if n_u > SIFT_CSTRSET_MIN {
        vp.sort_unstable_by(|&a, &b| {
            // SAFETY: `a` and `b` point into `vals[0..n_u]` with valid string slices.
            let (xa, xb) = unsafe { (&*a, &*b) };
            // SAFETY: `xa.v` has `xa.len` bytes; `xb.v` has `xb.len` bytes.
            let sa = unsafe { slice::from_raw_parts(xa.as_str_ptr(), xa.len as usize) };
            // SAFETY: `xb.v` has `xb.len` bytes.
            let sb = unsafe { slice::from_raw_parts(xb.as_str_ptr(), xb.len as usize) };
            sa.cmp(sb)
        });
    }
    // SAFETY: `s` is valid and writable.
    unsafe {
        (*s).n = n;
        (*s).v = v;
    }
    s
}

pub(crate) fn cstrset_has(s: *const SiftCStrSetC, needle: &[u8]) -> bool {
    if s.is_null() {
        return false;
    }
    // SAFETY: `s` is valid.
    let sr = unsafe { &*s };
    let n = sr.n.max(0) as usize;
    if n == 0 || sr.v.is_null() {
        return false;
    }
    // SAFETY: `sr.v` holds `n` valid `SiftColValueC` pointers.
    let vp = unsafe { slice::from_raw_parts(sr.v, n) };
    if n > SIFT_CSTRSET_MIN {
        vp.binary_search_by(|&p| {
            // SAFETY: `p` points to a valid `SiftColValueC`.
            let xr = unsafe { &*p };
            // SAFETY: `xr.v` holds `xr.len` bytes.
            let xs = unsafe { slice::from_raw_parts(xr.as_str_ptr(), xr.len as usize) };
            xs.cmp(needle)
        })
        .is_ok()
    } else {
        vp.iter().any(|&p| {
            // SAFETY: `p` points to a valid `SiftColValueC`.
            let xr = unsafe { &*p };
            // SAFETY: `xr.v` holds `xr.len` bytes.
            let xs = unsafe { slice::from_raw_parts(xr.as_str_ptr(), xr.len as usize) };
            xs == needle
        })
    }
}

/// Builds a chunk test for a VAR / inline STR predicate (`sift_ctest_make_strs`).
///
/// # Safety
/// `p` and `t` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ctest_make_strs(p: *const SiftColPredC, t: *mut SiftCTestC) {
    if p.is_null() || t.is_null() {
        return;
    }
    // SAFETY: `t` is writable; zero-initialize.
    unsafe { ptr::write_bytes(t, 0, 1) };
    // SAFETY: `p` and `t` are valid.
    let pr = unsafe { &*p };
    // SAFETY: `t` is initialized.
    let tr = unsafe { &mut *t };
    if (pr.op as u32) == SIFT_COLOP_ISNULL || (pr.op as u32) == SIFT_COLOP_NOTNULL {
        tr.kind = if (pr.op as u32) == SIFT_COLOP_ISNULL {
            SIFT_CT_ISNULL
        } else {
            SIFT_CT_NOTNULL
        };
    } else if pr.nvals < 1 {
        tr.kind = if (pr.op as u32) == SIFT_COLOP_IN {
            SIFT_CT_NONE
        } else {
            SIFT_CT_NONNULL
        };
    } else {
        tr.kind = SIFT_CT_STRS;
    }
    tr.pred = p;
    if tr.kind == SIFT_CT_STRS
        && ((pr.op as u32) == SIFT_COLOP_IN || (pr.op as u32) == SIFT_COLOP_NOTIN)
    {
        tr.strset = cstrset_make(pr.vals, pr.nvals);
    }
}

/// Builds a Format 1 chunk test against a leaf and optional dictionary (`sift_ctest_make`).
///
/// # Safety
/// `def`, `p`, `t` must be valid; `dict` must be valid for `SIFT_COLS_STR`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ctest_make(
    def: *const SiftColDef,
    dict: *mut SiftCDictC,
    p: *const SiftColPredC,
    t: *mut SiftCTestC,
) {
    if def.is_null() || p.is_null() || t.is_null() {
        return;
    }
    // SAFETY: `t` is writable; zero-initialize.
    unsafe { ptr::write_bytes(t, 0, 1) };
    // SAFETY: `def`, `p`, `t` are valid.
    let dr = unsafe { &*def };
    // SAFETY: `p` is valid.
    let pr = unsafe { &*p };
    // SAFETY: `t` is initialized.
    let tr = unsafe { &mut *t };
    if (pr.op as u32) == SIFT_COLOP_ISNULL || (pr.op as u32) == SIFT_COLOP_NOTNULL {
        tr.kind = if (pr.op as u32) == SIFT_COLOP_ISNULL {
            SIFT_CT_ISNULL
        } else {
            SIFT_CT_NOTNULL
        };
        return;
    }
    if dr.store == SIFT_COLS_VAR {
        // SAFETY: forwards to `sift_ctest_make_strs`.
        unsafe { sift_ctest_make_strs(p, t) };
        return;
    }
    if dr.store == SIFT_COLS_STR {
        if dict.is_null() {
            return;
        }
        tr.pred = p;
        // SAFETY: `dict` is valid.
        let dn = unsafe { (*dict).n };
        let lut = if (pr.op as u32) != SIFT_COLOP_EQ && (pr.op as u32) != SIFT_COLOP_NE {
            // SAFETY: allocates zeroed LUT in `CurrentMemoryContext`.
            unsafe { host_alloc(ptr::null_mut(), col_nwords(dn) * size_of::<u64>(), 8, true) }
                .cast::<u64>()
        } else {
            ptr::null_mut()
        };
        if matches!(
            pr.op as u32,
            SIFT_COLOP_EQ | SIFT_COLOP_NE | SIFT_COLOP_IN | SIFT_COLOP_NOTIN
        ) {
            let cap = (pr.nvals.max(1) as usize) * size_of::<i64>();
            // SAFETY: allocates codes array in `CurrentMemoryContext`.
            let codes = unsafe { host_alloc(ptr::null_mut(), cap, 8, false) }.cast::<i64>();
            let count = if (pr.op as u32) == SIFT_COLOP_EQ || (pr.op as u32) == SIFT_COLOP_NE {
                1
            } else {
                pr.nvals.max(0) as usize
            };
            let mut nfound = 0usize;
            for i in 0..count {
                // SAFETY: `pr.vals` holds `count` entries.
                let v = unsafe { &*pr.vals.add(i) };
                // SAFETY: `dict` and `v` are valid.
                let code = unsafe { sift_cdict_find(dict, v.as_str_ptr().cast::<c_char>(), v.len) };
                if code >= 0 {
                    // SAFETY: `nfound < count <= cap / 8`.
                    unsafe { *codes.add(nfound) = code };
                    nfound += 1;
                }
            }
            ctest_keys(
                tr,
                codes,
                nfound,
                (pr.op as u32) == SIFT_COLOP_NE || (pr.op as u32) == SIFT_COLOP_NOTIN,
            );
            if tr.kind == SIFT_CT_RANGE {
                let lo = tr.lo as usize;
                tr.fold[(lo & 255) >> 6] = 1u64 << (lo & 63);
                tr.fold_valid = true;
            } else if tr.kind == SIFT_CT_SET || tr.kind == SIFT_CT_NSET {
                let negate = tr.kind == SIFT_CT_NSET;
                // SAFETY: zero-reinitialize `t`.
                unsafe { ptr::write_bytes(t, 0, 1) };
                // SAFETY: `lut` holds `col_nwords(dn)` writable words.
                let luts = unsafe { slice::from_raw_parts_mut(lut, col_nwords(dn)) };
                if negate {
                    let full = (dn / 64) as usize;
                    luts[..full].fill(u64::MAX);
                    if !dn.is_multiple_of(64) {
                        luts[full] = (1u64 << (dn % 64)) - 1;
                    }
                }
                for i in 0..nfound {
                    // SAFETY: `i < nfound`.
                    let c = unsafe { *codes.add(i) } as usize;
                    if negate {
                        luts[c >> 6] &= !(1u64 << (c & 63));
                    } else {
                        luts[c >> 6] |= 1u64 << (c & 63);
                    }
                }
                ctest_lut_finish(tr, lut, dn);
            }
        } else {
            // SAFETY: `dict`, `pr.vals`, `lut` are valid.
            unsafe { sift_cdict_match(dict, pr.op, pr.vals, pr.nvals, lut) };
            ctest_lut_finish(tr, lut, dn);
        }
        return;
    }

    let (lo, hi) = if pr.nvals > 0 && !pr.vals.is_null() {
        // SAFETY: `pr.vals` holds at least 1 entry.
        const_span(dr, unsafe { &*pr.vals })
    } else {
        (0, 0)
    };
    match pr.op as u32 {
        SIFT_COLOP_EQ | SIFT_COLOP_NE => {
            ctest_range(tr, lo, hi);
            tr.kind = if (pr.op as u32) == SIFT_COLOP_EQ {
                SIFT_CT_RANGE
            } else {
                SIFT_CT_NRANGE
            };
        }
        SIFT_COLOP_LT => {
            if lo == i64::MIN {
                tr.kind = SIFT_CT_NONE;
            } else {
                ctest_range(tr, i64::MIN, lo - 1);
            }
        }
        SIFT_COLOP_LE => ctest_range(tr, i64::MIN, hi),
        SIFT_COLOP_GT => {
            if hi == i64::MAX {
                tr.kind = SIFT_CT_NONE;
            } else {
                ctest_range(tr, hi + 1, i64::MAX);
            }
        }
        SIFT_COLOP_GE => ctest_range(tr, lo, i64::MAX),
        SIFT_COLOP_IN | SIFT_COLOP_NOTIN => {
            let cap = (pr.nvals.max(1) as usize) * 2 * size_of::<i64>();
            // SAFETY: allocates keys array in `CurrentMemoryContext`.
            let keys = unsafe { host_alloc(ptr::null_mut(), cap, 8, false) }.cast::<i64>();
            let mut m = 0usize;
            for i in 0..(pr.nvals.max(0) as usize) {
                // SAFETY: `pr.vals` holds `pr.nvals` entries.
                let (vlo, vhi) = const_span(dr, unsafe { &*pr.vals.add(i) });
                // SAFETY: `m < 2 * pr.nvals`.
                unsafe { *keys.add(m) = vlo };
                m += 1;
                if vhi != vlo {
                    // SAFETY: `m < 2 * pr.nvals`.
                    unsafe { *keys.add(m) = vhi };
                    m += 1;
                }
            }
            ctest_keys(tr, keys, m, (pr.op as u32) == SIFT_COLOP_NOTIN);
        }
        _ => {}
    }
}

fn zone_inline_matches(p: &SiftColPredC, z: &SiftCZoneC) -> bool {
    let k = if p.nvals > 0 && !p.vals.is_null() {
        // SAFETY: `p.vals[0]` is valid.
        let c = unsafe { &*p.vals };
        // SAFETY: `c.v` holds `c.len` bytes.
        str_prefix(unsafe { slice::from_raw_parts(c.as_str_ptr(), c.len as usize) })
    } else {
        0
    };
    match p.op as u32 {
        SIFT_COLOP_EQ => k >= z.min && k <= z.max,
        SIFT_COLOP_IN => {
            for i in 0..(p.nvals.max(0) as usize) {
                // SAFETY: `p.vals[i]` is valid.
                let c = unsafe { &*p.vals.add(i) };
                // SAFETY: `c.v` holds `c.len` bytes.
                let ki =
                    str_prefix(unsafe { slice::from_raw_parts(c.as_str_ptr(), c.len as usize) });
                if ki >= z.min && ki <= z.max {
                    return true;
                }
            }
            false
        }
        SIFT_COLOP_LT | SIFT_COLOP_LE => z.min <= k,
        SIFT_COLOP_GT | SIFT_COLOP_GE => z.max >= k,
        SIFT_COLOP_PREFIX => {
            // SAFETY: `p.vals[0]` is valid.
            let c = unsafe { &*p.vals };
            let mut pad = [0xFFu8; 8];
            let copy = (c.len as usize).min(8);
            if copy > 0 {
                // SAFETY: `c.v` holds `c.len >= copy` bytes.
                let s = unsafe { slice::from_raw_parts(c.as_str_ptr(), copy) };
                pad[..copy].copy_from_slice(s);
            }
            let hi = if c.len >= 8 { k } else { str_prefix(&pad) };
            z.max >= k && z.min <= hi
        }
        _ => true,
    }
}

/// Conservative zone-map check for a compiled `SiftCTest` (`sift_ctest_zone`).
///
/// # Safety
/// `t` and `z` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ctest_zone(t: *const SiftCTestC, z: *const SiftCZoneC) -> bool {
    if t.is_null() || z.is_null() {
        return true;
    }
    // SAFETY: caller guarantees valid `t` and `z`.
    let (tr, zr) = unsafe { (&*t, &*z) };
    if (zr.flags & SIFT_COLZ_OVERFLOW) != 0 {
        return true;
    }
    if tr.kind == SIFT_CT_NONE && (zr.flags & SIFT_COLZ_INLINE) == 0 {
        return false;
    }
    if tr.kind == SIFT_CT_ISNULL {
        return zr.nnull > 0;
    }
    if zr.nnull == zr.nvals {
        return false;
    }
    if (zr.flags & SIFT_COLZ_INLINE) != 0 {
        if tr.pred.is_null() {
            return true;
        }
        // SAFETY: `tr.pred` is non-null and valid.
        return zone_inline_matches(unsafe { &*tr.pred }, zr);
    }
    match tr.kind {
        SIFT_CT_RANGE | SIFT_CT_LUT | SIFT_CT_SET => {
            if zr.max < tr.lo || zr.min > tr.hi {
                return false;
            }
            if tr.kind == SIFT_CT_SET {
                if tr.set.is_null() || tr.nset == 0 {
                    return false;
                }
                // SAFETY: `tr.set` holds `tr.nset` sorted `i64`s.
                let s = unsafe { slice::from_raw_parts(tr.set, tr.nset as usize) };
                let idx = s.partition_point(|&x| x < zr.min);
                return idx < s.len() && s[idx] <= zr.max;
            }
            if tr.fold_valid {
                return ((tr.fold[0] & zr.set[0])
                    | (tr.fold[1] & zr.set[1])
                    | (tr.fold[2] & zr.set[2])
                    | (tr.fold[3] & zr.set[3]))
                    != 0;
            }
            true
        }
        SIFT_CT_NRANGE => zr.min < tr.lo || zr.max > tr.hi,
        SIFT_CT_NSET => !(zr.min == zr.max && set_has(tr, zr.min)),
        _ => true,
    }
}

pub(crate) fn key_matches(t: &SiftCTestC, k: i64) -> bool {
    match t.kind {
        SIFT_CT_NONE => false,
        SIFT_CT_NONNULL => true,
        SIFT_CT_RANGE => k >= t.lo && k <= t.hi,
        SIFT_CT_NRANGE => k < t.lo || k > t.hi,
        SIFT_CT_LUT => {
            if k < 0 || (k as u64) >= u64::from(t.lutbits) {
                return false;
            }
            // SAFETY: `t.lut` covers `t.lutbits` bits and `k` is in range.
            unsafe { bit_test(t.lut, k as u32) }
        }
        SIFT_CT_SET => set_has(t, k),
        _ => !set_has(t, k),
    }
}

/// Evaluates `t` on a single key (`sift_ctest_key`).
///
/// # Safety
/// `t` must be a valid `SiftCTestC`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ctest_key(t: *const SiftCTestC, key: i64) -> bool {
    if t.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `t`.
    key_matches(unsafe { &*t }, key)
}
