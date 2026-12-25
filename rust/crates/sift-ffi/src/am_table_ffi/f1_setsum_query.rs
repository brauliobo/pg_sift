//! Format 1 small-set / presence / runs decoding & querying (`src/col/f1/setsum.h`).

use crate::am_table_ffi::f1_setsum::{
    RUNS_AUX, RUNS_OFF_CAP, SIFT_CSET_BLOOM, SIFT_CSET_EXACT, SIFT_CSET_HDR, SIFT_CSET_LIMIT_MAX,
    SIFT_CSET_PLIST, SIFT_CSET_PRES, SIFT_CSET_PROBES, SIFT_CSET_RUNS, SiftCSetC, bloom_add,
    bloom_has, exact_at, pres_word, runs_last, runs_nr, runs_start, runs_wl, runs_ws,
};
use crate::am_table_ffi::host_helpers::host_limit;

/// Parses a stored small-set / presence / runs summary (`sift_cset_open`).
///
/// # Safety
/// `blob` must be readable for `len` bytes; `s` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cset_open(blob: *const u8, len: u32, s: *mut SiftCSetC) -> bool {
    if blob.is_null() || s.is_null() || (len as usize) < SIFT_CSET_HDR {
        return false;
    }
    // SAFETY: caller guarantees `blob` has `len` readable bytes.
    let b = unsafe { core::slice::from_raw_parts(blob, len as usize) };
    let kind = b[0];
    let aux = b[1];
    let flags = u16::from_le_bytes([b[2], b[3]]);
    let n = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
    let v = u64::from_le_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]);
    // SAFETY: `s` is writable and `blob.add(16)` is within `blob[..len]`.
    let sr = unsafe { &mut *s };
    *sr = SiftCSetC {
        kind,
        aux,
        n,
        base: 0,
        nbits: 0,
        // SAFETY: `len >= 16`.
        data: unsafe { blob.add(SIFT_CSET_HDR) },
        dlen: 0,
    };
    let min_n = if matches!(kind, SIFT_CSET_PRES | SIFT_CSET_PLIST | SIFT_CSET_RUNS) {
        1
    } else {
        2
    };
    if flags != 0 || n < min_n {
        return false;
    }
    let body_len = (len as usize) - SIFT_CSET_HDR;

    match kind {
        SIFT_CSET_RUNS => {
            let ws = usize::from(runs_ws(sr));
            let wl = usize::from(runs_wl(sr));
            let vi = v as i64;
            if (aux & 0xf0) != RUNS_AUX
                || vi > (RUNS_OFF_CAP as i64)
                || vi < -(RUNS_OFF_CAP as i64)
                || body_len == 0
                || !body_len.is_multiple_of(ws + wl)
            {
                return false;
            }
            sr.base = vi;
            sr.dlen = body_len as u32;
            let nr = runs_nr(sr);
            let mut keys = 0u64;
            let mut prev = 0u64;
            for i in 0..nr {
                // SAFETY: `i < nr` and `dlen` verified above.
                let st = unsafe { runs_start(sr, i) };
                // SAFETY: `i < nr`.
                let last = unsafe { runs_last(sr, i) };
                let bad_order = if i == 0 { st != 0 } else { st < prev + 2 };
                if st > RUNS_OFF_CAP || last >= RUNS_OFF_CAP || bad_order {
                    return false;
                }
                keys += last - st + 1;
                prev = last;
                if keys > u64::from(n) {
                    return false;
                }
            }
            keys == u64::from(n)
        }
        SIFT_CSET_PRES => {
            let nw = (body_len / 8) as u64;
            if aux != 0
                || nw == 0
                || !body_len.is_multiple_of(8)
                || (v & 63) != 0
                || nw >= (1u64 << 32)
                || (v as i64) > i64::MAX - ((nw * 64) as i64)
            {
                return false;
            }
            sr.base = v as i64;
            sr.nbits = nw * 64;
            let mut pop = 0u64;
            for w in 0..nw {
                // SAFETY: `w < nw`.
                pop += u64::from(unsafe { pres_word(sr, w) }.count_ones());
            }
            // SAFETY: `nw >= 1`.
            pop == u64::from(n)
                && unsafe { pres_word(sr, 0) } != 0
                && unsafe { pres_word(sr, nw - 1) } != 0
        }
        SIFT_CSET_EXACT | SIFT_CSET_PLIST => {
            let lim = host_limit(c"set_keys_max", SIFT_CSET_LIMIT_MAX).max(0) as u32;
            if !matches!(aux, 1 | 2 | 4 | 8)
                || (kind == SIFT_CSET_EXACT && n > lim)
                || u64::from(n) * u64::from(aux) != body_len as u64
            {
                return false;
            }
            sr.base = v as i64;
            // SAFETY: `body_len == n * aux` verified above.
            let mut prev = unsafe { exact_at(sr, 0) };
            if prev != 0 {
                return false;
            }
            for i in 1..n {
                // SAFETY: `i < n`.
                let cur = unsafe { exact_at(sr, i) };
                if cur <= prev {
                    return false;
                }
                prev = cur;
            }
            true
        }
        SIFT_CSET_BLOOM => {
            if !(1..=16).contains(&aux)
                || v < 64
                || !v.is_multiple_of(8)
                || v >= (1u64 << 32)
                || (v / 8) != body_len as u64
                || u64::from(n) > v
            {
                return false;
            }
            sr.nbits = v;
            b[SIFT_CSET_HDR..].iter().any(|&byte| byte != 0)
        }
        _ => false,
    }
}

