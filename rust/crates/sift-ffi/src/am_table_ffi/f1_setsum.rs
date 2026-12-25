//! C-ABI FFI exports for Format 1 per-unit small-set / presence / runs summaries
//! (`src/col/f1/setsum.h`), replacing `src/col/f1/setsum.c`.

use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLT_DATE;
use sift_abi::col::SIFT_COLT_INT2;
use sift_abi::col::SIFT_COLT_INT4;
use sift_abi::col::SIFT_COLT_INT8;
use sift_abi::col::SIFT_COLT_UUID;
use sift_abi::hash::fmix64;

use sift_shred::hash::sift_fib64;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema, def_has_kinds};
use crate::am_table_ffi::f1_ktab::{SIFT_COL_MAX_COLS, SiftCPaggSpecHeadC};
use crate::am_table_ffi::f1_runs::{SiftCPaggColC, cpagg_dim_ok, resolve_auto_leaf_list_c};
use crate::am_table_ffi::host_helpers::{host_limit, si_append};

pub(crate) const SIFT_CSET_EXACT: u8 = 1;
pub(crate) const SIFT_CSET_BLOOM: u8 = 2;
pub(crate) const SIFT_CSET_PRES: u8 = 3;
pub(crate) const SIFT_CSET_PLIST: u8 = 4;
pub(crate) const SIFT_CSET_RUNS: u8 = 5;
pub(crate) const SIFT_CSET_HDR: usize = 16;
pub(crate) const SIFT_CSET_LIMIT_MAX: i64 = 1024;
pub(crate) const SIFT_CSET_BLOOM_BITS: u64 = 10;
pub(crate) const SIFT_CSET_BLOOM_MIN_BITS: u64 = 3;
pub(crate) const SIFT_CSET_BLOOM_K: u32 = 5;
pub(crate) const SIFT_CSET_PROBES: u64 = 8;
pub(crate) const RUNS_OFF_CAP: u64 = 1u64 << 62;
pub(crate) const RUNS_AUX: u8 = 0x40;

/// C-ABI mirror of `SiftCSet` in `src/col/f1/setsum.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCSetC {
    pub kind: u8,
    pub aux: u8,
    pub n: u32,
    pub base: i64,
    pub nbits: u64,
    pub data: *const u8,
    pub dlen: u32,
}

#[inline]
fn bloom_bit(h: u64, j: u32, nbits: u64) -> u32 {
    let h1 = h as u32;
    let h2 = ((h >> 32) as u32) | 1;
    let mixed = h1.wrapping_add(j.wrapping_mul(h2));
    ((u64::from(mixed) * nbits) >> 32) as u32
}

#[inline]
pub(crate) fn bloom_add(bits: &mut [u8], nbits: u64, k: u32, key: i64) {
    let h = fmix64(key as u64);
    for j in 0..k {
        let b = bloom_bit(h, j, nbits) as usize;
        bits[b >> 3] |= 1u8 << (b & 7);
    }
}

#[inline]
pub(crate) unsafe fn bloom_has(s: &SiftCSetC, key: i64) -> bool {
    let h = fmix64(key as u64);
    for j in 0..u32::from(s.aux) {
        let b = bloom_bit(h, j, s.nbits) as usize;
        // SAFETY: `s.data` holds `s.nbits / 8` readable bytes per `sift_cset_open`.
        let byte = unsafe { *s.data.add(b >> 3) };
        if ((byte >> (b & 7)) & 1) == 0 {
            return false;
        }
    }
    true
}

#[inline]
pub(crate) unsafe fn bit_test(bits: *const u64, i: u32) -> bool {
    if bits.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `bits` covers `i`.
    let w = unsafe { *bits.add((i / 64) as usize) };
    ((w >> (i % 64)) & 1) != 0
}

#[inline]
const fn offset_width(span: u64) -> u8 {
    if span <= u8::MAX as u64 {
        1
    } else if span <= u16::MAX as u64 {
        2
    } else if span <= u32::MAX as u64 {
        4
    } else {
        8
    }
}

#[inline]
const fn width_log2(v: u64) -> u8 {
    if v <= u8::MAX as u64 {
        0
    } else if v <= u16::MAX as u64 {
        1
    } else if v <= u32::MAX as u64 {
        2
    } else {
        3
    }
}

#[inline]
fn push_head(out: &mut Vec<u8>, kind: u8, aux: u8, n: u32, v: u64) {
    out.extend_from_slice(&[kind, aux, 0, 0]);
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&v.to_le_bytes());
}

