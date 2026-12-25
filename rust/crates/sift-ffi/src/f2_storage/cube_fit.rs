//! C-ABI FFI exports for `src/col/f2/cube/object_fit.c` and
//! `src/col/f2/cube/tstride.c`, part 2 of 2 (with `cube.rs`).

#[cfg(feature = "host-pg")]
use crate::f2a_cube_ffi::route_api::object::{
    sift_scope_key_cube_mask_stored, sift_scope_key_dayrange_cube_stored,
    sift_scope_key_days_cubes_stored, sift_scope_key_year_cube_mask_stored,
    sift_scope_node_cube_needs_stored, sift_scope_slice_cube_needs_stored,
};
use core::ffi::c_char;
#[cfg(feature = "host-pg")]
use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_f2_wire::meas_mask::get_varint;
#[cfg(feature = "host-pg")]
use sift_f2_wire::meas_mask::put_varint_vec;

#[cfg(feature = "host-pg")]
use crate::f2_storage::cube::{SiftScopeCubeAccC, SiftScopeNeedMaskC};

const SIFT_TSTRIDE_ROWS: u32 = 256;
const SIFT_GRANULE_STRIDES: usize = 32;
const TSTRIDE_HAS_EMPTY: u8 = 1;

/// C-ABI mirror of `SiftTimeStride` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTimeStrideC {
    pub time_min: i64,
    pub time_max: i64,
}

/// C-ABI mirror of `StringInfoData`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct StringInfoDataC {
    pub data: *mut c_char,
    pub len: i32,
    pub maxlen: i32,
    pub cursor: i32,
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftScopeMetaOpaque {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftScopeL2RootOpaque {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftScopeL1NodeOpaque {
    _private: [u8; 0],
}

#[cfg(feature = "host-pg")]
use crate::f2a_cube_ffi::api_io::{
    sift_scope_excl_cube_mask_stored, sift_scope_excl_dayrange_cube_stored,
    sift_scope_excl_days_cubes_stored, sift_scope_excl_year_cube_mask_stored,
};

#[cfg(feature = "host-pg")]
unsafe extern "C" {
    fn sift_scope_meta_fit(m: *const SiftScopeMetaOpaque, a: *mut SiftScopeCubeAccC);
    fn appendBinaryStringInfo(str: *mut StringInfoDataC, data: *const c_void, datalen: i32);
}

/* ---- 1. object_fit.c ---- */

#[cfg(feature = "host-pg")]
unsafe fn fitted(m: *const SiftScopeMetaOpaque, ok: bool, out: *mut SiftScopeCubeAccC) -> bool {
    if ok {
        // SAFETY: `m` and `out` are valid.
        unsafe { sift_scope_meta_fit(m, out) };
    }
    ok
}

/// # Safety
/// Forwards caller preconditions to `sift_scope_key_cube_mask_stored`.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_key_cube_mask(
    m: *const SiftScopeMetaOpaque,
    r: *const SiftScopeL2RootOpaque,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates to stored reader then widens to current meta.
    unsafe {
        fitted(
            m,
            sift_scope_key_cube_mask_stored(m.cast(), r.cast(), month, need, out),
            out,
        )
    }
}

/// # Safety
/// Forwards caller preconditions to `sift_scope_node_cube_needs_stored`.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_node_cube_needs(
    m: *const SiftScopeMetaOpaque,
    n: *const SiftScopeL1NodeOpaque,
    month: i32,
    distinct: bool,
    dim_bins: bool,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates to stored reader then widens.
    unsafe {
        fitted(
            m,
            sift_scope_node_cube_needs_stored(m.cast(), n.cast(), month, distinct, dim_bins, out),
            out,
        )
    }
}

/// # Safety
/// Forwards caller preconditions to `sift_scope_slice_cube_needs_stored`.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_slice_cube_needs(
    m: *const SiftScopeMetaOpaque,
    slice_id: u32,
    distinct: bool,
    dim_bins: bool,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates to stored reader then widens.
    unsafe {
        fitted(
            m,
            sift_scope_slice_cube_needs_stored(m.cast(), slice_id, distinct, dim_bins, out),
            out,
        )
    }
}

