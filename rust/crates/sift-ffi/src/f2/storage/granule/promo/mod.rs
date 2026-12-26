//! Live C-ABI cutover for `src/col/granule/promo.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::col::{
    SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING, SIFT_COLTAG_UNKNOWN,
};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{
    CColIn, CDictEnc, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CHINT_AUTO, SIFT_CHINT_BOOL,
    SIFT_CHINT_NUM64,
};
use crate::f2d_storage_ffi::granule_abi::{
    CChunk, CChunkOpts, CChunkRef, CPromoPrefix, CPromoSpec, CStringInfoData, CZone,
    SIFT_CENC_STR_PROMO, SIFT_CHUNK_ALL_VALID, SIFT_ENC_MASK, SIFT_PROMO_BOOL, SIFT_PROMO_DATE,
    SIFT_PROMO_FLAG_TS_T_SEP, SIFT_PROMO_FLAG_TS_Z_SUFFIX, SIFT_PROMO_FLOAT64, SIFT_PROMO_INT64,
    SIFT_PROMO_NUM64, SIFT_PROMO_PREFIX_DIGITS, SIFT_PROMO_PREFIX_INT, SIFT_PROMO_PREFIX_MAX,
    SIFT_PROMO_TIMESTAMPTZ, SIFT_ZONE_NONE, SIFT_ZONE_PROMO, SIFT_ZONE_PROMO_EXC, maxalign64,
    sift_f2d_gran_chunk_ints_try, sift_f2d_gran_chunk_put_int_try, sift_f2d_gran_double_shortest,
    sift_f2d_gran_prefix_get_head_try, sift_f2d_gran_prefix_put_head_try, sift_f2d_gran_sb_append,
    sift_f2d_gran_sb_init, sift_f2d_gran_sb_pad8, sift_f2d_scope_alloc, sift_f2d_scope_free,
    sift_prefix_derive, sift_prefix_format, sift_prefix_typed, sift_promo_prefix_infer,
};
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf, oom_err};
use crate::ffi_guard;

const SIFT_PROMO_SAMPLE: usize = 4096;
const SIFT_PROMO_MIN_ROWS: usize = 64;
const SIFT_PROMO_DIGITS: usize = 18;
const SIFT_PROMO_FMT_MAX: usize = 40;
const SIFT_PROMO_ARENA_ROW: usize = SIFT_PROMO_PREFIX_MAX + SIFT_PROMO_PREFIX_DIGITS + 1;
const SIFT_PROMO_PART_PERMILLE: i64 = 975;
const SIFT_PROMO_GRANULE_PERCENT: i64 = 90;
const SIFT_PROMO_NSLOTS: usize = 25;
const SIFT_PROMO_SLOT_FLOAT64: usize = 24;

const P10: [i64; 10] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
];