#[inline]
pub(crate) unsafe fn pres_word(s: &SiftCSetC, w: u64) -> u64 {
    let mut x = 0u64;
    // SAFETY: `w * 8 + 8 <= s.nbits / 8` validated in `sift_cset_open`.
    unsafe {
        core::ptr::copy_nonoverlapping(s.data.add((w as usize) * 8), (&raw mut x).cast::<u8>(), 8);
    }
    u64::from_le(x)
}

#[inline]
unsafe fn runs_get(p: *const u8, w: u8, i: u32) -> u64 {
    let off = (i as usize) * usize::from(w);
    match w {
        1 => {
            // SAFETY: caller validated bounds in `sift_cset_open`.
            u64::from(unsafe { *p.add(off) })
        }
        2 => {
            let mut b = [0u8; 2];
            // SAFETY: bounds validated.
            unsafe { ptr::copy_nonoverlapping(p.add(off), b.as_mut_ptr(), 2) };
            u64::from(u16::from_le_bytes(b))
        }
        4 => {
            let mut b = [0u8; 4];
            // SAFETY: bounds validated.
            unsafe { ptr::copy_nonoverlapping(p.add(off), b.as_mut_ptr(), 4) };
            u64::from(u32::from_le_bytes(b))
        }
        _ => {
            let mut b = [0u8; 8];
            // SAFETY: bounds validated.
            unsafe { ptr::copy_nonoverlapping(p.add(off), b.as_mut_ptr(), 8) };
            u64::from_le_bytes(b)
        }
    }
}

#[inline]
pub(crate) const fn runs_ws(s: &SiftCSetC) -> u8 {
    1u8 << (s.aux & 3)
}

#[inline]
pub(crate) const fn runs_wl(s: &SiftCSetC) -> u8 {
    1u8 << ((s.aux >> 2) & 3)
}

#[inline]
pub(crate) const fn runs_nr(s: &SiftCSetC) -> u32 {
    s.dlen / (runs_ws(s) as u32 + runs_wl(s) as u32)
}

#[inline]
pub(crate) unsafe fn runs_start(s: &SiftCSetC, i: u32) -> u64 {
    // SAFETY: `i < runs_nr(s)`.
    unsafe { runs_get(s.data, runs_ws(s), i) }
}

#[inline]
pub(crate) unsafe fn runs_last(s: &SiftCSetC, i: u32) -> u64 {
    let nr = runs_nr(s) as usize;
    let ws = runs_ws(s);
    let wl = runs_wl(s);
    // SAFETY: `i < nr`, start and length tables validated in `sift_cset_open`.
    unsafe { runs_get(s.data, ws, i) + runs_get(s.data.add(nr * usize::from(ws)), wl, i) }
}

#[inline]
pub(crate) unsafe fn exact_at(s: &SiftCSetC, i: u32) -> u64 {
    // SAFETY: `i < s.n`, width `s.aux` in {1, 2, 4, 8}.
    unsafe { runs_get(s.data, s.aux, i) }
}

/// # Safety
/// `s` and `d` must be valid pointers.
pub unsafe extern "C" fn sift_cset_leaf_ok(s: *const SiftColSchema, d: *const SiftColDef) -> bool {
    if d.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `s` and `d`.
    if unsafe { cpagg_dim_ok(s, d) } {
        return true;
    }
    // SAFETY: `d` is valid.
    let dr = unsafe { &*d };
    dr.kind == SIFT_COLK_SCALAR
        && dr.parent < 0
        && dr.store == SIFT_COLS_STR
        && dr.col_type == SIFT_COLT_UUID
}

/// # Safety
/// `s` and `d` must be valid pointers.
pub unsafe extern "C" fn sift_cset_pres_leaf_ok(
    s: *const SiftColSchema,
    d: *const SiftColDef,
) -> bool {
    if d.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `s` and `d`.
    if !unsafe { cpagg_dim_ok(s, d) } {
        return false;
    }
    // SAFETY: `d` is valid.
    let dr = unsafe { &*d };
    // SAFETY: `dr.path` is valid.
    dr.parent < 0
        && dr.store == SIFT_COLS_INT
        && !unsafe { def_has_kinds(dr) }
        && matches!(
            dr.col_type,
            SIFT_COLT_INT2 | SIFT_COLT_INT4 | SIFT_COLT_INT8 | SIFT_COLT_DATE
        )
}

/// # Safety
/// `opt` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cset_keys_syntax(opt: *const c_char) -> *const c_char {
    if opt.is_null() {
        return ptr::null();
    }
    // SAFETY: null schema checks syntax only.
    unsafe {
        resolve_auto_leaf_list_c(
            opt,
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
            None,
            |_, _| true,
            ptr::null(),
        )
    }
}

