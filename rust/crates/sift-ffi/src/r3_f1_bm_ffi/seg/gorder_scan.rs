//! Format 1 segment global-order seeks, counts, TID extraction, and `before` bounds
//! (`src/col/f1/seg/gorder.c` part 2).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::f1_gorder_dec::sift_cgord_decode_keys;
use crate::am_table_ffi::f1_gquant::sift_gq_kmax;
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_current;
use crate::r3_f1_bm_ffi::align8;
use crate::r3_f1_bm_ffi::seg::gorder_core::{
    GOrdProbeGuard, compact_load, compact_probe, cseg_gorder_range_impl, gord_decoded,
    gord_fill_impl, gord_leaf, seg_gord_probe_ok_impl,
};
use crate::r3_f1_bm_ffi::seg::gorder_ffi::{
    sift_rs_cseg_gorder_strrank, sift_rs_seg_gord_plain_addrs, sift_rs_seg_gord_seek_before,
    sift_rs_seg_gord_seek_seek,
};
use crate::r3_f1_bm_ffi::seg::gorder_sub::{seg_gord_dir_read_impl, seg_gord_dirent_impl};
use crate::r3_f1_bm_ffi::seg::seg_core::seg_read_impl;
use crate::r3_f1_bm_ffi::seg::{
    GOrdLeafC, SIFT_CGORD_COMPACT, SIFT_CGORD_DIRENT, SIFT_CGORD_POS, SIFT_CGORD_SEEK,
    SIFT_COL_PAD, SiftCGOrdBufC, SiftColSegmentC, cgord_chunk_rows, seg_corrupt,
};