unsafe fn pres_any(s: &SiftCSetC, lo: i64, hi: i64) -> bool {
    if hi < s.base || lo > hi {
        return false;
    }
    let a = if lo <= s.base {
        0
    } else {
        (lo as u64).wrapping_sub(s.base as u64)
    };
    let mut b = (hi as u64).wrapping_sub(s.base as u64);
    if a >= s.nbits {
        return false;
    }
    b = b.min(s.nbits - 1);
    for w in (a / 64)..=(b / 64) {
        // SAFETY: `w < s.nbits / 64`.
        let mut m = unsafe { pres_word(s, w) };
        if w == a / 64 {
            m &= !0u64 << (a % 64);
        }
        if w == b / 64 {
            m &= !0u64 >> (63 - (b % 64));
        }
        if m != 0 {
            return true;
        }
    }
    false
}

/// # Safety
/// `s` must have been opened by `sift_cset_open`.
pub unsafe extern "C" fn sift_cset_may_hold(s: *const SiftCSetC, lo: i64, hi: i64) -> bool {
    if s.is_null() {
        return true;
    }
    // SAFETY: caller guarantees valid opened `s`.
    let sr = unsafe { &*s };
    match sr.kind {
        SIFT_CSET_PRES => {
            // SAFETY: `sr` opened by `sift_cset_open`.
            unsafe { pres_any(sr, lo, hi) }
        }
        SIFT_CSET_RUNS => {
            if hi < sr.base {
                return false;
            }
            let dlo = if lo <= sr.base {
                0
            } else {
                (lo as u64).wrapping_sub(sr.base as u64)
            };
            let dhi = (hi as u64).wrapping_sub(sr.base as u64);
            let nr = runs_nr(sr);
            let mut a = 0u32;
            let mut b = nr;
            while a < b {
                let m = a + (b - a) / 2;
                // SAFETY: `m < nr`.
                if unsafe { runs_last(sr, m) } < dlo {
                    a = m + 1;
                } else {
                    b = m;
                }
            }
            // SAFETY: checked `a < nr`.
            a < nr && unsafe { runs_start(sr, a) } <= dhi
        }
        SIFT_CSET_EXACT | SIFT_CSET_PLIST => {
            if hi < sr.base {
                return false;
            }
            let dlo = if lo <= sr.base {
                0
            } else {
                (lo as u64).wrapping_sub(sr.base as u64)
            };
            let dhi = (hi as u64).wrapping_sub(sr.base as u64);
            let mut a = 0u32;
            let mut b = sr.n;
            while a < b {
                let m = a + (b - a) / 2;
                // SAFETY: `m < sr.n`.
                if unsafe { exact_at(sr, m) } < dlo {
                    a = m + 1;
                } else {
                    b = m;
                }
            }
            // SAFETY: checked `a < sr.n`.
            a < sr.n && unsafe { exact_at(sr, a) } <= dhi
        }
        _ => {
            if (hi as u64).wrapping_sub(lo as u64) >= SIFT_CSET_PROBES {
                return true;
            }
            let mut k = lo;
            loop {
                // SAFETY: `sr` opened by `sift_cset_open`.
                if unsafe { bloom_has(sr, k) } {
                    return true;
                }
                if k == hi {
                    return false;
                }
                k = k.wrapping_add(1);
            }
        }
    }
}

