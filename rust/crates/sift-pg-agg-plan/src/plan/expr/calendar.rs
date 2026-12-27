//! C-ABI FFI bridge for calendar kernels (`src/agg/vexpr/cal.h`), replacing
//! `src/agg/vexpr/cal.c` and backed by `sift_agg_vexpr::cal`.

use core::ffi::{c_int, c_void};
use core::slice;

use sift_agg_vexpr::cal::{
    VxField, VxUnit, ZoneOff, ZonePiece, vcal_date_to_ts, vcal_date_trunc, vcal_extract_date,
    vcal_extract_ts,
};
use sift_vec::{BitMask2048, VEC_LEN, vec_word_count};

fn load_mask(chk: *const u64, n: u16) -> BitMask2048 {
    let mut mask = BitMask2048::ZERO;
    if chk.is_null() || n == 0 {
        return mask;
    }
    let nw = vec_word_count(n);
    // SAFETY: caller guarantees `chk` has at least `ceil(n / 64)` readable `u64` words.
    let src = unsafe { slice::from_raw_parts(chk, nw) };
    mask.words[..nw].copy_from_slice(src);
    mask
}

/// # Safety
/// When `n_pieces > 0`, `from` and `off` must point to `n_pieces` readable `i64`s.
unsafe fn build_zone(from: *const i64, off: *const i64, n_pieces: c_int) -> Option<ZoneOff> {
    if n_pieces <= 0 || from.is_null() || off.is_null() {
        return None;
    }
    let n = n_pieces as usize;
    // SAFETY: caller guarantees `from` and `off` hold `n` elements.
    let (fs, os) = unsafe {
        (
            slice::from_raw_parts(from, n),
            slice::from_raw_parts(off, n),
        )
    };
    let pieces: Vec<ZonePiece> = fs
        .iter()
        .zip(os.iter())
        .map(|(&from_us, &offset_us)| ZonePiece { from_us, offset_us })
        .collect();
    Some(ZoneOff::from_pieces(pieces))
}

fn unit_from_c(u: c_int) -> VxUnit {
    match u {
        0 => VxUnit::Second,
        1 => VxUnit::Minute,
        2 => VxUnit::Hour,
        3 => VxUnit::Day,
        4 => VxUnit::Week,
        5 => VxUnit::Month,
        6 => VxUnit::Quarter,
        _ => VxUnit::Year,
    }
}

fn field_from_c(f: c_int) -> VxField {
    match f {
        0 => VxField::Year,
        1 => VxField::Quarter,
        2 => VxField::Month,
        3 => VxField::Day,
        4 => VxField::Dow,
        5 => VxField::IsoDow,
        6 => VxField::Doy,
        7 => VxField::Hour,
        8 => VxField::Minute,
        _ => VxField::Epoch,
    }
}

/// Scale of `EXTRACT(field FROM a)` (`vcal_extract_scale`).
pub extern "C" fn vcal_extract_scale(field: c_int, is_date: bool) -> c_int {
    c_int::from(field_from_c(field).scale(is_date))
}

/// Converts `n` PostgreSQL dates (`i32`) to timestamps (`i64`), returning the
/// earliest invalid row in `chk` or `-1`.
///
/// # Safety
/// `d` must hold `n` writable `i64`s; `a` must hold `n` readable `i32`s; `chk`
/// must hold `ceil(n / 64)` readable `u64`s; `zone_from`/`zone_off` must hold
/// `zone_n` readable `i64`s when `zone_n > 0`.
pub unsafe extern "C" fn sift_rs_vcal_date_to_ts(
    d: *mut i64,
    a: *const i32,
    n: u16,
    zone_from: *const i64,
    zone_off: *const i64,
    zone_n: c_int,
    chk: *const u64,
) -> c_int {
    let count = usize::from(n).min(VEC_LEN);
    if count == 0 || d.is_null() || a.is_null() {
        return -1;
    }
    // SAFETY: caller guarantees `a` holds `count` readable `i32`s.
    // SAFETY: caller guarantees `d` holds `count` writable `i64`s.
    let (src, dst) = unsafe {
        (
            slice::from_raw_parts(a, count),
            slice::from_raw_parts_mut(d, count),
        )
    };
    let mask = load_mask(chk, count as u16);
    // SAFETY: `zone_from`/`zone_off` hold `zone_n` elements when `zone_n > 0`.
    let zone = unsafe { build_zone(zone_from, zone_off, zone_n) };
    vcal_date_to_ts(src, count as u16, zone.as_ref(), &mask, dst).map_or(-1, |r| r as c_int)
}