/// # Safety
/// Forwards caller preconditions to `sift_scope_key_year_cube_mask_stored`.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_key_year_cube_mask(
    m: *const SiftScopeMetaOpaque,
    key_ord: u32,
    year: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates to stored reader then widens.
    unsafe {
        fitted(
            m,
            sift_scope_key_year_cube_mask_stored(m.cast(), key_ord, year, need, out),
            out,
        )
    }
}

/// # Safety
/// Forwards caller preconditions to `sift_scope_key_dayrange_cube_stored`.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_key_dayrange_cube(
    m: *const SiftScopeMetaOpaque,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates to stored reader then widens.
    unsafe {
        fitted(
            m,
            sift_scope_key_dayrange_cube_stored(m.cast(), key_ord, lo_day, hi_day, out),
            out,
        )
    }
}

/// # Safety
/// Forwards caller preconditions to `sift_scope_excl_cube_mask_stored`.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_excl_cube_mask(
    m: *const SiftScopeMetaOpaque,
    key_ord: u32,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates to stored reader then widens.
    unsafe {
        fitted(
            m,
            sift_scope_excl_cube_mask_stored(m.cast(), key_ord, month, need, out),
            out,
        )
    }
}

/// # Safety
/// Forwards caller preconditions to `sift_scope_excl_year_cube_mask_stored`.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_excl_year_cube_mask(
    m: *const SiftScopeMetaOpaque,
    key_ord: u32,
    year: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates to stored reader then widens.
    unsafe {
        fitted(
            m,
            sift_scope_excl_year_cube_mask_stored(m.cast(), key_ord, year, need, out),
            out,
        )
    }
}

/// # Safety
/// Forwards caller preconditions to `sift_scope_excl_dayrange_cube_stored`.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_excl_dayrange_cube(
    m: *const SiftScopeMetaOpaque,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates to stored reader then widens.
    unsafe {
        fitted(
            m,
            sift_scope_excl_dayrange_cube_stored(m.cast(), key_ord, lo_day, hi_day, out),
            out,
        )
    }
}

/// # Safety
/// `day` and `has` must hold `hi_day - lo_day + 1` entries.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_key_days_cubes(
    m: *const SiftScopeMetaOpaque,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    day: *mut SiftScopeCubeAccC,
    has: *mut bool,
) -> bool {
    // SAFETY: reads stored day cubes then widens each populated day.
    unsafe {
        if !sift_scope_key_days_cubes_stored(m.cast(), key_ord, lo_day, hi_day, day, has) {
            return false;
        }
        let n = hi_day - lo_day;
        for d in 0..=n {
            if *has.add(d as usize) {
                sift_scope_meta_fit(m, day.add(d as usize));
            }
        }
    }
    true
}

/// # Safety
/// `day` and `has` must hold `hi_day - lo_day + 1` entries.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_excl_days_cubes(
    m: *const SiftScopeMetaOpaque,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    day: *mut SiftScopeCubeAccC,
    has: *mut bool,
) -> bool {
    // SAFETY: reads stored excluded day cubes then widens each populated day.
    unsafe {
        if !sift_scope_excl_days_cubes_stored(m.cast(), key_ord, lo_day, hi_day, day, has) {
            return false;
        }
        let n = hi_day - lo_day;
        for d in 0..=n {
            if *has.add(d as usize) {
                sift_scope_meta_fit(m, day.add(d as usize));
            }
        }
    }
    true
}

/* ---- 2. tstride.c ---- */

#[cfg(feature = "host-pg")]
#[inline]
const fn zig64(v: i64) -> u64 {
    ((v as u64) << 1) ^ ((v >> 63) as u64)
}

#[inline]
const fn unzig64(v: u64) -> i64 {
    ((v >> 1) ^ 0u64.wrapping_sub(v & 1)) as i64
}