#[inline]
const fn days_from_civil(y: i64, m: i32, d: i32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + (d as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

#[inline]
const fn civil_from_days(z: i64) -> (i64, i32, i32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as i32;
    let m = if mp < 10 {
        (mp + 3) as i32
    } else {
        (mp - 9) as i32
    };
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}

#[inline]
const fn floor_div(a: i64, b: i64) -> i64 {
    let q = a / b;
    let r = a % b;
    if r != 0 && (r < 0) != (b < 0) {
        q - 1
    } else {
        q
    }
}

const MIN_PROMO_DAYS: i64 = days_from_civil(1, 1, 1);
const MAX_PROMO_DAYS: i64 = days_from_civil(9999, 12, 31);

fn promo_days(days: i64) -> Result<i64, sift_host::SiftError> {
    if !(MIN_PROMO_DAYS..=MAX_PROMO_DAYS).contains(&days) {
        return Err(corrupt_err(format!(
            "sift: a promoted date or timestamp of {days} days is outside the years it spells"
        )));
    }
    Ok(days)
}

fn parse_digits(s: &[u8]) -> Option<i64> {
    let mut x = 0i64;
    for &b in s {
        if !b.is_ascii_digit() {
            return None;
        }
        x = x * 10 + i64::from(b - b'0');
    }
    Some(x)
}

fn promo_int(s: &[u8]) -> Option<i64> {
    let neg = !s.is_empty() && s[0] == b'-';
    let from = usize::from(neg);
    if s.len() == from
        || s.len() - from > SIFT_PROMO_DIGITS
        || (s[from] == b'0' && s.len() - from > 1)
    {
        return None;
    }
    let v = parse_digits(&s[from..])?;
    if neg && v == 0 {
        return None;
    }
    Some(if neg { -v } else { v })
}

fn promo_num64(s: &[u8], scale: usize) -> Option<i64> {
    let neg = !s.is_empty() && s[0] == b'-';
    let from = usize::from(neg);
    let mut dot = from;
    while dot < s.len() && s[dot] != b'.' {
        dot += 1;
    }
    if dot == from
        || dot == s.len()
        || s.len() - dot - 1 != scale
        || dot - from + scale > SIFT_PROMO_DIGITS
        || (s[from] == b'0' && dot - from > 1)
    {
        return None;
    }
    let whole = parse_digits(&s[from..dot])?;
    let frac = parse_digits(&s[dot + 1..dot + 1 + scale])?;
    let v = whole * P10[scale] + frac;
    if neg && v == 0 {
        return None;
    }
    Some(if neg { -v } else { v })
}

fn promo_date(s: &[u8]) -> Option<i64> {
    if s.len() < 10 || s[4] != b'-' || s[7] != b'-' {
        return None;
    }
    let y = parse_digits(&s[0..4])?;
    let m = parse_digits(&s[5..7])?;
    let d = parse_digits(&s[8..10])?;
    if y < 1 || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, m as i32, d as i32))
}

fn promo_ts(s: &[u8], pm: CPromoSpec) -> Option<i64> {
    let suffix = if (pm.flags & SIFT_PROMO_FLAG_TS_Z_SUFFIX) != 0 {
        1
    } else {
        6
    };
    let frac = if pm.param != 0 {
        usize::from(pm.param) + 1
    } else {
        0
    };
    let sep = if (pm.flags & SIFT_PROMO_FLAG_TS_T_SEP) != 0 {
        b'T'
    } else {
        b' '
    };
    if s.len() != 19 + frac + suffix || s[10] != sep || s[13] != b':' || s[16] != b':' {
        return None;
    }
    let days = promo_date(&s[0..10])?;
    let h = parse_digits(&s[11..13])?;
    let mi = parse_digits(&s[14..16])?;
    let sec = parse_digits(&s[17..19])?;
    if h > 23 || mi > 59 || sec > 59 {
        return None;
    }
    let mut f = 0i64;
    if frac != 0 {
        if s[19] != b'.' {
            return None;
        }
        f = parse_digits(&s[20..20 + usize::from(pm.param)])?;
    }
    if (pm.flags & SIFT_PROMO_FLAG_TS_Z_SUFFIX) != 0 {
        if s[s.len() - 1] != b'Z' {
            return None;
        }
    } else if &s[s.len() - 6..] != b"+00:00" {
        return None;
    }
    let mult = if pm.param == 3 { 1000 } else { 1 };
    Some((((days * 24 + h) * 60 + mi) * 60 + sec) * 1_000_000 + f * mult)
}

#[inline]
fn f64_key(d: f64) -> i64 {
    let b = d.to_bits() as i64;
    if b < 0 { b ^ i64::MAX } else { b }
}

#[inline]
fn key_f64(v: i64) -> f64 {
    let b = if v < 0 { v ^ i64::MAX } else { v };
    f64::from_bits(b as u64)
}

fn promo_f64(s: &[u8]) -> Option<i64> {
    if s.is_empty() || s.len() >= SIFT_PROMO_FMT_MAX {
        return None;
    }
    let st = core::str::from_utf8(s).ok()?;
    let d: f64 = st.parse().ok()?;
    if !d.is_finite() {
        return None;
    }
    Some(f64_key(d))
}