/// Computes `date_trunc(unit, a)` over `n` rows (`d` may alias `a`).
///
/// # Safety
/// `d` and `a` must each be valid for `n` `i64` elements (aliasing allowed);
/// `chk` must hold `ceil(n / 64)` readable `u64`s; `zone_from`/`zone_off` must
/// hold `zone_n` readable `i64`s when `zone_n > 0`.
pub unsafe extern "C" fn sift_rs_vcal_date_trunc(
    d: *mut i64,
    a: *const i64,
    n: u16,
    unit: c_int,
    zone_from: *const i64,
    zone_off: *const i64,
    zone_n: c_int,
    chk: *const u64,
) -> c_int {
    let count = usize::from(n).min(VEC_LEN);
    if count == 0 || d.is_null() || a.is_null() {
        return -1;
    }
    // Copy input first so `d == a` (in-place truncation) never aliases `&` and `&mut`.
    let mut input = [0i64; VEC_LEN];
    // SAFETY: caller guarantees `a` holds `count` readable `i64`s.
    input[..count].copy_from_slice(unsafe { slice::from_raw_parts(a, count) });
    // SAFETY: caller guarantees `d` holds `count` writable `i64`s.
    let dst = unsafe { slice::from_raw_parts_mut(d, count) };
    let mask = load_mask(chk, count as u16);
    // SAFETY: `zone_from`/`zone_off` hold `zone_n` elements when `zone_n > 0`.
    let zone = unsafe { build_zone(zone_from, zone_off, zone_n) };
    vcal_date_trunc(
        &input[..count],
        count as u16,
        unit_from_c(unit),
        zone.as_ref(),
        &mask,
        dst,
    )
    .map_or(-1, |r| r as c_int)
}

/// Computes `EXTRACT(field FROM a)` over `n` rows (`out` may alias `a`).
///
/// # Safety
/// `a` holds `n` `i32`s (`is_date`) or `i64`s (`!is_date`); `out` holds `n`
/// `i64`s or `i128`s (for timestamp `EPOCH`); `chk` and `special` each hold
/// `ceil(n / 64)` `u64` words; `zone_from`/`zone_off` hold `zone_n` `i64`s.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_vcal_extract(
    out: *mut c_void,
    a: *const c_void,
    is_date: bool,
    n: u16,
    field: c_int,
    zone_from: *const i64,
    zone_off: *const i64,
    zone_n: c_int,
    chk: *const u64,
    special: *mut u64,
) {
    let count = usize::from(n).min(VEC_LEN);
    if count == 0 || out.is_null() || a.is_null() || special.is_null() {
        return;
    }
    let fld = field_from_c(field);
    let nw = vec_word_count(count as u16);
    let res = if is_date {
        let mut in_dt = [0i32; VEC_LEN];
        // SAFETY: caller guarantees `a` holds `count` readable `i32`s.
        in_dt[..count].copy_from_slice(unsafe { slice::from_raw_parts(a.cast::<i32>(), count) });
        vcal_extract_date(&in_dt[..count], count as u16, fld)
    } else {
        let mut in_ts = [0i64; VEC_LEN];
        // SAFETY: caller guarantees `a` holds `count` readable `i64`s.
        in_ts[..count].copy_from_slice(unsafe { slice::from_raw_parts(a.cast::<i64>(), count) });
        let mask = load_mask(chk, count as u16);
        // SAFETY: `zone_from`/`zone_off` hold `zone_n` elements when `zone_n > 0`.
        let zone = unsafe { build_zone(zone_from, zone_off, zone_n) };
        vcal_extract_ts(&in_ts[..count], count as u16, fld, zone.as_ref(), &mask)
    };
    match res {
        sift_agg_vexpr::cal::ExtractOutput::I64 { vals, null_special } => {
            // SAFETY: caller guarantees `out` holds `count` writable `i64`s.
            let dst = unsafe { slice::from_raw_parts_mut(out.cast::<i64>(), count) };
            dst.copy_from_slice(&vals[..count]);
            // SAFETY: caller guarantees `special` holds `nw` writable `u64`s.
            let sp_dst = unsafe { slice::from_raw_parts_mut(special, nw) };
            sp_dst.copy_from_slice(&null_special.words[..nw]);
        }
        sift_agg_vexpr::cal::ExtractOutput::I128 { vals, null_special } => {
            // SAFETY: caller guarantees `out` holds `count` writable `i128`s.
            let dst = unsafe { slice::from_raw_parts_mut(out.cast::<i128>(), count) };
            dst.copy_from_slice(&vals[..count]);
            // SAFETY: caller guarantees `special` holds `nw` writable `u64`s.
            let sp_dst = unsafe { slice::from_raw_parts_mut(special, nw) };
            sp_dst.copy_from_slice(&null_special.words[..nw]);
        }
    }
}