#[cfg(feature = "host-pg")]
#[inline]
const fn bit_width(v: u64) -> u32 {
    if v == 0 { 0 } else { 64 - v.leading_zeros() }
}

#[cfg(feature = "host-pg")]
#[inline]
const fn gcd64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

#[inline]
const fn bits_bytes(nvalues: u64, width: u32) -> usize {
    (nvalues * (width as u64)).div_ceil(8) as usize
}

#[cfg(feature = "host-pg")]
fn bits_put(buf: &mut [u8], pos: &mut u64, mut v: u64, mut width: u32) {
    while width > 0 {
        let at = (*pos & 7) as u32;
        let take = width.min(8 - at);
        let mask = (1u32 << take) - 1;
        buf[(*pos >> 3) as usize] |= (((v as u32) & mask) << at) as u8;
        v >>= take;
        width -= take;
        *pos += u64::from(take);
    }
}

fn bits_get(buf: &[u8], pos: &mut u64, width: u32) -> u64 {
    let mut v = 0u64;
    let mut got = 0u32;
    while got < width {
        let at = (*pos & 7) as u32;
        let take = (width - got).min(8 - at);
        let mask = ((1u32 << take) - 1) as u8;
        v |= u64::from((buf[(*pos >> 3) as usize] >> at) & mask) << got;
        got += take;
        *pos += u64::from(take);
    }
    v
}

/// # Safety
/// `time` holds `nrows` i64s; `time_null` is null or holds `nrows` u8s; `out` holds
/// `ceil(nrows / 256)` writable `SiftTimeStrideC` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tstride_build(
    time: *const i64,
    time_null: *const u8,
    nrows: u32,
    out: *mut SiftTimeStrideC,
) -> u32 {
    if nrows == 0 || out.is_null() {
        return 0;
    }
    let ns = nrows.div_ceil(SIFT_TSTRIDE_ROWS);
    // SAFETY: `time` holds `nrows` entries when `nrows > 0`.
    let times = unsafe { slice::from_raw_parts(time, nrows as usize) };
    let nulls = if time_null.is_null() {
        None
    } else {
        // SAFETY: `time_null` holds `nrows` entries.
        Some(unsafe { slice::from_raw_parts(time_null, nrows as usize) })
    };
    for s in 0..ns {
        let mut t = SiftTimeStrideC {
            time_min: i64::MAX,
            time_max: i64::MIN,
        };
        let start = (s * SIFT_TSTRIDE_ROWS) as usize;
        let end = (nrows as usize).min(((s + 1) * SIFT_TSTRIDE_ROWS) as usize);
        for i in start..end {
            if nulls.is_some_and(|n| n[i] != 0) {
                continue;
            }
            let v = times[i];
            if v < t.time_min {
                t.time_min = v;
            }
            if v > t.time_max {
                t.time_max = v;
            }
        }
        // SAFETY: `out` holds `ns` entries.
        unsafe { ptr::write(out.add(s as usize), t) };
    }
    ns
}