fn promo_value(pm: CPromoSpec, s: &[u8]) -> Option<i64> {
    match pm.kind {
        SIFT_PROMO_BOOL => {
            if s == b"true" {
                Some(1)
            } else if s == b"false" {
                Some(0)
            } else {
                None
            }
        }
        SIFT_PROMO_INT64 => promo_int(s),
        SIFT_PROMO_NUM64 => promo_num64(s, usize::from(pm.param)),
        SIFT_PROMO_DATE => (s.len() == 10).then(|| promo_date(s)).flatten(),
        SIFT_PROMO_TIMESTAMPTZ => promo_ts(s, pm),
        SIFT_PROMO_FLOAT64 => promo_f64(s),
        _ => None,
    }
}

fn put_digits(out: &mut [u8], mut v: i64, width: usize) -> usize {
    for i in (0..width).rev() {
        out[i] = b'0' + ((v % 10) as u8);
        v /= 10;
    }
    width
}

fn format_ts(pm: CPromoSpec, v: i64, out: &mut [u8]) -> Result<usize, sift_host::SiftError> {
    let days = promo_days(floor_div(v, 86_400_000_000))?;
    let rem = v - days * 86_400_000_000;
    let (y, m, d) = civil_from_days(days);
    let mut n = 0usize;
    n += put_digits(&mut out[n..], y, 4);
    out[n] = b'-';
    n += 1;
    n += put_digits(&mut out[n..], i64::from(m), 2);
    out[n] = b'-';
    n += 1;
    n += put_digits(&mut out[n..], i64::from(d), 2);
    out[n] = if (pm.flags & SIFT_PROMO_FLAG_TS_T_SEP) != 0 {
        b'T'
    } else {
        b' '
    };
    n += 1;
    n += put_digits(&mut out[n..], rem / 3_600_000_000, 2);
    out[n] = b':';
    n += 1;
    n += put_digits(&mut out[n..], (rem / 60_000_000) % 60, 2);
    out[n] = b':';
    n += 1;
    n += put_digits(&mut out[n..], (rem / 1_000_000) % 60, 2);
    if pm.param != 0 {
        out[n] = b'.';
        n += 1;
        let div = if pm.param == 3 { 1000 } else { 1 };
        n += put_digits(
            &mut out[n..],
            (rem % 1_000_000) / div,
            usize::from(pm.param),
        );
    }
    if (pm.flags & SIFT_PROMO_FLAG_TS_Z_SUFFIX) != 0 {
        out[n] = b'Z';
        n += 1;
    } else {
        out[n..n + 6].copy_from_slice(b"+00:00");
        n += 6;
    }
    Ok(n)
}

fn format_value(pm: CPromoSpec, v: i64, out: &mut [u8]) -> Result<usize, sift_host::SiftError> {
    match pm.kind {
        SIFT_PROMO_BOOL => {
            if v != 0 {
                out[..4].copy_from_slice(b"true");
                return Ok(4);
            }
            out[..5].copy_from_slice(b"false");
            return Ok(5);
        }
        SIFT_PROMO_DATE => {
            let (y, m, d) = civil_from_days(promo_days(v)?);
            let mut n = 0usize;
            n += put_digits(&mut out[n..], y, 4);
            out[n] = b'-';
            n += 1;
            n += put_digits(&mut out[n..], i64::from(m), 2);
            out[n] = b'-';
            n += 1;
            n += put_digits(&mut out[n..], i64::from(d), 2);
            return Ok(n);
        }
        SIFT_PROMO_TIMESTAMPTZ => return format_ts(pm, v, out),
        SIFT_PROMO_FLOAT64 => {
            // SAFETY: `out` has at least `SIFT_PROMO_FMT_MAX` writable bytes for PG's shortest decimal formatter.
            let n = unsafe {
                sift_f2d_gran_double_shortest(key_f64(v), out.as_mut_ptr().cast::<c_char>())
            };
            return Ok(n.max(0) as usize);
        }
        _ => {}
    }
    let mut n = 0usize;
    let mut a = if v < 0 {
        out[n] = b'-';
        n += 1;
        0u64.wrapping_sub(v as u64)
    } else {
        v as u64
    };
    let mut tmp = [0u8; 24];
    let mut k = 0usize;
    loop {
        tmp[k] = b'0' + ((a % 10) as u8);
        k += 1;
        a /= 10;
        if a == 0 && !(pm.kind == SIFT_PROMO_NUM64 && k <= usize::from(pm.param)) {
            break;
        }
    }
    for i in (0..k).rev() {
        if pm.kind == SIFT_PROMO_NUM64 && i == usize::from(pm.param) - 1 {
            out[n] = b'.';
            n += 1;
        }
        out[n] = tmp[i];
        n += 1;
    }
    Ok(n)
}