/// # Safety
/// `s` must be opened by `sift_cset_open`; `lo` and `hi` must be valid writable pointers.
pub unsafe extern "C" fn sift_cset_span(s: *const SiftCSetC, lo: *mut i64, hi: *mut i64) -> bool {
    if s.is_null() || lo.is_null() || hi.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid opened `s`.
    let sr = unsafe { &*s };
    let (l, h) = match sr.kind {
        SIFT_CSET_PRES => (
            sr.base,
            (sr.base as u64).wrapping_add(sr.nbits).wrapping_sub(1) as i64,
        ),
        SIFT_CSET_RUNS => {
            let nr = runs_nr(sr);
            // SAFETY: `nr >= 1` validated in `sift_cset_open`.
            let l = (sr.base as u64).wrapping_add(unsafe { runs_start(sr, 0) }) as i64;
            // SAFETY: `nr - 1 < nr`.
            let h = (sr.base as u64).wrapping_add(unsafe { runs_last(sr, nr - 1) }) as i64;
            (l, h)
        }
        SIFT_CSET_EXACT | SIFT_CSET_PLIST => {
            // SAFETY: `sr.n >= 1` validated in `sift_cset_open`.
            let l = (sr.base as u64).wrapping_add(unsafe { exact_at(sr, 0) }) as i64;
            // SAFETY: `sr.n - 1 < sr.n`.
            let h = (sr.base as u64).wrapping_add(unsafe { exact_at(sr, sr.n - 1) }) as i64;
            (l, h)
        }
        _ => return false,
    };
    // SAFETY: `lo` and `hi` are valid writable pointers.
    unsafe {
        *lo = l;
        *hi = h;
    }
    true
}

/// # Safety
/// `s` must be an opened EXACT/PLIST/RUNS summary; `out` must have room for `s.n` i64s.
pub unsafe extern "C" fn sift_cset_members(s: *const SiftCSetC, out: *mut i64) {
    if s.is_null() || out.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `s`.
    let sr = unsafe { &*s };
    if sr.kind == SIFT_CSET_RUNS {
        let mut m = 0u32;
        let nr = runs_nr(sr);
        for i in 0..nr {
            // SAFETY: `i < nr`.
            let st = unsafe { runs_start(sr, i) };
            // SAFETY: `i < nr`.
            let rlen = unsafe { runs_last(sr, i) } - st + 1;
            for k in 0..rlen {
                if m >= sr.n {
                    break;
                }
                let val = (sr.base as u64).wrapping_add(st).wrapping_add(k) as i64;
                // SAFETY: `m < sr.n`.
                unsafe { *out.add(m as usize) = val };
                m += 1;
            }
        }
        return;
    }
    for i in 0..sr.n {
        // SAFETY: `i < sr.n`.
        let val = (sr.base as u64).wrapping_add(unsafe { exact_at(sr, i) }) as i64;
        // SAFETY: `i < sr.n`.
        unsafe { *out.add(i as usize) = val };
    }
}

/// # Safety
/// `s` must be opened by `sift_cset_open`; `keys` must have `nd` readable ascending i64s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cset_matches(s: *const SiftCSetC, keys: *const i64, nd: u32) -> bool {
    if s.is_null() || (nd > 0 && keys.is_null()) {
        return false;
    }
    // SAFETY: caller guarantees valid `s`.
    let sr = unsafe { &*s };
    if sr.n != nd {
        return false;
    }
    // SAFETY: caller guarantees `keys` has `nd` readable elements.
    let ks = unsafe { core::slice::from_raw_parts(keys, nd as usize) };
    match sr.kind {
        SIFT_CSET_PRES => ks.iter().all(|&k| {
            // SAFETY: `sr` opened by `sift_cset_open`.
            unsafe { pres_any(sr, k, k) }
        }),
        SIFT_CSET_RUNS => {
            let mut m = 0usize;
            let nr = runs_nr(sr);
            for i in 0..nr {
                // SAFETY: `i < nr`.
                let st = unsafe { runs_start(sr, i) };
                // SAFETY: `i < nr`.
                let rlen = unsafe { runs_last(sr, i) } - st + 1;
                for k in 0..rlen {
                    let want = (sr.base as u64).wrapping_add(st).wrapping_add(k) as i64;
                    if m >= ks.len() || ks[m] != want {
                        return false;
                    }
                    m += 1;
                }
            }
            m == ks.len()
        }
        SIFT_CSET_EXACT | SIFT_CSET_PLIST => {
            for (i, &k) in ks.iter().enumerate() {
                // SAFETY: `i < sr.n`.
                let got = (sr.base as u64).wrapping_add(unsafe { exact_at(sr, i as u32) }) as i64;
                if got != k {
                    return false;
                }
            }
            true
        }
        _ => {
            let nbytes = (sr.nbits / 8) as usize;
            let mut bits = vec![0u8; nbytes];
            for &k in ks {
                bloom_add(&mut bits, sr.nbits, u32::from(sr.aux), k);
            }
            // SAFETY: `sr.data` has `nbytes` readable bytes.
            let stored = unsafe { core::slice::from_raw_parts(sr.data, nbytes) };
            bits.as_slice() == stored
        }
    }
}