#[cfg(feature = "host-pg")]
fn encode_tstride_block(out: &mut Vec<u8>, st: &[SiftTimeStrideC]) {
    let n = st.len().min(SIFT_GRANULE_STRIDES);
    let mut m = [0i64; SIFT_GRANULE_STRIDES];
    let mut d = [0u64; SIFT_GRANULE_STRIDES];
    let mut sp = [0u64; SIFT_GRANULE_STRIDES];
    let mut mask = [0u8; SIFT_GRANULE_STRIDES / 8];
    let mut has_empty = false;

    for i in 0..n {
        let empty = st[i].time_min > st[i].time_max;
        if empty {
            mask[i / 8] |= 1 << (i % 8);
            has_empty = true;
            m[i] = if i == 0 { 0 } else { m[i - 1] };
            sp[i] = 0;
        } else {
            m[i] = st[i].time_min;
            sp[i] = (st[i].time_max as u64).wrapping_sub(st[i].time_min as u64);
        }
    }
    let mut base = 0i64;
    for i in 1..n {
        d[i] = (m[i] as u64).wrapping_sub(m[i - 1] as u64);
        if i == 1 || (d[i] as i64) < base {
            base = d[i] as i64;
        }
    }
    let mut unit = 0u64;
    let mut maxd = 0u64;
    let mut maxs = 0u64;
    for dv in d.iter_mut().take(n).skip(1) {
        *dv = dv.wrapping_sub(base as u64);
        unit = gcd64(unit, *dv);
        maxd = maxd.max(*dv);
    }
    for &sv in sp.iter().take(n) {
        unit = gcd64(unit, sv);
        maxs = maxs.max(sv);
    }
    unit = unit.max(1);
    let wd = bit_width(maxd / unit);
    let ws = bit_width(maxs / unit);

    put_varint_vec(out, n as u64);
    out.push(if has_empty { TSTRIDE_HAS_EMPTY } else { 0 });
    if has_empty {
        out.extend_from_slice(&mask[..n.div_ceil(8)]);
    }
    out.push(wd as u8);
    out.push(ws as u8);
    put_varint_vec(out, zig64(m[0]));
    put_varint_vec(out, zig64(base));
    put_varint_vec(out, unit);
    let mut bits = vec![0u8; bits_bytes(n as u64, wd) + bits_bytes(n as u64, ws) + 1];
    let mut pos = 0u64;
    for &dv in d.iter().take(n).skip(1) {
        bits_put(&mut bits, &mut pos, dv / unit, wd);
    }
    pos = (pos + 7) & !7;
    for &sv in sp.iter().take(n) {
        bits_put(&mut bits, &mut pos, sv / unit, ws);
    }
    out.extend_from_slice(&bits[..pos.div_ceil(8) as usize]);
}

/// # Safety
/// `out` must be a valid PG `StringInfo`; `nstrides` and `strides` hold `ngranules` entries.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tstride_write(
    out: *mut StringInfoDataC,
    ngranules: u32,
    nstrides: *const u32,
    strides: *const *const SiftTimeStrideC,
) {
    if out.is_null() {
        return;
    }
    let ng = ngranules as usize;
    let mut body: Vec<u8> = Vec::new();
    let mut offs: Vec<u32> = Vec::with_capacity(ng + 1);
    for g in 0..ng {
        offs.push(body.len() as u32);
        // SAFETY: `nstrides` and `strides` hold `ng` entries.
        let ns = unsafe { *nstrides.add(g) };
        if ns > 0 {
            // SAFETY: `strides[g]` holds `ns` entries.
            let st_slice = unsafe { slice::from_raw_parts(*strides.add(g), ns as usize) };
            encode_tstride_block(&mut body, st_slice);
        }
    }
    let data_len = body.len() as u32;
    offs.push(data_len);

    let mut sec = Vec::with_capacity(8 + offs.len() * 4 + body.len() + 16);
    sec.extend_from_slice(&ngranules.to_le_bytes());
    sec.extend_from_slice(&data_len.to_le_bytes());
    for o in offs {
        sec.extend_from_slice(&o.to_le_bytes());
    }
    while sec.len() % 8 != 0 {
        sec.push(0);
    }
    sec.extend_from_slice(&body);
    while sec.len() % 8 != 0 {
        sec.push(0);
    }
    // SAFETY: appends assembled section bytes into PG `StringInfo`.
    unsafe {
        appendBinaryStringInfo(out, sec.as_ptr().cast(), sec.len() as i32);
    }
}

