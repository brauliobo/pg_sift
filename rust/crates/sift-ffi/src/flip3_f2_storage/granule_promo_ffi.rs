//! C-ABI FFI exports for `SIFT_PROMO_PREFIX_INT` prefix-integer text promotion
//! (`src/col/granule/promo_prefix.c`), backed by `sift_codec` + `CAbiHost`.

use core::ffi::{c_char, c_int};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_codec::{CcAlg, CcKind, CcMode, CcPolicy, encode_chunk, encode_strs};

use crate::c_host::CAbiHost;
use crate::ffi_guard;
use crate::flip3_f2_storage::corrupt_data;

const PREFIX_MAX: usize = 31;
const PREFIX_DIGITS: usize = 18;
const PREFIX_SAMPLE: usize = 64;
const PREFIX_CANDIDATES: usize = 6;
const PREFIX_TRIAL_ROWS: usize = 8192;
const PREFIX_TRIAL_BYTES: usize = 16 * 1024 * 1024;
const PREFIX_MIN_ROWS: usize = 64;
const PREFIX_CONFORM_PCT: usize = 95;
const PREFIX_GAIN_PCT: usize = 90;
const COLTAG_UNKNOWN: u8 = 0;
const COLTAG_STRING: u8 = 1;

/// C-ABI mirror of `SiftPromoPrefix` in `src/col/granule/int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPromoPrefix {
    pub plen: u8,
    pub min_digits: u8,
    pub prefix: [u8; PREFIX_MAX + 1],
}

#[inline]
fn text_tag(tag: u8) -> bool {
    tag == COLTAG_UNKNOWN || tag == COLTAG_STRING
}

fn derive_prefix(s: &[u8]) -> Option<CSiftPromoPrefix> {
    let len = s.len();
    let mut d = 0usize;
    while d < len && s[len - 1 - d].is_ascii_digit() {
        d += 1;
    }
    if d == 0 || d > PREFIX_DIGITS || len - d > PREFIX_MAX {
        return None;
    }
    let plen = len - d;
    let min_digits = if s[plen] == b'0' && d > 1 { d as u8 } else { 0 };
    let mut prefix = [0u8; PREFIX_MAX + 1];
    prefix[..plen].copy_from_slice(&s[..plen]);
    Some(CSiftPromoPrefix {
        plen: plen as u8,
        min_digits,
        prefix,
    })
}

fn format_prefix(cx: &CSiftPromoPrefix, mut v: i64, out: &mut [u8]) -> usize {
    let plen = usize::from(cx.plen);
    out[..plen].copy_from_slice(&cx.prefix[..plen]);
    let mut tmp = [0u8; 24];
    let mut k = 0usize;
    loop {
        tmp[k] = b'0' + (v % 10) as u8;
        k += 1;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    while k < usize::from(cx.min_digits) {
        tmp[k] = b'0';
        k += 1;
    }
    let mut n = plen;
    for i in (0..k).rev() {
        out[n] = tmp[i];
        n += 1;
    }
    n
}

fn typed_prefix(cx: &CSiftPromoPrefix, s: &[u8], tag: u8) -> Option<i64> {
    let plen = usize::from(cx.plen);
    if !text_tag(tag)
        || s.len() <= plen
        || s.len() - plen > PREFIX_DIGITS
        || s[..plen] != cx.prefix[..plen]
    {
        return None;
    }
    let mut x = 0i64;
    for &b in &s[plen..] {
        if !b.is_ascii_digit() {
            return None;
        }
        x = x * 10 + i64::from(b - b'0');
    }
    let mut back = [0u8; PREFIX_MAX + PREFIX_DIGITS + 1];
    let blen = format_prefix(cx, x, &mut back);
    (blen == s.len() && &back[..blen] == s).then_some(x)
}

/// Formats `cx.prefix + digits(v)` into `out` (`sift_prefix_format`).
///
/// # Safety
/// `cx` is valid; `out` holds at least `PREFIX_MAX + PREFIX_DIGITS + 1` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_prefix_format(
    cx: *const CSiftPromoPrefix,
    v: i64,
    out: *mut c_char,
) -> u32 {
    if cx.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `cx` is valid and `out` has sufficient capacity.
    let pfx = unsafe { &*cx };
    // SAFETY: caller guarantees `out` has room for `PREFIX_MAX + PREFIX_DIGITS + 1` bytes.
    let dst =
        unsafe { slice::from_raw_parts_mut(out.cast::<u8>(), PREFIX_MAX + PREFIX_DIGITS + 1) };
    format_prefix(pfx, v, dst) as u32
}