#[inline]
const fn tag_is_text(tag: u8) -> bool {
    tag == SIFT_COLTAG_UNKNOWN || tag == SIFT_COLTAG_STRING
}

fn row_is_typed(pm: CPromoSpec, s: &[u8], tag: u8) -> Option<i64> {
    if pm.orig_tag == SIFT_COLTAG_UNKNOWN {
        if !tag_is_text(tag) {
            return None;
        }
    } else if tag != pm.orig_tag {
        return None;
    }
    if s.is_empty() || s.len() >= SIFT_PROMO_FMT_MAX {
        return None;
    }
    let v = promo_value(pm, s)?;
    let mut back = [0u8; SIFT_PROMO_FMT_MAX];
    let blen = format_value(pm, v, &mut back).ok()?;
    (blen == s.len() && &back[..blen] == s).then_some(v)
}

const fn slot_promo(slot: usize) -> CPromoSpec {
    if slot == 0 {
        CPromoSpec {
            col: 0,
            kind: SIFT_PROMO_BOOL,
            flags: 0,
            param: 0,
            orig_tag: SIFT_COLTAG_BOOLEAN,
            _pad: 0,
        }
    } else if slot == 1 {
        CPromoSpec {
            col: 0,
            kind: SIFT_PROMO_INT64,
            flags: 0,
            param: 0,
            orig_tag: SIFT_COLTAG_NUMBER,
            _pad: 0,
        }
    } else if slot < 11 {
        CPromoSpec {
            col: 0,
            kind: SIFT_PROMO_NUM64,
            flags: 0,
            param: (slot - 1) as u8,
            orig_tag: SIFT_COLTAG_NUMBER,
            _pad: 0,
        }
    } else if slot == 11 {
        CPromoSpec {
            col: 0,
            kind: SIFT_PROMO_DATE,
            flags: 0,
            param: 0,
            orig_tag: 0,
            _pad: 0,
        }
    } else if slot == SIFT_PROMO_SLOT_FLOAT64 {
        CPromoSpec {
            col: 0,
            kind: SIFT_PROMO_FLOAT64,
            flags: 0,
            param: 0,
            orig_tag: SIFT_COLTAG_NUMBER,
            _pad: 0,
        }
    } else {
        let k = slot - 12;
        CPromoSpec {
            col: 0,
            kind: SIFT_PROMO_TIMESTAMPTZ,
            flags: (if (k & 2) != 0 {
                SIFT_PROMO_FLAG_TS_Z_SUFFIX
            } else {
                0
            }) | (if (k & 1) != 0 {
                SIFT_PROMO_FLAG_TS_T_SEP
            } else {
                0
            }),
            param: ((k / 4) * 3) as u8,
            orig_tag: 0,
            _pad: 0,
        }
    }
}

fn pick_slot(count: &[usize; SIFT_PROMO_NSLOTS], sampled: usize) -> Option<usize> {
    let thresh = sampled * 98;
    for (slot, &c) in count.iter().enumerate().take(2) {
        if c * 100 >= thresh {
            return Some(slot);
        }
    }
    let mut best: Option<usize> = None;
    for (slot, &c) in count.iter().enumerate().take(11).skip(2) {
        if c * 100 >= thresh && best.is_none_or(|b| c > count[b]) {
            best = Some(slot);
        }
    }
    if best.is_some() || count[11] * 100 >= thresh {
        return best.or(Some(11));
    }
    for (slot, &c) in count
        .iter()
        .enumerate()
        .take(SIFT_PROMO_SLOT_FLOAT64)
        .skip(12)
    {
        if c * 100 >= thresh && best.is_none_or(|b| c > count[b]) {
            best = Some(slot);
        }
    }
    if best.is_some() {
        best
    } else if count[SIFT_PROMO_SLOT_FLOAT64] * 100 >= thresh {
        Some(SIFT_PROMO_SLOT_FLOAT64)
    } else {
        None
    }
}