fn decode_tstride_block(src: &[u8], out: &mut [SiftTimeStrideC]) -> Option<u32> {
    let mut off = 0usize;
    let (n_u64, adv) = get_varint(src).ok()?;
    off += adv;
    if off >= src.len() {
        return None;
    }
    let flags = src[off];
    off += 1;
    let n = n_u64 as usize;
    if n == 0 || n > SIFT_GRANULE_STRIDES || (flags & !TSTRIDE_HAS_EMPTY) != 0 {
        return None;
    }
    let mut mask = [0u8; SIFT_GRANULE_STRIDES / 8];
    if (flags & TSTRIDE_HAS_EMPTY) != 0 {
        let mlen = n.div_ceil(8);
        if off + mlen > src.len() {
            return None;
        }
        mask[..mlen].copy_from_slice(&src[off..off + mlen]);
        off += mlen;
    }
    if off + 2 > src.len() {
        return None;
    }
    let wd = u32::from(src[off]);
    let ws = u32::from(src[off + 1]);
    off += 2;
    let (m0_zig, adv) = get_varint(&src[off..]).ok()?;
    off += adv;
    let (base_zig, adv) = get_varint(&src[off..]).ok()?;
    off += adv;
    let (unit, adv) = get_varint(&src[off..]).ok()?;
    off += adv;

    let mut cur = unzig64(m0_zig);
    let base = unzig64(base_zig);
    if wd > 64 || ws > 64 || unit == 0 || (n == 1 && wd != 0) {
        return None;
    }
    let need = bits_bytes((n - 1) as u64, wd) + bits_bytes(n as u64, ws);
    if src.len() - off != need {
        return None;
    }
    let bits = &src[off..];
    let mut pos = 0u64;
    for (i, slot) in out.iter_mut().enumerate().take(n) {
        if i > 0 {
            let delta = bits_get(bits, &mut pos, wd).wrapping_mul(unit);
            cur = (cur as u64).wrapping_add(base as u64).wrapping_add(delta) as i64;
        }
        slot.time_min = cur;
    }
    pos = (pos + 7) & !7;
    for i in 0..n {
        let span = bits_get(bits, &mut pos, ws).wrapping_mul(unit);
        if ((mask[i / 8] >> (i % 8)) & 1) != 0 {
            if span != 0 {
                return None;
            }
            out[i] = SiftTimeStrideC {
                time_min: i64::MAX,
                time_max: i64::MIN,
            };
            continue;
        }
        out[i].time_max = (out[i].time_min as u64).wrapping_add(span) as i64;
        if out[i].time_max < out[i].time_min {
            return None;
        }
    }
    Some(n as u32)
}

/// # Safety
/// `p` must be readable for `len` bytes; `out` must hold `SIFT_GRANULE_STRIDES` entries; `n` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tstride_read(
    p: *const c_char,
    len: u64,
    gidx: u32,
    out: *mut SiftTimeStrideC,
    n: *mut u32,
) -> bool {
    if p.is_null() || out.is_null() || n.is_null() || len < 8 {
        return false;
    }
    // SAFETY: `p` is readable for `len` bytes.
    let bytes = unsafe { slice::from_raw_parts(p.cast::<u8>(), len as usize) };
    let ng = u32::from_le_bytes(bytes[0..4].try_into().unwrap_or([0; 4]));
    let data_len = u32::from_le_bytes(bytes[4..8].try_into().unwrap_or([0; 4]));
    let data_off = (8u64 + (u64::from(ng) + 1) * 4).div_ceil(8) * 8;
    let aligned_data = u64::from(data_len).div_ceil(8) * 8;
    if gidx >= ng || len != data_off.saturating_add(aligned_data) {
        return false;
    }
    let off_a = 8 + (gidx as usize) * 4;
    let off_b = off_a + 4;
    let a = u32::from_le_bytes(bytes[off_a..off_a + 4].try_into().unwrap_or([0; 4]));
    let b = u32::from_le_bytes(bytes[off_b..off_b + 4].try_into().unwrap_or([0; 4]));
    if a > b || b > data_len {
        return false;
    }
    // SAFETY: `n` is valid writable u32.
    unsafe { *n = 0 };
    if a == b {
        return true;
    }
    // SAFETY: `out` holds `SIFT_GRANULE_STRIDES` writable entries.
    let out_slice = unsafe { slice::from_raw_parts_mut(out, SIFT_GRANULE_STRIDES) };
    let start = (data_off as usize) + (a as usize);
    let end = (data_off as usize) + (b as usize);
    let Some(got) = decode_tstride_block(&bytes[start..end], out_slice) else {
        return false;
    };
    // SAFETY: `n` is valid writable u32.
    unsafe { *n = got };
    true
}