unsafe extern "C" {
    fn sift_r3_call_tid_cb(
        fn_ptr: *const c_void,
        arg: *mut c_void,
        tid: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
unsafe fn seg_gord_dir_first(g: &GOrdLeafC, c: u32) -> i64 {
    // SAFETY: `g.ents` has `chunks` 24-byte `SiftCGOrdDir` entries with `first: i64` at offset 0.
    unsafe { ptr::read_unaligned(g.ents.add((c as usize) * SIFT_CGORD_DIRENT).cast::<i64>()) }
}

unsafe fn gord_chunk_memo(
    seg: *mut SiftColSegmentC,
    col: c_int,
    c: u32,
    memo: &mut SiftCGOrdBufC,
) -> Result<u32, SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
    let g = unsafe { gord_leaf(seg, col)? };
    // SAFETY: `g` is valid and non-null per caller contract.
    let at = c * unsafe { (*g).hdr.crows };
    if memo.at != at || (!memo.compact && (memo.afrom != 0 || memo.an < memo.rows)) {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_fill_impl`.
        unsafe { gord_fill_impl(seg, col, at, u32::MAX, false, memo)? };
    }
    Ok(memo.cm)
}

unsafe fn gord_keys(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    memo: &mut SiftCGOrdBufC,
) -> Result<u32, SiftError> {
    // SAFETY: `g` is valid and properly aligned per caller contract.
    let gr = unsafe { &*g };
    let at = c * gr.hdr.crows;
    let m = cgord_chunk_rows(&gr.hdr, c);
    if memo.at != at || memo.compact || memo.kfrom != 0 || memo.kn < m {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_dirent_impl`.
        let d = unsafe { seg_gord_dirent_impl(seg, g, col, c)? };
        let klen8 = align8(d.klen as usize);
        let mut raw = vec![0u8; klen8 + SIFT_COL_PAD];
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_read_impl`.
        unsafe { seg_read_impl(seg, gr.at + u64::from(d.off), klen8, raw.as_mut_ptr())? };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_decode_keys`.
        unsafe {
            sift_cgord_decode_keys(
                (*seg).mcxt,
                raw.as_ptr(),
                d.klen,
                m,
                m,
                memo.key.as_mut_ptr(),
            );
        }
        gord_decoded(m);
        memo.at = at;
        memo.rows = m;
        memo.cm = m;
        memo.afrom = 0;
        memo.an = 0;
        memo.compact = false;
        memo.kfrom = 0;
        memo.kn = m;
    }
    Ok(memo.cm)
}

fn compact_bounds(buf: &SiftCGOrdBufC, from: u32, to: u32, key: i64, after: bool) -> (u32, u32) {
    let mut lo = from;
    let mut hi = to;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let kmax = if mid == 0 {
            buf.kmin[0]
        } else {
            sift_gq_kmax(buf.kmin[mid as usize], buf.sh)
        };
        if if after { kmax <= key } else { kmax < key } {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let i0 = lo;
    hi = to;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let kmin = buf.kmin[mid as usize];
        if if after { kmin <= key } else { kmin < key } {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    (i0, lo)
}

#[allow(clippy::too_many_arguments)]
unsafe fn compact_seek(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    from: u32,
    to: u32,
    key: i64,
    after: bool,
    memo: &mut SiftCGOrdBufC,
) -> Result<u32, SiftError> {
    // SAFETY: `g` is valid and properly aligned per caller contract.
    let gr = unsafe { &*g };
    let at = c * gr.hdr.crows;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_dirent_impl`.
    let d = unsafe { seg_gord_dirent_impl(seg, g, col, c)? };
    if memo.at != at || !memo.compact || !memo.kmin_ok {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `compact_load`.
        unsafe { compact_load(seg, gr, col, c, &d, true, memo)? };
    }
    let (mut lo, mut hi) = compact_bounds(memo, from - at, to - at, key, after);
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `open`.
    let pr = unsafe { GOrdProbeGuard::open(seg, g, col)? };
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mut j = mid;
        let mut k = 0i64;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `compact_probe`.
        while j < hi && !unsafe { compact_probe(&pr, memo, j, &mut k)? } {
            j += 1;
        }
        if j < hi && if after { k <= key } else { k < key } {
            lo = j + 1;
        } else {
            hi = mid;
        }
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `close`.
    unsafe { pr.close()? };
    Ok((at + lo).max(from).min(to))
}

pub(crate) unsafe fn seg_gord_seek_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    vs: u32,
    ve: u32,
    key: i64,
    after: bool,
    memo: &mut SiftCGOrdBufC,
) -> Result<u32, SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
    let g = unsafe { gord_leaf(seg, col)? };
    if g.is_null() {
        return Err(seg_corrupt(format!(
            "The global order of leaf {col} is not there."
        )));
    }
    if vs >= ve {
        return Ok(ve);
    }
    // SAFETY: `g` is valid and non-null per caller contract.
    let crows = unsafe { (*g).hdr.crows };
    let c0 = vs / crows;
    let mut lo = c0 + 1;
    let mut hi = (ve - 1) / crows + 1;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_dir_read_impl`.
    unsafe { seg_gord_dir_read_impl(seg, g, col)? };
    // SAFETY: `g` is valid and properly aligned per caller contract.
    let gr = unsafe { &*g };
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_dir_first`.
        let f = unsafe { seg_gord_dir_first(gr, mid) };
        if if after { f <= key } else { f < key } {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo -= 1;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_dirent_impl`.
    let d = unsafe { seg_gord_dirent_impl(seg, g, col, lo)? };
    let from = vs.max(lo * crows);
    let to_lim = ve.min((lo + 1) * crows);
    if (d.pad & SIFT_CGORD_COMPACT) != 0 {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `compact_seek`.
        return unsafe { compact_seek(seg, g, col, lo, from, to_lim, key, after, memo) };
    }
    if (d.pad & (SIFT_CGORD_SEEK | SIFT_CGORD_POS)) != 0 {
        let mut out_pos = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_seg_gord_seek_seek`.
            unsafe {
                sift_rs_seg_gord_seek_seek(
                    seg,
                    g,
                    col,
                    lo,
                    &d,
                    from,
                    to_lim,
                    key,
                    after,
                    memo,
                    &mut out_pos,
                    eb,
                )
            }
        })?;
        return Ok(out_pos);
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_keys`.
    let m = unsafe { gord_keys(seg, g, col, lo, memo)? };
    let to = ve.min(lo * crows + m);
    for i in from..to {
        let k = memo.key[(i - lo * crows) as usize];
        if if after { k > key } else { k >= key } {
            return Ok(i);
        }
    }
    Ok(to)
}

#[allow(clippy::too_many_arguments)]
unsafe fn gorder_span(
    seg: *mut SiftColSegmentC,
    col: c_int,
    is_str: bool,
    group: bool,
    lo: i64,
    hi: i64,
    a: &mut u32,
    b: &mut u32,
    memo: &mut SiftCGOrdBufC,
) -> Result<bool, SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
    let g = unsafe { gord_leaf(seg, col)? };
    if group {
        // SAFETY: `g` is valid and non-null per caller contract.
        if g.is_null() || unsafe { (*g).hdr.gcol < 0 || is_str || (*g).hdr.vtotal != 0 } {
            return Ok(false);
        }
        let mut ns = 0u32;
        let mut ne = 0u32;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_gorder_range_impl`.
        unsafe { cseg_gorder_range_impl(seg, col, lo, a, b, &mut ns, &mut ne)? };
        return Ok(ns == ne);
    }
    if g.is_null()
        // SAFETY: `g` is valid and non-null per caller contract.
        || unsafe {
            (*g).hdr.gcol >= 0 || ((*g).hdr.strbytes != 0) != is_str || (*g).hdr.vtotal != 0
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_probe_ok_impl`.
        || !unsafe { seg_gord_probe_ok_impl(seg, g, col)? }
    {
        return Ok(false);
    }
    if lo > hi {
        *a = 0;
        *b = 0;
    } else {
        // SAFETY: `g` is valid and non-null per caller contract.
        let vals = unsafe { (*g).hdr.values };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_seek_impl`.
        *a = unsafe { seg_gord_seek_impl(seg, col, 0, vals, lo, false, memo)? };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_seek_impl`.
        *b = unsafe { seg_gord_seek_impl(seg, col, *a, vals, hi, true, memo)? };
    }
    Ok(true)
}

pub(crate) unsafe fn seg_gord_addrs_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    a: u32,
    b: u32,
    memo: &mut SiftCGOrdBufC,
    t: *mut u64,
    n: *mut u32,
) -> Result<(), SiftError> {
    if a >= b {
        return Ok(());
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
    let g = unsafe { gord_leaf(seg, col)? };
    // SAFETY: `g` is valid and non-null per caller contract.
    let crows = unsafe { (*g).hdr.crows };
    for c in (a / crows)..=((b - 1) / crows) {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_dirent_impl`.
        let d = unsafe { seg_gord_dirent_impl(seg, g, col, c)? };
        let from = a.max(c * crows);
        let to = b.min((c + 1) * crows);
        let mut plain_ok = false;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_seg_gord_plain_addrs`.
            unsafe {
                sift_rs_seg_gord_plain_addrs(
                    seg,
                    g,
                    col,
                    c,
                    &d,
                    memo,
                    from - c * crows,
                    to - c * crows,
                    &mut plain_ok,
                    eb,
                )
            }
        })?;
        if !plain_ok {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_chunk_memo`.
            let _ = unsafe { gord_chunk_memo(seg, col, c, memo)? };
        }
        for i in from..to {
            // SAFETY: `n` is valid and within bounds per caller contract.
            unsafe {
                let idx = *n as usize;
                *t.add(idx) = memo.addr[(i - c * crows) as usize];
                *n += 1;
            }
        }
    }
    Ok(())
}

unsafe fn gord_chunk_keys(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    memo: &mut SiftCGOrdBufC,
) -> Result<(), SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_dirent_impl`.
    let d = unsafe { seg_gord_dirent_impl(seg, g, col, c)? };
    // SAFETY: `g` is valid and non-null per caller contract.
    let at = c * unsafe { (*g).hdr.crows };
    if (d.pad & SIFT_CGORD_COMPACT) != 0 {
        if memo.at != at || !memo.compact || !memo.kmin_ok {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `compact_load`.
            unsafe { compact_load(seg, &*g, col, c, &d, true, memo)? };
        }
    } else {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_keys`.
        let _ = unsafe { gord_keys(seg, g, col, c, memo)? };
    }
    Ok(())
}

/* ---------- FFI entrypoints ---------- */

/// FFI entrypoint for `seg_gord_seek`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_seg_gord_seek(
    seg: *mut SiftColSegmentC,
    col: c_int,
    vs: u32,
    ve: u32,
    key: i64,
    after: bool,
    memo: *mut SiftCGOrdBufC,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_seek_impl`.
        let p = unsafe { seg_gord_seek_impl(seg, col, vs, ve, key, after, &mut *memo)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_seek`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_gorder_seek(
    seg: *mut SiftColSegmentC,
    col: c_int,
    vs: u32,
    ve: u32,
    key: i64,
    after: bool,
    keep: *mut SiftCGOrdBufC,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let p = if !keep.is_null() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_seek_impl`.
            unsafe { seg_gord_seek_impl(seg, col, vs, ve, key, after, &mut *keep)? }
        } else {
            // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
            let mut memo: Box<SiftCGOrdBufC> = Box::new(unsafe { core::mem::zeroed() });
            memo.at = u32::MAX;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_seek_impl`.
            unsafe { seg_gord_seek_impl(seg, col, vs, ve, key, after, &mut memo)? }
        };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_strkeys`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_gorder_strkeys(
    seg: *mut SiftColSegmentC,
    col: c_int,
    collid: u32,
    lo: *const c_char,
    lolen: u32,
    lo_excl: bool,
    hi: *const c_char,
    hilen: u32,
    hi_excl: bool,
    klo: *mut i64,
    khi: *mut i64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
        let g = unsafe { gord_leaf(seg, col)? };
        // SAFETY: `g` is valid and non-null per caller contract.
        if g.is_null() || unsafe { (*g).hdr.strbytes == 0 || (*g).hdr.collid != collid } {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        let rlo = if lo.is_null() {
            0i64
        } else {
            let mut r = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_gorder_strrank`.
                unsafe { sift_rs_cseg_gorder_strrank(seg, col, lo, lolen, lo_excl, &mut r, eb) }
            })?;
            i64::from(r)
        };
        let rhi = if hi.is_null() {
            i64::MAX
        } else {
            let mut r = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_gorder_strrank`.
                unsafe { sift_rs_cseg_gorder_strrank(seg, col, hi, hilen, !hi_excl, &mut r, eb) }
            })?;
            i64::from(r) - 1
        };
        // SAFETY: `klo` is valid and within bounds per caller contract.
        unsafe {
            *klo = rlo;
            *khi = rhi;
            *out = true;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_count`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_gorder_count(
    seg: *mut SiftColSegmentC,
    col: c_int,
    is_str: bool,
    group: bool,
    lo: i64,
    hi: i64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut memo: Box<SiftCGOrdBufC> = Box::new(unsafe { core::mem::zeroed() });
        memo.at = u32::MAX;
        let mut a = 0u32;
        let mut b = 0u32;
        let ok =
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gorder_span`.
            unsafe { gorder_span(seg, col, is_str, group, lo, hi, &mut a, &mut b, &mut memo)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = if ok { b - a } else { u32::MAX } };
        Ok(())
    })
}

/// FFI entrypoint for `seg_gord_addrs`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_seg_gord_addrs(
    seg: *mut SiftColSegmentC,
    col: c_int,
    a: u32,
    b: u32,
    memo: *mut SiftCGOrdBufC,
    t: *mut u64,
    n: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_addrs_impl`.
        unsafe { seg_gord_addrs_impl(seg, col, a, b, &mut *memo, t, n) }
    })
}

/// FFI entrypoint for `sift_cseg_gorder_tids`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_gorder_tids(
    seg: *mut SiftColSegmentC,
    col: c_int,
    is_str: bool,
    lo: i64,
    hi: i64,
    limit: u32,
    tids: *mut *mut u64,
    ntids: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut memo: Box<SiftCGOrdBufC> = Box::new(unsafe { core::mem::zeroed() });
        memo.at = u32::MAX;
        let mut a = 0u32;
        let mut b = 0u32;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gorder_span`.
        if !unsafe { gorder_span(seg, col, is_str, false, lo, hi, &mut a, &mut b, &mut memo)? }
            || b - a > limit
        {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_current`.
        let cx = unsafe { sift_r3_mcxt_current() };
        let t: *mut u64 =
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_alloc`.
            unsafe { host_alloc(cx, ((b - a) as usize).max(1) * size_of::<u64>(), 8, false) }
                .cast();
        let mut n = 0u32;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_addrs_impl`.
        unsafe { seg_gord_addrs_impl(seg, col, a, b, &mut memo, t, &mut n)? };
        if n > 1 {
            // SAFETY: `t` is valid and writable for the slice length.
            unsafe { core::slice::from_raw_parts_mut(t, n as usize) }.sort_unstable();
        }
        // SAFETY: `tids` is valid and within bounds per caller contract.
        unsafe {
            *tids = t;
            *ntids = n;
            *out = true;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_tids_keys`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_gorder_tids_keys(
    seg: *mut SiftColSegmentC,
    col: c_int,
    keys: *const i64,
    nkeys: u32,
    limit: u32,
    tids: *mut *mut u64,
    ntids: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut memo: Box<SiftCGOrdBufC> = Box::new(unsafe { core::mem::zeroed() });
        memo.at = u32::MAX;
        let mut acc: Vec<u64> = Vec::with_capacity(limit.min(nkeys.max(16)) as usize);
        for k in 0..(nkeys as usize) {
            // SAFETY: `keys.add` is valid and within bounds per caller contract.
            let key = unsafe { *keys.add(k) };
            let mut a = 0u32;
            let mut b = 0u32;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gorder_span`.
            if !unsafe { gorder_span(seg, col, false, false, key, key, &mut a, &mut b, &mut memo)? }
                || b - a > limit - (acc.len() as u32)
            {
                // SAFETY: `out` is valid and within bounds per caller contract.
                unsafe { *out = false };
                return Ok(());
            }
            let start = acc.len();
            acc.resize(start + ((b - a) as usize), 0);
            let mut n = 0u32;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_addrs_impl`.
            unsafe {
                seg_gord_addrs_impl(seg, col, a, b, &mut memo, acc[start..].as_mut_ptr(), &mut n)?
            };
            acc.truncate(start + (n as usize));
        }
        if acc.len() > 1 {
            acc.sort_unstable();
        }
        // SAFETY: copies sorted TIDs into host allocation and writes output pointers.
        unsafe { super::points::copy_slice_to_host_out(&acc, 8, tids, ntids, out) };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_each`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_gorder_each(
    seg: *mut SiftColSegmentC,
    col: c_int,
    is_str: bool,
    group: bool,
    lo: i64,
    hi: i64,
    limit: u32,
    fn_ptr: *const c_void,
    arg: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut memo: Box<SiftCGOrdBufC> = Box::new(unsafe { core::mem::zeroed() });
        memo.at = u32::MAX;
        let mut a = 0u32;
        let mut b = 0u32;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gorder_span`.
        if !unsafe { gorder_span(seg, col, is_str, group, lo, hi, &mut a, &mut b, &mut memo)? }
            || b - a > limit
        {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        if a < b {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
            let crows = unsafe { (*gord_leaf(seg, col)?).hdr.crows };
            for c in (a / crows)..=((b - 1) / crows) {
                let from = a.max(c * crows);
                let to = b.min((c + 1) * crows);
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_chunk_memo`.
                let _ = unsafe { gord_chunk_memo(seg, col, c, &mut memo)? };
                for i in from..to {
                    let tid = memo.addr[(i - c * crows) as usize];
                    crate::guard::host_try(|eb| {
                        // SAFETY: calls PG callback under `SIFT_HOST_TRY`.
                        unsafe { sift_r3_call_tid_cb(fn_ptr, arg, tid, eb) }
                    })?;
                }
            }
        }
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = true };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_before`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_gorder_before(
    seg: *mut SiftColSegmentC,
    col: c_int,
    vs: u32,
    ve: u32,
    v: i64,
    desc: bool,
    clo: *mut u32,
    chi: *mut u32,
    memo: *mut SiftCGOrdBufC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
        let g = unsafe { gord_leaf(seg, col)? };
        if g.is_null()
            // SAFETY: `g` is valid and non-null per caller contract.
            || unsafe {
                (*g).hdr.gcol >= 0
                    || (*g).hdr.strbytes != 0
                    || (*g).hdr.vtotal != 0
                    || ve > (*g).hdr.values
            }
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_probe_ok_impl`.
            || !unsafe { seg_gord_probe_ok_impl(seg, g, col)? }
        {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: `clo` is valid and within bounds per caller contract.
        unsafe {
            *clo = 0;
            *chi = 0;
        }
        if vs >= ve {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = true };
            return Ok(());
        }
        // SAFETY: `g` is valid and properly aligned per caller contract.
        let gr = unsafe { &*g };
        let crows = gr.hdr.crows;
        let mut lo = vs / crows + 1;
        let mut hi = (ve - 1) / crows + 1;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_dir_read_impl`.
        unsafe { seg_gord_dir_read_impl(seg, g, col)? };
        let cs = if !desc {
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_dir_first`.
                if unsafe { seg_gord_dir_first(gr, mid) } < v {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            let cs = lo - 1;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_dirent_impl`.
            if unsafe { seg_gord_dirent_impl(seg, g, col, cs)? }.first >= v {
                // SAFETY: `out` is valid and within bounds per caller contract.
                unsafe { *out = true };
                return Ok(());
            }
            cs
        } else {
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_dir_first`.
                if unsafe { seg_gord_dir_first(gr, mid) } <= v {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            let cs = lo - 1;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_dirent_impl`.
            if unsafe { seg_gord_dirent_impl(seg, g, col, cs)? }.first > v {
                // SAFETY: `clo` is valid and within bounds per caller contract.
                unsafe {
                    *clo = ve - vs;
                    *chi = ve - vs;
                    *out = true;
                }
                return Ok(());
            }
            cs
        };
        let base = cs * crows;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_dirent_impl`.
        let d = unsafe { seg_gord_dirent_impl(seg, g, col, cs)? };
        // SAFETY: `memo` is valid and properly aligned per caller contract.
        let mr = unsafe { &mut *memo };
        let (pc, pp) = if (d.pad & SIFT_CGORD_SEEK) != 0 {
            let mv = cgord_chunk_rows(&gr.hdr, cs).min(gr.hdr.values - base);
            let mut sp = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_seg_gord_seek_before`.
                unsafe {
                    sift_rs_seg_gord_seek_before(seg, g, col, cs, mv, v, desc, mr, &mut sp, eb)
                }
            })?;
            let p = base + sp;
            (p, p)
        } else {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_chunk_keys`.
            unsafe { gord_chunk_keys(seg, g, col, cs, mr)? };
            let m = mr.rows.min(gr.hdr.values - base);
            if !mr.compact {
                let mut l = 0u32;
                let mut h = m;
                while l < h {
                    let mid = l + (h - l) / 2;
                    let km = mr.key[mid as usize];
                    if if desc { km <= v } else { km < v } {
                        l = mid + 1;
                    } else {
                        h = mid;
                    }
                }
                (base + l, base + l)
            } else if !desc {
                let (i0, i1) = compact_bounds(mr, 0, m, v, false);
                (base + i0, base + i1)
            } else {
                let (i0, i1) = compact_bounds(mr, 0, m, v, true);
                (base + i1, base + i0)
            }
        };
        // SAFETY: `clo` is valid and within bounds per caller contract.
        unsafe {
            if !desc {
                *clo = pc.max(vs).min(ve) - vs;
                *chi = pp.max(vs).min(ve) - vs;
            } else {
                *clo = ve - pc.max(vs).min(ve);
                *chi = ve - pp.max(vs).min(ve);
            }
            *out = true;
        }
        Ok(())
    })
}
