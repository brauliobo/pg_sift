//! Format 1 global-order chunk & compact decoding (`gorder/read.c`).

use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::align::align8_u64;
use sift_codec::CcChunk;

use crate::am_table_ffi::f1_gorder_read::{
    SIFT_CGORD_GAPS, SiftCGOrdSeekC, sift_cgord_seek_decode, sift_cgord_seek_open,
};
use crate::am_table_ffi::f1_gorder_seek::{SIFT_CGORD_SEEK, SIFT_CGORD_SUB};
use crate::am_table_ffi::f1_gquant::sift_gq_decode;
use crate::c_host::CAbiHost;

/// Decodes the first `w` keys of a global-order chunk (`sift_cgord_decode_keys`).
///
/// # Safety
/// `kb` (`klen` bytes) and `key` (`SIFT_CGORD_CAP` slots) must be valid.
pub unsafe extern "C" fn sift_cgord_decode_keys(
    _mcxt: *mut HostMemCtx,
    kb: *const u8,
    klen: u32,
    m: u32,
    w: u32,
    key: *mut i64,
) {
    if kb.is_null() || key.is_null() || m == 0 {
        return;
    }
    // SAFETY: caller guarantees `kb` has `klen` readable bytes.
    let blob = unsafe { core::slice::from_raw_parts(kb, klen as usize) };
    let Ok(chunk) = CcChunk::open_rows(blob, false, m, &CAbiHost) else {
        return;
    };
    let take = w.min(m) as usize;
    let mut tmp = vec![0i64; m as usize];
    if chunk.decode_head(take as u32, &mut tmp).is_ok() {
        // SAFETY: `key` has room for at least `take` elements.
        unsafe { ptr::copy_nonoverlapping(tmp.as_ptr(), key, take) };
    }
}

fn decode_cc_run(chunk: &CcChunk<'_>, start: u32, cnt: u32, dst: &mut [i64]) -> bool {
    let idx: Vec<u32> = (start..start + cnt).collect();
    chunk.decode_sel(&idx, dst).is_ok()
}

/// # Safety
/// `ab`, `key`, `a0`, `addr` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_cgord_decode_addrs(
    _mcxt: *mut HostMemCtx,
    ab: *const u8,
    alen: u32,
    pad: u32,
    m: u32,
    key: *const i64,
    a0: *mut u32,
    a1: u32,
    addr: *mut u64,
) -> bool {
    if a0.is_null() {
        return false;
    }
    // SAFETY: `a0` is valid writable.
    let mut s = unsafe { *a0 };
    if a1 > m || s >= a1 {
        return s >= a1;
    }
    if ab.is_null() || addr.is_null() {
        return false;
    }
    let ob = if pad != 0 { (pad >> 8) & 0xF } else { 9 };
    let mask = (1u64 << ob) - 1;
    // SAFETY: `ab` has `alen` readable bytes.
    let ablob = unsafe { core::slice::from_raw_parts(ab, alen as usize) };

    if (pad & SIFT_CGORD_GAPS) != 0 {
        if key.is_null() || ablob.len() < 8 {
            return false;
        }
        let flen = u32::from_le_bytes([ablob[0], ablob[1], ablob[2], ablob[3]]);
        let nf = u32::from_le_bytes([ablob[4], ablob[5], ablob[6], ablob[7]]);
        let g_off = 8 + (align8_u64(u64::from(flen)) as usize);
        if nf == 0 || nf >= m || g_off > ablob.len() {
            return false;
        }
        // SAFETY: `key` has at least `a1` readable entries.
        let ks = unsafe { core::slice::from_raw_parts(key, a1 as usize) };
        while s > 0 && ks[s as usize] == ks[s as usize - 1] {
            s -= 1;
        }
        let mut before = if s > 0 { 1u32 } else { 0u32 };
        for i in 1..(s as usize) {
            if ks[i] != ks[i - 1] {
                before += 1;
            }
        }
        let mut f = 0u32;
        for i in (s as usize)..(a1 as usize) {
            if i == 0 || ks[i] != ks[i - 1] {
                f += 1;
            }
        }
        if before + f > nf || (s - before) + (a1 - s - f) > m - nf {
            return false;
        }
        let Ok(fc) = CcChunk::open_rows(&ablob[8..8 + flen as usize], false, nf, &CAbiHost) else {
            return false;
        };
        let Ok(gc) = CcChunk::open_rows(&ablob[g_off..], false, m - nf, &CAbiHost) else {
            return false;
        };
        let mut fv = vec![0i64; f as usize];
        let ng = (a1 - s - f) as usize;
        let mut gv = vec![0i64; ng];
        if !decode_cc_run(&fc, before, f, &mut fv) {
            return false;
        }
        if ng > 0 && !decode_cc_run(&gc, s - before, ng as u32, &mut gv) {
            return false;
        }
        let mut fi = 0usize;
        let mut gi = 0usize;
        let mut prev = 0u64;
        for i in (s as usize)..(a1 as usize) {
            if i == 0 || ks[i] != ks[i - 1] {
                prev = fv[fi] as u64;
                fi += 1;
            } else {
                prev = prev.wrapping_add(gv[gi] as u64).wrapping_add(1);
                gi += 1;
            }
            // SAFETY: `i < a1 <= m` within `addr`.
            unsafe { *addr.add(i) = ((prev >> ob) << 16) | (prev & mask) };
        }
        // SAFETY: `a0` is writable.
        unsafe { *a0 = s };
        return true;
    }

    let Ok(ac) = CcChunk::open_rows(ablob, false, m, &CAbiHost) else {
        return false;
    };
    let cnt = (a1 - s) as usize;
    let mut vals = vec![0i64; cnt];
    if !decode_cc_run(&ac, s, cnt as u32, &mut vals) {
        return false;
    }
    for (idx, &v) in vals.iter().enumerate() {
        let u = v as u64;
        // SAFETY: `s + idx < a1 <= m` within `addr`.
        unsafe { *addr.add(s as usize + idx) = ((u >> ob) << 16) | (u & mask) };
    }
    true
}

