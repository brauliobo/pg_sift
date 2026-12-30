use crate::col::api::{SiftColDef, SiftColSchema, def_has_kinds};
use crate::col::ktab::{SIFT_COL_MAX_COLS, SiftCPaggSpecHeadC};
use crate::col::runs::{SiftCPaggColC, cpagg_dim_ok, resolve_auto_leaf_list_c};
use crate::host_helpers::{host_limit, si_append};
use core::ffi::c_char;
use core::ptr;
use sift_abi::col::{
    SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_DATE, SIFT_COLT_INT2, SIFT_COLT_INT4,
    SIFT_COLT_INT8, SIFT_COLT_UUID,
};
use sift_abi::hash::fmix64;
use sift_shred::hash::sift_fib64;
pub const SIFT_CSET_EXACT: u8 = 1;
pub const SIFT_CSET_BLOOM: u8 = 2;
pub const SIFT_CSET_PRES: u8 = 3;
pub const SIFT_CSET_PLIST: u8 = 4;
pub const SIFT_CSET_RUNS: u8 = 5;
pub const SIFT_CSET_HDR: usize = 16;
pub const SIFT_CSET_LIMIT_MAX: i64 = 1024;
pub const SIFT_CSET_BLOOM_BITS: u64 = 10;
pub const SIFT_CSET_BLOOM_MIN_BITS: u64 = 3;
pub const SIFT_CSET_BLOOM_K: u32 = 5;
pub const SIFT_CSET_PROBES: u64 = 8;
pub const RUNS_OFF_CAP: u64 = 1u64 << 62;
pub const RUNS_AUX: u8 = 0x40;
/// C-ABI mirror of `SiftCSet` in `src/col/f1/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
pub fn bloom_add(bits: &mut [u8], nbits: u64, k: u32, key: i64) {
    let h = fmix64(key as u64);
    for j in 0..k {
        let b = bloom_bit(h, j, nbits) as usize;
        bits[b >> 3] |= 1u8 << (b & 7);
    }
}
#[inline]
pub unsafe fn bloom_has(s: &SiftCSetC, key: i64) -> bool {
    let h = fmix64(key as u64);
    let data = unsafe { sift_pg_base::guard::opt_slice(s.data, (s.nbits.div_ceil(8)) as usize) };
    for j in 0..u32::from(s.aux) {
        let b = bloom_bit(h, j, s.nbits) as usize;
        if ((data[b >> 3] >> (b & 7)) & 1) == 0 {
            return false;
        }
    }
    true
}
#[inline]
pub unsafe fn bit_test(bits: *const u64, i: u32) -> bool {
    let word_idx = (i / 64) as usize;
    let slice = unsafe { sift_pg_base::guard::opt_slice(bits, word_idx + 1) };
    slice
        .get(word_idx)
        .is_some_and(|&w| ((w >> (i % 64)) & 1) != 0)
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
pub unsafe fn pres_word(s: &SiftCSetC, w: u64) -> u64 {
    let off = (w as usize) * 8;
    let b = unsafe { sift_pg_base::guard::opt_slice(s.data, off + 8) };
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}
#[inline]
fn runs_get(bytes: &[u8], w: u8, i: u32) -> u64 {
    let off = (i as usize) * usize::from(w);
    match w {
        1 => u64::from(bytes[off]),
        2 => u64::from(u16::from_le_bytes([bytes[off], bytes[off + 1]])),
        4 => u64::from(u32::from_le_bytes([
            bytes[off],
            bytes[off + 1],
            bytes[off + 2],
            bytes[off + 3],
        ])),
        _ => u64::from_le_bytes([
            bytes[off],
            bytes[off + 1],
            bytes[off + 2],
            bytes[off + 3],
            bytes[off + 4],
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
        ]),
    }
}
#[inline]
pub const fn runs_ws(s: &SiftCSetC) -> u8 {
    1u8 << (s.aux & 3)
}
#[inline]
pub const fn runs_wl(s: &SiftCSetC) -> u8 {
    1u8 << ((s.aux >> 2) & 3)
}
#[inline]
pub const fn runs_nr(s: &SiftCSetC) -> u32 {
    s.dlen / (runs_ws(s) as u32 + runs_wl(s) as u32)
}
#[inline]
pub unsafe fn runs_start(s: &SiftCSetC, i: u32) -> u64 {
    let bytes = unsafe { sift_pg_base::guard::opt_slice(s.data, s.dlen as usize) };
    runs_get(bytes, runs_ws(s), i)
}
#[inline]
pub unsafe fn runs_last(s: &SiftCSetC, i: u32) -> u64 {
    let nr = runs_nr(s) as usize;
    let ws = runs_ws(s);
    let wl = runs_wl(s);
    let bytes = unsafe { sift_pg_base::guard::opt_slice(s.data, s.dlen as usize) };
    runs_get(bytes, ws, i) + runs_get(&bytes[nr * usize::from(ws)..], wl, i)
}
#[inline]
pub unsafe fn exact_at(s: &SiftCSetC, i: u32) -> u64 {
    let bytes = unsafe { sift_pg_base::guard::opt_slice(s.data, s.dlen as usize) };
    runs_get(bytes, s.aux, i)
}
pub unsafe fn sift_cset_leaf_ok(s: *const SiftColSchema, d: *const SiftColDef) -> bool {
    unsafe {
        if d.is_null() {
            return false;
        }
        if cpagg_dim_ok(s, d) {
            return true;
        }
        let dr = &*d;
        dr.kind == SIFT_COLK_SCALAR
            && dr.parent < 0
            && dr.store == SIFT_COLS_STR
            && dr.col_type == SIFT_COLT_UUID
    }
}
pub unsafe fn sift_cset_pres_leaf_ok(s: *const SiftColSchema, d: *const SiftColDef) -> bool {
    unsafe {
        if d.is_null() || !cpagg_dim_ok(s, d) {
            return false;
        }
        let dr = &*d;
        dr.parent < 0
            && dr.store == SIFT_COLS_INT
            && !def_has_kinds(dr)
            && matches!(
                dr.col_type,
                SIFT_COLT_INT2 | SIFT_COLT_INT4 | SIFT_COLT_INT8 | SIFT_COLT_DATE
            )
    }
}
pub unsafe fn sift_cset_keys_syntax(opt: *const c_char) -> *const c_char {
    if opt.is_null() {
        return ptr::null();
    }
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
pub unsafe fn sift_cset_keys_parse(
    opt: *const c_char,
    s: *const SiftColSchema,
    names: *const *const c_char,
    spec: *mut SiftCPaggSpecHeadC,
) -> *const c_char {
    unsafe {
        if spec.is_null() {
            return ptr::null();
        }
        let sp = &mut *spec;
        let err = resolve_auto_leaf_list_c(
            opt,
            s,
            names,
            sp.set.as_mut_ptr(),
            Some(&mut sp.keyauto),
            |sc, def| sift_cset_leaf_ok(sc, def),
            c"not a plain integer, text or uuid column".as_ptr(),
        );
        if err.is_null() && !s.is_null() {
            let sr = &*s;
            let ncols = (sr.ncols.max(0) as usize).min(SIFT_COL_MAX_COLS);
            let cols = sift_pg_base::guard::opt_slice(sr.cols, ncols);
            for (c, col) in cols.iter().enumerate() {
                sp.pres[c] = sp.set[c] && sift_cset_pres_leaf_ok(s, col);
            }
        }
        err
    }
}
pub unsafe fn sift_cset_keys(c: *const SiftCPaggColC, out: *mut i64) -> u32 {
    unsafe {
        if c.is_null() || out.is_null() {
            return 0;
        }
        let (cr, mut m) = (&*c, 0usize);
        let keys = sift_pg_base::guard::opt_slice(cr.key, cr.n as usize);
        let dst = sift_pg_base::guard::opt_slice_mut(out, cr.n as usize);
        for (i, &k) in keys.iter().enumerate() {
            if bit_test(cr.nulls, i as u32) || bit_test(cr.ovf, i as u32) {
                continue;
            }
            dst[m] = k;
            m += 1;
        }
        if m > 1 {
            let sl = &mut dst[..m];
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
}
pub unsafe extern "C" fn sift_cset_build(
    keys: *const i64,
    nd: u32,
    limit: u32,
    out: *mut sift_abi::handles::StringInfoData,
) -> bool {
    unsafe {
        if keys.is_null() || out.is_null() || nd < 2 {
            return false;
        }
        let ks = sift_pg_base::guard::opt_slice(keys, nd as usize);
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
        let _ = si_append(out, &buf);
        true
    }
}
pub unsafe fn sift_cset_build_filter(
    keys: *const i64,
    nd: u32,
    max_bytes: usize,
    out: *mut sift_abi::handles::StringInfoData,
) -> bool {
    unsafe {
        if keys.is_null() || out.is_null() || nd < 2 || max_bytes <= SIFT_CSET_HDR {
            return false;
        }
        let ks = sift_pg_base::guard::opt_slice(keys, nd as usize);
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
        let _ = si_append(out.cast(), &buf);
        true
    }
}
fn distinct_offsets(c: &SiftCPaggColC, lo: i64, cap: u64) -> Option<Vec<u64>> {
    unsafe {
        let mut size = 16usize;
        while (size as u64) < cap.saturating_mul(2).saturating_add(2) {
            size *= 2;
        }
        let mut slot = vec![0u64; size];
        let (mut n, mask) = (0u64, size - 1);
        for i in 0..c.n {
            if bit_test(c.nulls, i) || bit_test(c.ovf, i) {
                continue;
            }
            let k = *c.key.add(i as usize);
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
    let (mut st, mut ln, mut maxl) = (Vec::new(), Vec::new(), 0u64);
    for run in off.chunk_by(|&a, &b| b == a + 1) {
        let rlen = (run.len() - 1) as u64;
        st.push(run[0]);
        ln.push(rlen);
        maxl = maxl.max(rlen);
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
pub unsafe extern "C" fn sift_cset_build_pres(
    c: *const SiftCPaggColC,
    max_bytes: usize,
    out: *mut sift_abi::handles::StringInfoData,
) -> bool {
    unsafe {
        if c.is_null() || out.is_null() {
            return false;
        }
        let cr = &*c;
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        let mut nd = 0u64;
        for i in 0..cr.n {
            if bit_test(cr.nulls, i) || bit_test(cr.ovf, i) {
                continue;
            }
            let k = *cr.key.add(i as usize);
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
                if let Some(off) = distinct_offsets(cr, lo, cap) {
                    let buf = encode_list(w, lo, &off);
                    let _ = si_append(out, &buf);
                    return true;
                }
            }
            if max_bytes > SIFT_CSET_HDR {
                if let Some(off) = distinct_offsets(cr, lo, u64::from(cr.n))
                    && let Some(buf) = encode_runs(lo, &off, max_bytes)
                {
                    let _ = si_append(out, &buf);
                    return true;
                }
            }
            return false;
        }
        let mut bits = vec![0u64; nwords as usize];
        for i in 0..cr.n {
            if bit_test(cr.nulls, i) || bit_test(cr.ovf, i) {
                continue;
            }
            let k = *cr.key.add(i as usize);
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
            let _ = si_append(out, &buf);
        } else {
            let mut buf = Vec::with_capacity(SIFT_CSET_HDR + bits.len() * 8);
            push_head(&mut buf, SIFT_CSET_PRES, 0, pop as u32, base as u64);
            for &word in &bits {
                buf.extend_from_slice(&word.to_le_bytes());
            }
            let _ = si_append(out, &buf);
        }
        true
    }
}
