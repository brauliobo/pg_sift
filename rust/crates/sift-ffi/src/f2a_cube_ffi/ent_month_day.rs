//! Live Rust replacement for `src/col/f2/cube/ent_month_day.c`.
//!
//! Per-(entity, month) day-presence bitmasks for rolling-day distinct entity
//! counts in `SEC_SCOPE_ENTITY_MONTH`.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::meas_mask::SIFT_SCOPE_MEAS_WORDS;

use crate::f2a_cube_ffi::abi::{
    EmSlotHdrC, SIFT_EM_DM_WIDE_LEN, SIFT_EM_DM_WIRE_BYTES, SIFT_SCOPE_MEAS_CAP,
    SIFT_SCOPE_NO_MONTH, SiftEmDayMaskHdrC, SiftEmDayMasksC, SiftMeasMaskC, SiftScopeCubeAccC,
    SiftScopeEntityMonthEntryC, SiftScopeEntityMonthHeaderC, SiftScopeShapeC, sift_f2a_bytes_read,
    sift_f2a_em_find_entity, sift_f2a_em_open_sec_hdr, sift_f2a_em_presence_done,
    sift_f2a_em_read_cube_presence, sift_f2a_meta_em_sec, sift_f2a_section_len,
};
use crate::f2a_cube_ffi::cube::scope_month_of;
use crate::f2a_cube_ffi::dayblock::{
    sift_day_time_ok, sift_scope_day_of, sift_scope_day_start, sift_scope_month_end,
    sift_scope_month_start,
};
use crate::f2a_cube_ffi::extrema::{mm_and, mm_andnot, mm_any, mm_or, mm_popcount, mm_set};
use crate::f2a_cube_ffi::wire::{put_pod, si_append};

#[inline]
fn mm_next(m: &mut SiftMeasMaskC) -> Option<u32> {
    let mut w = m.to_wire();
    let r = w.next_bit();
    *m = SiftMeasMaskC::from_wire(w);
    r
}

/// FFI entrypoint for `sift_em_dm_encode`.
///
/// # Safety
/// `dm` (may be null), `out`, and `len_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_dm_encode(
    dm: *const SiftEmDayMasksC,
    nmeas: u32,
    out: *mut c_void,
    len_out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if dm.is_null() {
        // SAFETY: `len_out` is valid.
        unsafe { *len_out = 0 };
        return SiftStatus::Ok;
    }
    // SAFETY: `dm` is valid.
    let dmr = unsafe { &*dm };
    if !dmr.valid || dmr.day_mask == 0 {
        // SAFETY: `len_out` is valid.
        unsafe { *len_out = 0 };
        return SiftStatus::Ok;
    }
    let lim = nmeas.min(SIFT_SCOPE_MEAS_CAP);
    let mut full = SiftMeasMaskC::default();
    let mut part = SiftMeasMaskC::default();
    let skip = dmr.skip_mask;
    for m in 0..lim {
        let mm = dmr.meas_day_mask[m as usize] & dmr.day_mask;
        if mm == 0 {
            continue;
        }
        if mm == dmr.day_mask {
            mm_set(&mut full, m);
        } else {
            mm_set(&mut part, m);
        }
    }
    let has_hi =
        full.to_wire().has_high32() || part.to_wire().has_high32() || skip.to_wire().has_high32();
    let mut buf = Vec::with_capacity(64);
    let ret_len = if !has_hi {
        let hdr = SiftEmDayMaskHdrC {
            day_mask: dmr.day_mask,
            full_meas_mask: full.w[0] as u32,
            part_meas_mask: part.w[0] as u32,
            skip_mask: skip.w[0] as u32,
        };
        put_pod(&mut buf, &hdr);
        let mut pm = hdr.part_meas_mask;
        while pm != 0 {
            let m = pm.trailing_zeros() as usize;
            let v = dmr.meas_day_mask[m] & dmr.day_mask;
            buf.extend_from_slice(&v.to_ne_bytes());
            pm &= pm - 1;
        }
        buf.len() as u8
    } else {
        let nwords = SIFT_SCOPE_MEAS_WORDS as u16;
        let total_len = (size_of::<u16>()
            + size_of::<u32>()
            + size_of::<u16>()
            + 3 * size_of::<[u64; SIFT_SCOPE_MEAS_WORDS]>()
            + (mm_popcount(part) as usize) * size_of::<u32>()) as u16;
        buf.extend_from_slice(&total_len.to_ne_bytes());
        buf.extend_from_slice(&dmr.day_mask.to_ne_bytes());
        buf.extend_from_slice(&nwords.to_ne_bytes());
        put_pod(&mut buf, &full.w);
        put_pod(&mut buf, &part.w);
        put_pod(&mut buf, &skip.w);
        let mut pm = part;
        while let Some(m) = mm_next(&mut pm) {
            let v = dmr.meas_day_mask[m as usize] & dmr.day_mask;
            buf.extend_from_slice(&v.to_ne_bytes());
        }
        SIFT_EM_DM_WIDE_LEN
    };
    // SAFETY: appends encoded day mask to `out`.
    let st = unsafe { si_append(out, &buf, err) };
    if st.is_ok() {
        // SAFETY: `len_out` is valid.
        unsafe { *len_out = ret_len };
    }
    st
}