/// # Safety
/// `opt`, `s`, `names`, `spec` must be valid pointers (with `s` optionally null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cset_keys_parse(
    opt: *const c_char,
    s: *const SiftColSchema,
    names: *const *const c_char,
    spec: *mut SiftCPaggSpecHeadC,
) -> *const c_char {
    if spec.is_null() {
        return ptr::null();
    }
    // SAFETY: caller guarantees valid writable `spec`.
    let sp = unsafe { &mut *spec };
    // SAFETY: caller guarantees valid pointers.
    let err = unsafe {
        resolve_auto_leaf_list_c(
            opt,
            s,
            names,
            sp.set.as_mut_ptr(),
            Some(&mut sp.keyauto),
            |sc, def| sift_cset_leaf_ok(sc, def),
            c"not a plain integer, text or uuid column".as_ptr(),
        )
    };
    if err.is_null() && !s.is_null() {
        // SAFETY: `s` is valid.
        let sr = unsafe { &*s };
        let ncols = (sr.ncols.max(0) as usize).min(SIFT_COL_MAX_COLS);
        for c in 0..ncols {
            // SAFETY: `c < sr.ncols`.
            sp.pres[c] = sp.set[c] && unsafe { sift_cset_pres_leaf_ok(s, sr.cols.add(c)) };
        }
    }
    err
}

/// # Safety
/// `c` must be valid; `out` must have room for `c.n` i64 values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cset_keys(c: *const SiftCPaggColC, out: *mut i64) -> u32 {
    if c.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `c`.
    let cr = unsafe { &*c };
    let mut m = 0usize;
    for i in 0..cr.n {
        // SAFETY: `cr.nulls`, `cr.ovf`, `cr.key` cover `0..cr.n`.
        if unsafe { bit_test(cr.nulls, i) || bit_test(cr.ovf, i) } {
            continue;
        }
        // SAFETY: `i < cr.n` and `m < cr.n`.
        unsafe { *out.add(m) = *cr.key.add(i as usize) };
        m += 1;
    }
    if m > 1 {
        // SAFETY: `out[..m]` was just populated.
        let sl = unsafe { core::slice::from_raw_parts_mut(out, m) };
        sl.sort_unstable();
        let mut d = 1usize;
        for i in 1..m {
            if sl[i] != sl[d - 1] {
                sl[d] = sl[i];
                d += 1;
            }
        }
        m = d;
    }
    m as u32
}

/// # Safety
/// `keys` must have `nd` ascending distinct i64s; `out` must be a valid `StringInfo`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cset_build(
    keys: *const i64,
    nd: u32,
    limit: u32,
    out: *mut c_void,
) -> bool {
    if keys.is_null() || out.is_null() || nd < 2 {
        return false;
    }
    // SAFETY: caller guarantees `keys` has `nd` readable elements.
    let ks = unsafe { core::slice::from_raw_parts(keys, nd as usize) };
    let span = (ks[nd as usize - 1] as u64).wrapping_sub(ks[0] as u64);
    if span == u64::from(nd - 1) {
        return false;
    }
    let lim_max = host_limit(c"set_keys_max", SIFT_CSET_LIMIT_MAX).max(0) as u32;
    let mut buf = Vec::new();
    if nd <= limit.min(lim_max) {
        let w = offset_width(span);
        buf.reserve(SIFT_CSET_HDR + (nd as usize) * usize::from(w));
        push_head(&mut buf, SIFT_CSET_EXACT, w, nd, ks[0] as u64);
        for &k in ks {
            let d = (k as u64).wrapping_sub(ks[0] as u64).to_le_bytes();
            buf.extend_from_slice(&d[..usize::from(w)]);
        }
    } else {
        let mut nbits = (u64::from(nd) * SIFT_CSET_BLOOM_BITS).div_ceil(8) * 8;
        if nbits < 64 {
            nbits = 64;
        }
        if nbits >= (1u64 << 32) {
            return false;
        }
        let mut bits = vec![0u8; (nbits / 8) as usize];
        for &k in ks {
            bloom_add(&mut bits, nbits, SIFT_CSET_BLOOM_K, k);
        }
        buf.reserve(SIFT_CSET_HDR + bits.len());
        push_head(
            &mut buf,
            SIFT_CSET_BLOOM,
            SIFT_CSET_BLOOM_K as u8,
            nd,
            nbits,
        );
        buf.extend_from_slice(&bits);
    }
    // SAFETY: `out` is a valid `StringInfo`.
    let _ = unsafe { si_append(out, &buf) };
    true
}