/// # Safety
/// `kb`, `ab`, `key`, `addr` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_cgord_decode(
    mcxt: *mut HostMemCtx,
    kb: *const u8,
    klen: u32,
    ab: *const u8,
    alen: u32,
    pad: u32,
    m: u32,
    first: i64,
    w: u32,
    key: *mut i64,
    addr: *mut u64,
) -> bool {
    let take = w.min(m);
    if (pad & SIFT_CGORD_SEEK) != 0 {
        let mut s = core::mem::MaybeUninit::<SiftCGOrdSeekC>::zeroed();
        // SAFETY: initializes `s`.
        if !unsafe { sift_cgord_seek_open(s.as_mut_ptr(), kb, klen, ab, alen, pad, m, first) } {
            return false;
        }
        // SAFETY: `s` initialized above.
        let sr = unsafe { s.assume_init() };
        let mut b = 0u32;
        while b * (SIFT_CGORD_SUB as u32) < take {
            // SAFETY: `key` and `addr` have `SIFT_CGORD_CAP` slots.
            if !unsafe { sift_cgord_seek_decode(&sr, b, key, addr) } {
                return false;
            }
            b += 1;
        }
        return true;
    }
    let mut a0 = 0u32;
    // SAFETY: caller upholds preconditions.
    unsafe {
        sift_cgord_decode_keys(mcxt, kb, klen, m, take, key);
        sift_cgord_decode_addrs(mcxt, ab, alen, pad, m, key, &mut a0, take, addr)
    }
}

/// # Safety
/// `kb`, `ab`, `kmin` (optional), `sh`, `addr` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_cgord_decode_compact(
    _mcxt: *mut HostMemCtx,
    kb: *const u8,
    klen: u32,
    ab: *const u8,
    alen: u32,
    pad: u32,
    m: u32,
    first: i64,
    w: u32,
    kmin: *mut i64,
    sh: *mut u32,
    addr: *mut u64,
) -> bool {
    if !kmin.is_null() {
        // SAFETY: `kb`, `kmin`, `sh` valid per caller contract.
        if !unsafe { sift_gq_decode(kb, klen, m, first, kmin, sh) } {
            return false;
        }
    }
    let take = w.min(m) as usize;
    if ab.is_null() || addr.is_null() {
        return false;
    }
    // SAFETY: `ab` has `alen` readable bytes.
    let ablob = unsafe { core::slice::from_raw_parts(ab, alen as usize) };
    let Ok(chunk) = CcChunk::open_rows(ablob, false, m, &CAbiHost) else {
        return false;
    };
    let mut tmp = vec![0i64; m as usize];
    if chunk.decode_head(take as u32, &mut tmp).is_err() {
        return false;
    }
    let ob = (pad >> 8) & 0xF;
    let mask = (1u64 << ob) - 1;
    for (i, &v) in tmp[..take].iter().enumerate() {
        let u = v as u64;
        // SAFETY: `addr` has `SIFT_CGORD_CAP` slots.
        unsafe { *addr.add(i) = ((u >> ob) << 16) | (u & mask) };
    }
    true
}

/// # Safety
/// `kmin`, `key`, `exact`, and `anch` must be valid.
pub unsafe extern "C" fn sift_cgord_group_bounds(
    kmin: *mut i64,
    key: *mut i64,
    exact: *mut u64,
    m: u32,
    first: i64,
    anch: *const u8,
    n: u32,
) -> bool {
    if kmin.is_null() || key.is_null() || exact.is_null() || (n > 0 && anch.is_null()) {
        return false;
    }
    let pk_off = align8_u64(u64::from(n) * 2) as usize;
    // SAFETY: `kmin` has `m` writable entries.
    let km = unsafe { core::slice::from_raw_parts_mut(kmin, m as usize) };
    let mut i = 1usize;
    let mut base = first;
    let mut qa = km[0];
    for next in 0..=(n as usize) {
        let p = if next < (n as usize) {
            // SAFETY: `anch` holds `n` u16 positions followed by `n` i64 keys.
            let pb = unsafe { core::slice::from_raw_parts(anch.add(next * 2), 2) };
            usize::from(u16::from_le_bytes([pb[0], pb[1]]))
        } else {
            m as usize
        };
        if p < i || p > (m as usize) || (next < (n as usize) && p == (m as usize)) {
            return false;
        }
        let shift = (base as u64).wrapping_sub(qa as u64);
        for slot in &mut km[i..p] {
            *slot = (*slot as u64).wrapping_add(shift) as i64;
        }
        if next == (n as usize) {
            break;
        }
        // SAFETY: `anch + pk_off + next * 8` holds an i64 anchor key.
        let kb = unsafe { core::slice::from_raw_parts(anch.add(pk_off + next * 8), 8) };
        base = i64::from_le_bytes([kb[0], kb[1], kb[2], kb[3], kb[4], kb[5], kb[6], kb[7]]);
        qa = km[p];
        // SAFETY: `p < m` within `key` and `exact`.
        unsafe {
            *key.add(p) = base;
            *exact.add(p / 64) |= 1u64 << (p % 64);
        }
        km[p] = base;
        i = p + 1;
    }
    true
}