pub(crate) unsafe fn em_dm_wire_len_inner(
    sec: *const c_void,
    off: u64,
    entry_dmlen: u8,
    len_out: &mut u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `sec` is valid.
    let slen = unsafe { sift_f2a_section_len(sec) };
    if entry_dmlen < SIFT_EM_DM_WIDE_LEN {
        *len_out = u32::from(entry_dmlen);
        return Ok(entry_dmlen == 0 || (off <= slen && u64::from(entry_dmlen) <= slen - off));
    }
    if off > slen || 2 > slen - off {
        return Ok(false);
    }
    let mut wlen = 0u16;
    // SAFETY: reads 2-byte length via `SIFT_HOST_TRY`.
    let st =
        unsafe { sift_f2a_bytes_read(sec, off, 2, ptr::from_mut(&mut wlen).cast::<c_void>(), err) };
    if !st.is_ok() {
        return Err(st);
    }
    let min_hdr = (size_of::<u16>() + size_of::<u32>() + size_of::<u16>()) as u16;
    if wlen < min_hdr || usize::from(wlen) > SIFT_EM_DM_WIRE_BYTES || u64::from(wlen) > slen - off {
        return Ok(false);
    }
    *len_out = u32::from(wlen);
    Ok(true)
}

/// FFI entrypoint for `sift_em_dm_wire_len`.
///
/// # Safety
/// `sec`, `len_out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_dm_wire_len(
    sec: *const c_void,
    off: u64,
    entry_dmlen: u8,
    len_out: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointers are valid.
    match unsafe { em_dm_wire_len_inner(sec, off, entry_dmlen, &mut *len_out, err) } {
        Ok(ok) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// # Safety
/// `bytes` (for `len` bytes) and `out` must be valid.
pub unsafe extern "C" fn sift_em_dm_decode(
    bytes: *const c_char,
    len: u32,
    wide: bool,
    out: *mut SiftEmDayMasksC,
) -> bool {
    // SAFETY: zeroes `*out`.
    unsafe { ptr::write_bytes(out, 0, 1) };
    // SAFETY: `out` is valid.
    let or = unsafe { &mut *out };
    let sl = if len == 0 {
        &[][..]
    } else {
        // SAFETY: `bytes` spans `len` bytes.
        unsafe { core::slice::from_raw_parts(bytes.cast::<u8>(), len as usize) }
    };
    if !wide {
        let hdr_sz = size_of::<SiftEmDayMaskHdrC>();
        if sl.len() < hdr_sz {
            return false;
        }
        let mut hdr = SiftEmDayMaskHdrC::default();
        // SAFETY: copies 16-byte POD header.
        unsafe {
            ptr::copy_nonoverlapping(sl.as_ptr(), ptr::from_mut(&mut hdr).cast::<u8>(), hdr_sz);
        }
        let npart = hdr.part_meas_mask.count_ones() as usize;
        if sl.len() != hdr_sz + npart * size_of::<u32>() {
            return false;
        }
        or.valid = true;
        or.day_mask = hdr.day_mask;
        or.skip_mask = SiftMeasMaskC {
            w: [u64::from(hdr.skip_mask), 0],
        };
        let mut fm = hdr.full_meas_mask;
        while fm != 0 {
            or.meas_day_mask[fm.trailing_zeros() as usize] = hdr.day_mask;
            fm &= fm - 1;
        }
        let mut pos = hdr_sz;
        let mut pm = hdr.part_meas_mask;
        while pm != 0 {
            let v = u32::from_ne_bytes([sl[pos], sl[pos + 1], sl[pos + 2], sl[pos + 3]]);
            pos += 4;
            or.meas_day_mask[pm.trailing_zeros() as usize] = v;
            pm &= pm - 1;
        }
        return true;
    }
    if sl.len() < 8 {
        return false;
    }
    let total_len = u16::from_ne_bytes([sl[0], sl[1]]);
    let day_mask = u32::from_ne_bytes([sl[2], sl[3], sl[4], sl[5]]);
    let nwords = u16::from_ne_bytes([sl[6], sl[7]]) as usize;
    if usize::from(total_len) != sl.len() || nwords == 0 || nwords > SIFT_SCOPE_MEAS_WORDS {
        return false;
    }
    let hdr_sz = 8 + 3 * nwords * size_of::<u64>();
    if sl.len() < hdr_sz {
        return false;
    }
    let mut full = SiftMeasMaskC::default();
    let mut part = SiftMeasMaskC::default();
    let mut skip = SiftMeasMaskC::default();
    let mut pos = 8usize;
    for mask in [&mut full, &mut part, &mut skip] {
        for w in &mut mask.w[..nwords] {
            *w = u64::from_ne_bytes(sl[pos..pos + 8].try_into().unwrap_or([0; 8]));
            pos += 8;
        }
    }
    if sl.len() != hdr_sz + (mm_popcount(part) as usize) * size_of::<u32>() {
        return false;
    }
    or.valid = true;
    or.day_mask = day_mask;
    or.skip_mask = skip;
    while let Some(m) = mm_next(&mut full) {
        or.meas_day_mask[m as usize] = day_mask;
    }
    while let Some(m) = mm_next(&mut part) {
        let v = u32::from_ne_bytes([sl[pos], sl[pos + 1], sl[pos + 2], sl[pos + 3]]);
        pos += 4;
        or.meas_day_mask[m as usize] = v;
    }
    true
}

/// # Safety
/// `dst` must be valid; `src` may be null.
pub unsafe extern "C" fn sift_em_dm_merge(dst: *mut SiftEmDayMasksC, src: *const SiftEmDayMasksC) {
    // SAFETY: `dst` is valid.
    let dr = unsafe { &mut *dst };
    if !dr.valid || src.is_null() {
        dr.valid = false;
        return;
    }
    // SAFETY: `src` is non-null.
    let sr = unsafe { &*src };
    if !sr.valid {
        dr.valid = false;
        return;
    }
    dr.day_mask |= sr.day_mask;
    dr.skip_mask = mm_or(dr.skip_mask, sr.skip_mask);
    for m in 0..(SIFT_SCOPE_MEAS_CAP as usize) {
        dr.meas_day_mask[m] |= sr.meas_day_mask[m];
    }
}

#[inline]
fn em_dm_day_bit(h: &mut EmSlotHdrC, day: i32) -> Option<u32> {
    let d = day - sift_scope_day_of(sift_scope_month_start(h.k.month_id));
    if !(0..31).contains(&d) {
        h.set_day_unknown(true);
        return None;
    }
    let bit = 1u32 << (d as u32);
    h.day_mask |= bit;
    Some(bit)
}

/// # Safety
/// `h`, `dm`, `sh`, and `valid` must be valid.
pub unsafe extern "C" fn sift_em_dm_add_row(
    h: *mut EmSlotHdrC,
    dm: *mut u32,
    sh: *const SiftScopeShapeC,
    valid: *const bool,
    ts: i64,
) {
    // SAFETY: `h` and `sh` are valid.
    let (hr, shr) = unsafe { (&mut *h, &*sh) };
    if hr.k.month_id == SIFT_SCOPE_NO_MONTH || !sift_day_time_ok(ts) {
        hr.set_day_unknown(true);
        return;
    }
    let Some(dbit) = em_dm_day_bit(hr, sift_scope_day_of(ts)) else {
        return;
    };
    for m in 0..usize::from(shr.nmeas) {
        // SAFETY: `m < shr.nmeas`.
        if unsafe { *valid.add(m) } {
            // SAFETY: `m < shr.nmeas`.
            unsafe { *dm.add(m) |= dbit };
        }
    }
}

/// # Safety
/// `h`, `dm`, `sh`, and `src` must be valid.
pub unsafe extern "C" fn sift_em_dm_add_cube(
    h: *mut EmSlotHdrC,
    dm: *mut u32,
    sh: *const SiftScopeShapeC,
    src: *const SiftScopeCubeAccC,
) {
    // SAFETY: `h`, `sh`, `src` are valid.
    let (hr, shr, sr) = unsafe { (&mut *h, &*sh, &*src) };
    if hr.k.month_id == SIFT_SCOPE_NO_MONTH
        || !sr.has_time
        || !sift_day_time_ok(sr.time_min)
        || !sift_day_time_ok(sr.time_max)
    {
        hr.set_day_unknown(true);
        return;
    }
    let d0 = sift_scope_day_of(sr.time_min);
    let d1 = sift_scope_day_of(sr.time_max);
    if d0 != d1 {
        hr.set_day_unknown(true);
        return;
    }
    let Some(dbit) = em_dm_day_bit(hr, d0) else {
        return;
    };
    for m in 0..usize::from(shr.nmeas) {
        // SAFETY: `m < shr.nmeas`.
        if sr.row_count > unsafe { (*sr.leaf.add(m)).nnull } {
            // SAFETY: `m < shr.nmeas`.
            unsafe { *dm.add(m) |= dbit };
        }
    }
}

/// # Safety
/// `dh`, `ddm`, `sh`, and `sdm` must be valid.
pub unsafe extern "C" fn sift_em_dm_merge_slot(
    dh: *mut EmSlotHdrC,
    ddm: *mut u32,
    sh: *const EmSlotHdrC,
    sdm: *const u32,
    nmeas: u32,
) {
    // SAFETY: `dh` and `sh` are valid.
    let (dhr, shr) = unsafe { (&mut *dh, &*sh) };
    dhr.day_mask |= shr.day_mask;
    if shr.day_unknown() {
        dhr.set_day_unknown(true);
    }
    for m in 0..(nmeas as usize) {
        // SAFETY: `m < nmeas`.
        unsafe { *ddm.add(m) |= *sdm.add(m) };
    }
}

/// # Safety
/// `h`, `dm`, and `out` must be valid.
pub unsafe extern "C" fn sift_em_dm_from_slot(
    h: *const EmSlotHdrC,
    dm: *const u32,
    nmeas: u32,
    out: *mut SiftEmDayMasksC,
) {
    // SAFETY: zeroes `*out`.
    unsafe { ptr::write_bytes(out, 0, 1) };
    // SAFETY: `h` and `out` are valid.
    let (hr, or) = unsafe { (&*h, &mut *out) };
    if hr.day_unknown() || hr.day_mask == 0 || hr.k.month_id == SIFT_SCOPE_NO_MONTH {
        return;
    }
    or.valid = true;
    or.day_mask = hr.day_mask;
    or.skip_mask = hr.skip_mask;
    let lim = nmeas.min(SIFT_SCOPE_MEAS_CAP) as usize;
    if lim > 0 {
        // SAFETY: copies `lim` u32 masks.
        unsafe { ptr::copy_nonoverlapping(dm, or.meas_day_mask.as_mut_ptr(), lim) };
    }
}

/// FFI entrypoint for `sift_scope_entity_month_day_presence`.
///
/// # Safety
/// All output pointers and `m` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_entity_month_day_presence(
    m: *const c_void,
    entity_id: i64,
    day_lo: i32,
    day_hi: i32,
    include_live: bool,
    include_excl: bool,
    meas_mask: SiftMeasMaskC,
    grp_masks: *const SiftMeasMaskC,
    ngrps: i32,
    any_row_out: *mut bool,
    present_mask_out: *mut SiftMeasMaskC,
    skip_mask_out: *mut SiftMeasMaskC,
    unknown_out: *mut bool,
    ret_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: output pointers are valid.
    unsafe {
        *any_row_out = false;
        *present_mask_out = SiftMeasMaskC::default();
        *skip_mask_out = SiftMeasMaskC::default();
        *unknown_out = false;
        *ret_out = false;
    }
    // SAFETY: gets `&m->entity_month`.
    let em_sec = unsafe { sift_f2a_meta_em_sec(m) };
    let mut hdr = SiftScopeEntityMonthHeaderC::default();
    let mut opened = false;
    // SAFETY: opens entity_month header via `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2a_em_open_sec_hdr(em_sec, &mut hdr, &mut opened, err) };
    if !st.is_ok() || !opened {
        return st;
    }
    let mo_lo = scope_month_of(sift_scope_day_start(day_lo));
    let mo_hi = scope_month_of(sift_scope_day_start(day_hi));
    let mut at = 0u32;
    // SAFETY: binary searches entity_id via `SIFT_HOST_TRY`.
    crate::try_status!(unsafe { sift_f2a_em_find_entity(em_sec, &hdr, entity_id, &mut at, err) });
    let mut present = SiftMeasMaskC::default();
    let mut skip = SiftMeasMaskC::default();
    let mut any_row = false;
    let ent_sz = size_of::<SiftScopeEntityMonthEntryC>() as u64;
    while at < hdr.nentries {
        // SAFETY: reads `SiftScopeEntityMonthEntryC` from section.
        let e: SiftScopeEntityMonthEntryC = match unsafe {
            crate::f2a_cube_ffi::read_pod(em_sec, hdr.entries_off + u64::from(at) * ent_sz, err)
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if e.entity_id != entity_id {
            break;
        }
        if (e.is_excl == 0 && !include_live) || (e.is_excl != 0 && !include_excl) {
            at += 1;
            continue;
        }
        if e.month_id < mo_lo || e.month_id > mo_hi {
            at += 1;
            continue;
        }
        let mo_d0 = sift_scope_day_of(sift_scope_month_start(e.month_id));
        let mo_d1 = sift_scope_day_of(sift_scope_month_end(e.month_id) - 1);
        let w0 = day_lo.max(mo_d0);
        let w1 = day_hi.min(mo_d1);
        if w0 > w1 {
            at += 1;
            continue;
        }
        let want_bits = (2u32 << ((w1 - mo_d0) as u32)).wrapping_sub(1u32 << ((w0 - mo_d0) as u32));
        if e.day_mask_len > 0 {
            let mut dmbuf = [0u8; SIFT_EM_DM_WIRE_BYTES];
            let mut dm_bytes = 0u32;
            let dm_off = hdr.cubes_off + e.cube_off + u64::from(e.cube_len);
            // SAFETY: checks wire length via `SIFT_HOST_TRY`.
            let fit = match unsafe {
                em_dm_wire_len_inner(em_sec, dm_off, e.day_mask_len, &mut dm_bytes, err)
            } {
                Ok(v) => v,
                Err(st) => return st,
            };
            if !fit || (dm_bytes as usize) > dmbuf.len() {
                // SAFETY: `unknown_out` is valid.
                unsafe { *unknown_out = true };
                return SiftStatus::Ok;
            }
            // SAFETY: reads day mask bytes via `SIFT_HOST_TRY`.
            crate::try_status!(unsafe {
                sift_f2a_bytes_read(
                    em_sec,
                    dm_off,
                    u64::from(dm_bytes),
                    dmbuf.as_mut_ptr().cast::<c_void>(),
                    err,
                )
            });
            let mut dm = core::mem::MaybeUninit::<SiftEmDayMasksC>::zeroed();
            // SAFETY: decodes day mask buffer.
            if !unsafe {
                sift_em_dm_decode(
                    dmbuf.as_ptr().cast::<c_char>(),
                    dm_bytes,
                    e.day_mask_len == SIFT_EM_DM_WIDE_LEN,
                    dm.as_mut_ptr(),
                )
            } {
                // SAFETY: `unknown_out` is valid.
                unsafe { *unknown_out = true };
                return SiftStatus::Ok;
            }
            // SAFETY: `dm` initialized by `sift_em_dm_decode`.
            let dm = unsafe { dm.assume_init() };
            if (dm.day_mask & want_bits) != 0 {
                let mut rem = mm_andnot(meas_mask, present);
                any_row = true;
                skip = mm_or(skip, mm_and(dm.skip_mask, meas_mask));
                while let Some(att) = mm_next(&mut rem) {
                    if (dm.meas_day_mask[att as usize] & want_bits) != 0 {
                        mm_set(&mut present, att);
                    }
                }
            }
        } else if w0 == mo_d0 && w1 == mo_d1 {
            // SAFETY: reads whole-month cube presence via `SIFT_HOST_TRY`.
            crate::try_status!(unsafe {
                sift_f2a_em_read_cube_presence(
                    m,
                    &hdr,
                    &e,
                    meas_mask,
                    true,
                    &mut any_row,
                    &mut present,
                    &mut skip,
                    err,
                )
            });
        } else {
            // SAFETY: `unknown_out` is valid.
            unsafe { *unknown_out = true };
            return SiftStatus::Ok;
        }
        if mm_any(mm_and(skip, meas_mask)) {
            break;
        }
        if any_row {
            // SAFETY: checks completion predicate.
            let done = !mm_any(meas_mask)
                || unsafe { sift_f2a_em_presence_done(present, meas_mask, grp_masks, ngrps) };
            if done {
                break;
            }
        }
        at += 1;
    }
    // SAFETY: writes outputs.
    unsafe {
        *any_row_out = any_row;
        *present_mask_out = present;
        *skip_mask_out = skip;
        *ret_out = any_row;
    }
    SiftStatus::Ok
}