/// # Safety
/// `keys` must have `nd` ascending distinct i64s; `out` must be a valid `StringInfo`.
pub unsafe extern "C" fn sift_cset_build_filter(
    keys: *const i64,
    nd: u32,
    max_bytes: usize,
    out: *mut c_void,
) -> bool {
    if keys.is_null() || out.is_null() || nd < 2 || max_bytes <= SIFT_CSET_HDR {
        return false;
    }
    // SAFETY: caller guarantees `keys` has `nd` readable elements.
    let ks = unsafe { core::slice::from_raw_parts(keys, nd as usize) };
    if (ks[nd as usize - 1] as u64).wrapping_sub(ks[0] as u64) == u64::from(nd - 1) {
        return false;
    }
    let mut bits =
        (((max_bytes - SIFT_CSET_HDR) as u64) * 8 / u64::from(nd)).min(SIFT_CSET_BLOOM_BITS);
    if bits < SIFT_CSET_BLOOM_MIN_BITS {
        return false;
    }
    let nbits = 64u64.max((u64::from(nd) * bits).div_ceil(8) * 8);
    if SIFT_CSET_HDR + (nbits / 8) as usize > max_bytes {
        return false;
    }
    bits = (nbits / u64::from(nd)).min(SIFT_CSET_BLOOM_BITS);
    let k = ((bits * 7 + 5) / 10) as u32;
    let mut filter = vec![0u8; (nbits / 8) as usize];
    for &key in ks {
        bloom_add(&mut filter, nbits, k, key);
    }
    let mut buf = Vec::with_capacity(SIFT_CSET_HDR + filter.len());
    push_head(&mut buf, SIFT_CSET_BLOOM, k as u8, nd, nbits);
    buf.extend_from_slice(&filter);
    // SAFETY: `out` is a valid `StringInfo`.
    let _ = unsafe { si_append(out, &buf) };
    true
}

unsafe fn distinct_offsets(c: &SiftCPaggColC, lo: i64, cap: u64) -> Option<Vec<u64>> {
    let mut size = 16usize;
    while (size as u64) < cap.saturating_mul(2).saturating_add(2) {
        size *= 2;
    }
    let mut slot = vec![0u64; size];
    let mut n = 0u64;
    let mask = size - 1;
    for i in 0..c.n {
        // SAFETY: `c.nulls`, `c.ovf`, `c.key` cover `0..c.n`.
        if unsafe { bit_test(c.nulls, i) || bit_test(c.ovf, i) } {
            continue;
        }
        // SAFETY: `i < c.n`.
        let k = unsafe { *c.key.add(i as usize) };
        let d = (k as u64).wrapping_sub(lo as u64).wrapping_add(1);
        let mut h = ((sift_fib64(d) >> 32) as usize) & mask;
        while slot[h] != 0 && slot[h] != d {
            h = (h + 1) & mask;
        }
        if slot[h] == 0 {
            slot[h] = d;
            n += 1;
            if n > cap {
                return None;
            }
        }
    }
    let mut out = Vec::with_capacity(n as usize);
    for &v in &slot {
        if v != 0 {
            out.push(v - 1);
        }
    }
    out.sort_unstable();
    Some(out)
}

fn encode_list(w: u8, base: i64, off: &[u64]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(SIFT_CSET_HDR + off.len() * usize::from(w));
    push_head(&mut buf, SIFT_CSET_PLIST, w, off.len() as u32, base as u64);
    for &v in off {
        let le = v.to_le_bytes();
        buf.extend_from_slice(&le[..usize::from(w)]);
    }
    buf
}

fn encode_runs(lo: i64, off: &[u64], max_bytes: usize) -> Option<Vec<u8>> {
    let nd = off.len();
    if nd == 0 {
        return None;
    }
    let mut st = Vec::new();
    let mut ln = Vec::new();
    let mut maxl = 0u64;
    let mut i = 0usize;
    while i < nd {
        let mut j = i;
        while j + 1 < nd && off[j + 1] == off[j] + 1 {
            j += 1;
        }
        let rlen = (j - i) as u64;
        st.push(off[i]);
        ln.push(rlen);
        maxl = maxl.max(rlen);
        i = j + 1;
    }
    let nr = st.len();
    let lws = width_log2(st[nr - 1]);
    let lwl = width_log2(maxl);
    let ws = 1usize << lws;
    let wl = 1usize << lwl;
    let ok = nr > 1
        && lo >= -(RUNS_OFF_CAP as i64)
        && lo <= (RUNS_OFF_CAP as i64)
        && st[nr - 1] + ln[nr - 1] < RUNS_OFF_CAP
        && SIFT_CSET_HDR + nr * (ws + wl) <= max_bytes;
    if !ok {
        return None;
    }
    let mut buf = Vec::with_capacity(SIFT_CSET_HDR + nr * (ws + wl));
    push_head(
        &mut buf,
        SIFT_CSET_RUNS,
        RUNS_AUX | lws | (lwl << 2),
        nd as u32,
        lo as u64,
    );
    for &s in &st {
        buf.extend_from_slice(&s.to_le_bytes()[..ws]);
    }
    for &l in &ln {
        buf.extend_from_slice(&l.to_le_bytes()[..wl]);
    }
    Some(buf)
}