#[inline]
const fn promo_valid(pm: CPromoSpec) -> bool {
    match pm.kind {
        SIFT_PROMO_NUM64 => pm.param >= 1 && pm.param <= 9,
        SIFT_PROMO_TIMESTAMPTZ => pm.param == 0 || pm.param == 3 || pm.param == 6,
        SIFT_PROMO_BOOL
        | SIFT_PROMO_INT64
        | SIFT_PROMO_DATE
        | SIFT_PROMO_FLOAT64
        | SIFT_PROMO_PREFIX_INT => true,
        _ => false,
    }
}

#[inline]
unsafe fn col_str_bytes(col: &CColIn, i: usize) -> &[u8] {
    // SAFETY: `col.s` and `col.slen` hold `n` entries.
    let p = unsafe { *col.s.add(i) };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let len = unsafe { *col.slen.add(i) } as usize;
    if len == 0 || p.is_null() {
        &[]
    } else {
        // SAFETY: `p` holds `len` readable bytes.
        unsafe { slice::from_raw_parts(p.cast::<u8>(), len) }
    }
}

/// # Safety
/// `col` and `out` are valid pointers; `dict` is nullable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_promo_infer(
    col: *const CColIn,
    n: c_int,
    dict: *const CDictEnc,
    out: *mut CPromoSpec,
) -> bool {
    if !dict.is_null() {
        // SAFETY: delegates prefix-int inference when dictionary is present.
        return unsafe { sift_promo_prefix_infer(col, n, dict, out) };
    }
    // SAFETY: `col` is valid.
    let cr = unsafe { &*col };
    if cr.kind != (SIFT_CELL_STR as i32)
        || !cr.astext
        || cr.hint != SIFT_CHINT_AUTO
        || !cr.dcode.is_null()
        || cr.group1 > 0
        || cr.s.is_null()
    {
        // SAFETY: fallback to prefix-int inference.
        return unsafe { sift_promo_prefix_infer(col, n, ptr::null(), out) };
    }
    let nr = n.max(0) as usize;
    let mut nn = 0usize;
    for i in 0..nr {
        // SAFETY: `cr.isnull` is null or holds `nr` bools.
        if cr.isnull.is_null() || !unsafe { *cr.isnull.add(i) } {
            nn += 1;
        }
    }
    if nn < SIFT_PROMO_MIN_ROWS {
        return false;
    }
    let step = (nn / SIFT_PROMO_SAMPLE).max(1);
    let mut sampled = 0usize;
    let mut k = 0usize;
    let mut count = [0usize; SIFT_PROMO_NSLOTS];
    for i in 0..nr {
        // SAFETY: `cr.isnull` is null or holds `nr` bools.
        if !cr.isnull.is_null() && unsafe { *cr.isnull.add(i) } {
            continue;
        }
        let cur = k;
        k += 1;
        if !cur.is_multiple_of(step) {
            continue;
        }
        sampled += 1;
        // SAFETY: reads string and optional tag for row `i`.
        let s = unsafe { col_str_bytes(cr, i) };
        let tag = if cr.tag.is_null() {
            0
        } else {
            // SAFETY: `cr.tag` holds `nr` bytes.
            unsafe { *cr.tag.add(i) }
        };
        for (slot, cnt) in count.iter_mut().enumerate() {
            let pm = slot_promo(slot);
            if row_is_typed(pm, s, tag).is_some() {
                *cnt += 1;
            }
        }
    }
    let Some(best) = pick_slot(&count, sampled) else {
        // SAFETY: fallback to prefix-int inference.
        return unsafe { sift_promo_prefix_infer(col, n, ptr::null(), out) };
    };
    let chosen = slot_promo(best);
    // SAFETY: `out` is writable.
    unsafe { *out = chosen };
    let mut conforming = 0i64;
    for i in 0..nr {
        // SAFETY: `cr.isnull` is null or holds `nr` bools.
        if !cr.isnull.is_null() && unsafe { *cr.isnull.add(i) } {
            continue;
        }
        // SAFETY: reads string and optional tag for row `i`.
        let s = unsafe { col_str_bytes(cr, i) };
        let tag = if cr.tag.is_null() {
            0
        } else {
            // SAFETY: `cr.tag` holds `nr` bytes.
            unsafe { *cr.tag.add(i) }
        };
        if row_is_typed(chosen, s, tag).is_some() {
            conforming += 1;
        }
    }
    conforming * 1000 >= (nn as i64) * SIFT_PROMO_PART_PERMILLE
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        || unsafe { sift_promo_prefix_infer(col, n, ptr::null(), out) }
}