/// Tests whether `s[0..len)` conforms to `cx` and extracts its integer (`sift_prefix_typed`).
///
/// # Safety
/// `cx` is valid; `s` holds `len` bytes; `v` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_prefix_typed(
    cx: *const CSiftPromoPrefix,
    s: *const c_char,
    len: u32,
    tag: u8,
    v: *mut i64,
) -> bool {
    if cx.is_null() || v.is_null() || (len > 0 && s.is_null()) {
        return false;
    }
    // SAFETY: caller guarantees `cx` is valid.
    let pfx = unsafe { &*cx };
    let bytes = if len == 0 {
        &[][..]
    } else {
        // SAFETY: caller guarantees `s` holds `len` readable bytes.
        unsafe { slice::from_raw_parts(s.cast::<u8>(), len as usize) }
    };
    if let Some(val) = typed_prefix(pfx, bytes, tag) {
        // SAFETY: `v` checked non-null.
        unsafe { *v = val };
        true
    } else {
        false
    }
}

/// Derives a common prefix from sampled strings (`sift_rs_prefix_derive`).
///
/// # Safety
/// `s`, `slen` hold `n` entries; `isnull` and `tag` are null or hold `n` entries; `cx` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_prefix_derive(
    s: *const *const c_char,
    slen: *const u32,
    isnull: *const bool,
    tag: *const u8,
    n: c_int,
    cx: *mut CSiftPromoPrefix,
) -> bool {
    if n <= 0 || s.is_null() || slen.is_null() || cx.is_null() {
        return false;
    }
    let nrows = n as usize;
    // SAFETY: caller guarantees arrays hold `nrows` entries.
    let (s_ptrs, s_lens, nulls, tags) = unsafe { promo_row_slices(s, slen, isnull, tag, nrows) };

    let nn = match nulls {
        Some(ns) => ns.iter().filter(|&&b| !b).count(),
        None => nrows,
    };
    if nn < PREFIX_MIN_ROWS {
        return false;
    }
    let step = (nn / PREFIX_SAMPLE).max(1);
    let mut pick = [0usize; PREFIX_SAMPLE];
    let mut ns = 0usize;
    let mut k = 0usize;
    for i in 0..nrows {
        if nulls.is_some_and(|m| m[i]) {
            continue;
        }
        if k.is_multiple_of(step) {
            pick[ns] = i;
            ns += 1;
            if ns == PREFIX_SAMPLE {
                break;
            }
        }
        k += 1;
    }
    let mut best = 0usize;
    let mut best_cx: Option<CSiftPromoPrefix> = None;
    for &pi in &pick[..ns.min(PREFIX_CANDIDATES)] {
        // SAFETY: caller guarantees `s_ptrs[pi]` holds `s_lens[pi]` readable bytes.
        let bytes =
            unsafe { crate::guard::opt_slice(s_ptrs[pi].cast::<u8>(), s_lens[pi] as usize) };
        let Some(cand) = derive_prefix(bytes) else {
            continue;
        };
        let mut hit = 0usize;
        for &pj in &pick[..ns] {
            // SAFETY: caller guarantees `s_ptrs[pj]` holds `s_lens[pj]` readable bytes.
            let b2 =
                unsafe { crate::guard::opt_slice(s_ptrs[pj].cast::<u8>(), s_lens[pj] as usize) };
            let t2 = tags.map_or(0, |tg| tg[pj]);
            if typed_prefix(&cand, b2, t2).is_some() {
                hit += 1;
            }
        }
        if hit > best {
            best = hit;
            best_cx = Some(cand);
        }
    }
    if ns > 0
        && best * 100 >= ns * PREFIX_CONFORM_PCT
        && let Some(found) = best_cx
    {
        // SAFETY: `cx` checked non-null.
        unsafe { ptr::write(cx, found) };
        return true;
    }
    false
}