/// # Safety
/// `c` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cset_build_pres(
    c: *const SiftCPaggColC,
    max_bytes: usize,
    out: *mut c_void,
) -> bool {
    if c.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `c`.
    let cr = unsafe { &*c };
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    let mut nd = 0u64;
    for i in 0..cr.n {
        // SAFETY: `cr.nulls`, `cr.ovf`, `cr.key` cover `0..cr.n`.
        if unsafe { bit_test(cr.nulls, i) || bit_test(cr.ovf, i) } {
            continue;
        }
        // SAFETY: `i < cr.n`.
        let k = unsafe { *cr.key.add(i as usize) };
        lo = lo.min(k);
        hi = hi.max(k);
        nd += 1;
    }
    if nd == 0 {
        return false;
    }
    let base = lo & !63i64;
    let nwords = ((hi as u64).wrapping_sub(base as u64) / 64) + 1;
    let w = offset_width((hi as u64).wrapping_sub(lo as u64));
    let bitmap_fits = (nwords as usize)
        .saturating_mul(8)
        .saturating_add(SIFT_CSET_HDR)
        <= max_bytes;
    if !bitmap_fits {
        let cap = if max_bytes > SIFT_CSET_HDR {
            ((max_bytes - SIFT_CSET_HDR) / usize::from(w)) as u64
        } else {
            0
        };
        if cap > 0 {
            // SAFETY: `cr` is valid.
            if let Some(off) = unsafe { distinct_offsets(cr, lo, cap) } {
                let buf = encode_list(w, lo, &off);
                // SAFETY: `out` is a valid `StringInfo`.
                let _ = unsafe { si_append(out, &buf) };
                return true;
            }
        }
        if max_bytes > SIFT_CSET_HDR {
            // SAFETY: `cr` is valid.
            if let Some(off) = unsafe { distinct_offsets(cr, lo, u64::from(cr.n)) }
                && let Some(buf) = encode_runs(lo, &off, max_bytes)
            {
                // SAFETY: `out` is a valid `StringInfo`.
                let _ = unsafe { si_append(out, &buf) };
                return true;
            }
        }
        return false;
    }

    let mut bits = vec![0u64; nwords as usize];
    for i in 0..cr.n {
        // SAFETY: `cr.nulls`, `cr.ovf`, `cr.key` cover `0..cr.n`.
        if unsafe { bit_test(cr.nulls, i) || bit_test(cr.ovf, i) } {
            continue;
        }
        // SAFETY: `i < cr.n`.
        let k = unsafe { *cr.key.add(i as usize) };
        let d = (k as u64).wrapping_sub(base as u64);
        bits[(d / 64) as usize] |= 1u64 << (d % 64);
    }
    let mut pop = 0u64;
    for &word in &bits {
        pop += u64::from(word.count_ones());
    }
    if pop * u64::from(w) < nwords * 8 {
        let mut off = Vec::with_capacity(pop as usize);
        let delta = (base as u64).wrapping_sub(lo as u64);
        for (x, &word) in bits.iter().enumerate() {
            let mut m = word;
            while m != 0 {
                let b = m.trailing_zeros();
                off.push(delta.wrapping_add((x as u64) * 64 + u64::from(b)));
                m &= m - 1;
            }
        }
        let buf = encode_list(w, lo, &off);
        // SAFETY: `out` is a valid `StringInfo`.
        let _ = unsafe { si_append(out, &buf) };
    } else {
        let mut buf = Vec::with_capacity(SIFT_CSET_HDR + bits.len() * 8);
        push_head(&mut buf, SIFT_CSET_PRES, 0, pop as u32, base as u64);
        for &word in &bits {
            buf.extend_from_slice(&word.to_le_bytes());
        }
        // SAFETY: `out` is a valid `StringInfo`.
        let _ = unsafe { si_append(out, &buf) };
    }
    true
}