/// # Safety
/// `pm`, `col`, and `z` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_promo_zone(
    pm: *const CPromoSpec,
    col: *const CColIn,
    n: c_int,
    z: *mut CZone,
) {
    // SAFETY: pointers are valid.
    let (pmr, cr, zr) = unsafe { (&*pm, &*col, &mut *z) };
    let mut any = false;
    zr.flags = SIFT_ZONE_NONE;
    for i in 0..(n.max(0) as usize) {
        // SAFETY: `cr.isnull` is null or holds `n` bools.
        if !cr.isnull.is_null() && unsafe { *cr.isnull.add(i) } {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            if !cr.tag.is_null() && unsafe { *cr.tag.add(i) } != 0 {
                zr.flags |= SIFT_ZONE_PROMO_EXC;
            }
            continue;
        }
        // SAFETY: reads string and optional tag for row `i`.
        let s = unsafe { col_str_bytes(cr, i) };
        let tag = if cr.tag.is_null() {
            0
        } else {
            // SAFETY: `cr.tag` holds `n` bytes.
            unsafe { *cr.tag.add(i) }
        };
        if let Some(v) = row_is_typed(*pmr, s, tag) {
            if !any {
                zr.min = v;
                zr.max = v;
                any = true;
            } else {
                zr.min = zr.min.min(v);
                zr.max = zr.max.max(v);
            }
        } else {
            zr.flags |= SIFT_ZONE_PROMO_EXC;
        }
    }
    if any {
        zr.flags &= !SIFT_ZONE_NONE;
    }
    zr.flags |= SIFT_ZONE_PROMO
        | (u32::from(pmr.kind) << 8)
        | (u32::from(pmr.param) << 12)
        | (u32::from(pmr.flags) << 16);
}

/// # Safety
/// `s` holds `len` readable bytes; `v` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_promo_literal(
    zone_flags: u32,
    s: *const c_char,
    len: u32,
    v: *mut i64,
) -> bool {
    let l = len as usize;
    if l == 0 || l >= SIFT_PROMO_FMT_MAX || s.is_null() || v.is_null() {
        return false;
    }
    let pm = CPromoSpec {
        col: 0,
        kind: ((zone_flags >> 8) & 0xF) as u8,
        flags: ((zone_flags >> 16) & 0xFF) as u8,
        param: ((zone_flags >> 12) & 0xF) as u8,
        orig_tag: 0,
        _pad: 0,
    };
    if !promo_valid(pm) {
        return false;
    }
    // SAFETY: `s` holds `l` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(s.cast::<u8>(), l) };
    let Some(val) = promo_value(pm, bytes) else {
        return false;
    };
    let mut back = [0u8; SIFT_PROMO_FMT_MAX];
    let Ok(blen) = format_value(pm, val, &mut back) else {
        return false;
    };
    if blen == l && &back[..blen] == bytes {
        // SAFETY: `v` is writable.
        unsafe { *v = val };
        true
    } else {
        false
    }
}

pub(crate) mod ext;
pub(crate) use ext::*;