#[allow(clippy::type_complexity)]
unsafe fn promo_row_slices<'a>(
    s: *const *const c_char,
    slen: *const u32,
    isnull: *const bool,
    tag: *const u8,
    nrows: usize,
) -> (
    &'a [*const c_char],
    &'a [u32],
    Option<&'a [bool]>,
    Option<&'a [u8]>,
) {
    // SAFETY: caller guarantees non-null arrays hold `nrows` elements.
    unsafe {
        (
            slice::from_raw_parts(s, nrows),
            slice::from_raw_parts(slen, nrows),
            (!isnull.is_null()).then(|| slice::from_raw_parts(isnull, nrows)),
            (!tag.is_null()).then(|| slice::from_raw_parts(tag, nrows)),
        )
    }
}

/// Decides whether `SIFT_PROMO_PREFIX_INT` saves >= 10% over text or part dictionary
/// (`sift_rs_promo_prefix_infer`).
///
/// # Safety
/// All non-null slices must have lengths matching `n` / `dict_n`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_promo_prefix_infer(
    s: *const *const c_char,
    slen: *const u32,
    isnull: *const bool,
    tag: *const u8,
    n: c_int,
    dict_p: *const *const c_char,
    dict_len: *const u32,
    dict_n: u32,
) -> bool {
    let mut cx = CSiftPromoPrefix {
        plen: 0,
        min_digits: 0,
        prefix: [0; PREFIX_MAX + 1],
    };
    // SAFETY: forwards validated arrays.
    if !unsafe { sift_rs_prefix_derive(s, slen, isnull, tag, n, &mut cx) } {
        return false;
    }
    let nrows = n as usize;
    // SAFETY: validated non-null in `sift_rs_prefix_derive`.
    let (s_ptrs, s_lens, nulls, tags) = unsafe { promo_row_slices(s, slen, isnull, tag, nrows) };

    let mut vals: Vec<i64> = Vec::with_capacity(PREFIX_TRIAL_ROWS.min(nrows));
    let mut offs: Vec<u32> = Vec::with_capacity(PREFIX_TRIAL_ROWS.min(nrows) + 1);
    let mut bytes: Vec<u8> = Vec::new();
    let mut xbytes = 0usize;
    offs.push(0);

    for i in 0..nrows {
        if offs.len() > PREFIX_TRIAL_ROWS || bytes.len() >= PREFIX_TRIAL_BYTES {
            break;
        }
        if nulls.is_some_and(|m| m[i]) {
            continue;
        }
        let full_len = s_lens[i] as usize;
        // SAFETY: caller guarantees `s_ptrs[i]` holds `full_len` readable bytes.
        let full = unsafe { crate::guard::opt_slice(s_ptrs[i].cast::<u8>(), full_len) };
        let t_i = tags.map_or(0, |tg| tg[i]);
        let capped = full_len.min(PREFIX_TRIAL_BYTES);
        if let Some(v) = typed_prefix(&cx, full, t_i) {
            vals.push(v);
        } else {
            xbytes += capped + 6;
        }
        bytes.extend_from_slice(&full[..capped]);
        offs.push(bytes.len() as u32);
    }

    let ns = offs.len() - 1;
    let nv = vals.len();
    if nv * 100 < ns * PREFIX_CONFORM_PCT {
        return false;
    }

    let cold_pol = CcPolicy {
        mode: CcMode::Layer,
        alg: CcAlg::Zstd,
        level: 0,
        explicit_encs: false,
        encs: 0,
        fast_decode: false,
    };
    let ints_size = |arr: &[i64]| -> usize {
        if arr.is_empty() {
            return 0;
        }
        let mut buf = Vec::new();
        let _ = encode_chunk(&mut buf, CcKind::Int, arr, None, &cold_pol, &CAbiHost);
        8 + ((buf.len() + 7) & !7)
    };
    let typed = if nv > 0 { ints_size(&vals) + xbytes } else { 0 };

    let total = match nulls {
        Some(ns_arr) => ns_arr.iter().filter(|&&b| !b).count(),
        None => nrows,
    };

    let alt = if dict_n > 0 && !dict_p.is_null() && !dict_len.is_null() {
        let dn = dict_n as usize;
        // SAFETY: caller guarantees `dict_p` and `dict_len` hold `dn` entries.
        let dp = unsafe { slice::from_raw_parts(dict_p, dn) };
        // SAFETY: caller guarantees `dict_len` holds `dn` entries.
        let dl = unsafe { slice::from_raw_parts(dict_len, dn) };
        let mut codes: Vec<i64> = Vec::with_capacity(ns);
        for i in 0..nrows {
            if codes.len() >= ns {
                break;
            }
            if nulls.is_some_and(|m| m[i]) {
                continue;
            }
            // SAFETY: caller guarantees `s_ptrs[i]` holds `s_lens[i]` readable bytes.
            let key =
                unsafe { crate::guard::opt_slice(s_ptrs[i].cast::<u8>(), s_lens[i] as usize) };
            let mut lo = 0usize;
            let mut hi = dn;
            while lo < hi {
                let mid = (lo + hi) / 2;
                // SAFETY: caller guarantees `dp[mid]` holds `dl[mid]` readable bytes.
                let mv = unsafe { crate::guard::opt_slice(dp[mid].cast::<u8>(), dl[mid] as usize) };
                if mv < key {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            codes.push(lo as i64);
        }
        let dbytes: u64 = dl.iter().map(|&l| u64::from(l) + 2).sum();
        let share = (dbytes * (ns as u64) / (total.max(1) as u64)) as usize;
        ints_size(&codes) + share
    } else {
        let mut sbuf = Vec::new();
        let _ = encode_strs(&mut sbuf, &offs, &bytes, &cold_pol, None, &CAbiHost);
        sbuf.len()
    };

    typed * 100 <= alt * PREFIX_GAIN_PCT
}

/// Validates and reads a prefix header from `[b, end)` (`sift_rs_prefix_get_head`).
///
/// # Safety
/// `b` holds `avail` readable bytes; `cx` and `consumed_out` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_prefix_get_head(
    b: *const u8,
    avail: usize,
    cx: *mut CSiftPromoPrefix,
    consumed_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if b.is_null() || cx.is_null() || avail < 8 {
            return Err(corrupt_data(
                "sift: a prefixed chunk is shorter than its prefix",
            ));
        }
        // SAFETY: caller guarantees `b` holds `avail` readable bytes.
        let raw = unsafe { slice::from_raw_parts(b, avail) };
        let plen = usize::from(raw[0]);
        let min_digits = raw[1];
        let need = 8 + ((plen + 7) & !7);
        if plen > PREFIX_MAX || usize::from(min_digits) > PREFIX_DIGITS || avail < need {
            return Err(corrupt_data("sift: the prefix of a chunk is out of range"));
        }
        let mut pfx = CSiftPromoPrefix {
            plen: plen as u8,
            min_digits,
            prefix: [0; PREFIX_MAX + 1],
        };
        pfx.prefix[..plen].copy_from_slice(&raw[8..8 + plen]);
        // SAFETY: `cx` checked non-null.
        unsafe { ptr::write(cx, pfx) };
        if !consumed_out.is_null() {
            // SAFETY: caller guarantees `consumed_out` is writable.
            unsafe { *consumed_out = need };
        }
        Ok(())
    })
}
