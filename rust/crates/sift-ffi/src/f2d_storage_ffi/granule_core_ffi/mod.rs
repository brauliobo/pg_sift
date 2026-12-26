//! Live C-ABI cutover for `src/col/granule/granule.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::page::crc32c;

use crate::f2d_storage_ffi::abi::{CColIn, CGranuleDesc, SIFT_GRANULE_ROWS};
use crate::f2d_storage_ffi::granule_abi::{
    CChunk, CChunkRef, CExcHeader, CExcReader, CGranuleHeader, CGranuleView, CStrCell,
    CVariantExcEntry, SIFT_CENC_ALL_NULL, SIFT_CENC_DICT_CODE, SIFT_CENC_STR_FSST,
    SIFT_CHUNK_COMPRESSED, SIFT_CHUNK_ELEMS, SIFT_CHUNK_HAS_KINDS, SIFT_CHUNK_HAS_OVERFLOW,
    SIFT_CHUNK_OWN_RAW, SIFT_COL_TID_IDX, SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_STR,
    SIFT_DICT_KIND_ZSTD, SIFT_ENC_MASK, SIFT_ENC_PART_DICT, SIFT_EXC_KINDS_PACKED, SIFT_EXC_MASKED,
    SIFT_GRANULE_MAGIC, cc_cap32, chunk_row_valid, exc_block_len, exc_entries, sift_chunk_close,
    sift_chunk_rank, sift_chunk_rank_advance, sift_chunk_release_strs, sift_chunk_validity_len,
    sift_f2d_gran_chunk_f8_sel_try, sift_f2d_gran_chunk_f8_try, sift_f2d_gran_chunk_ints_sel_try,
    sift_f2d_gran_chunk_ints_try, sift_f2d_gran_chunk_open_try, sift_f2d_gran_chunk_strs_try,
    sift_f2d_gran_chunk_tids_head_try, sift_f2d_gran_part_dict_load_fn,
    sift_f2d_gran_part_dicts_of, sift_f2d_gran_xid_to_fxid, sift_f2d_scope_alloc,
};
use crate::f2d_storage_ffi::granule_codes_ffi::{sift_granule_part_dict, sift_rs_cc_blob_u32};
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf, oom_err};
use crate::ffi_guard;

pub type CGranuleWideVisitFn = unsafe extern "C" fn(
    v: *const CGranuleView,
    col: c_int,
    row: u16,
    pay: *const c_char,
    len: u32,
    arg: *mut c_void,
) -> bool;

#[inline]
unsafe fn chunks_ptr(hdr: *const CGranuleHeader) -> *const CChunkRef {
    // SAFETY: `chunks[]` starts at offset 16 immediately after `CGranuleHeader`.
    unsafe { hdr.cast::<u8>().add(16).cast::<CChunkRef>() }
}

#[inline]
unsafe fn check_col(v: &CGranuleView, col: c_int) -> Result<(), sift_host::SiftError> {
    // SAFETY: `v.hdr` is valid.
    let nchunks = c_int::from(unsafe { (*v.hdr).nchunks });
    if col < 0 || col + 1 >= nchunks {
        return Err(corrupt_err(format!(
            "sift: column {col} is past the {} columns of the granule",
            nchunks - 1
        )));
    }
    Ok(())
}

#[inline]
unsafe fn exc_mask_of(h: *const CExcHeader) -> *const u64 {
    // SAFETY: `h` is readable.
    if (unsafe { (*h).flags } & SIFT_EXC_MASKED) != 0 {
        // SAFETY: 1024-byte bitmask follows 8-byte `SiftExcHeader`.
        unsafe { h.cast::<u8>().add(8).cast::<u64>() }
    } else {
        ptr::null()
    }
}

#[inline]
unsafe fn exc_row_maybe(mask: *const u64, row: u32) -> bool {
    if mask.is_null() {
        return true;
    }
    if (row as usize) >= SIFT_GRANULE_ROWS {
        return false;
    }
    // SAFETY: `mask` holds 128 u64s covering `SIFT_GRANULE_ROWS`.
    ((unsafe { *mask.add((row >> 6) as usize) } >> (row & 63)) & 1) != 0
}

unsafe fn exc_seek(er: &mut CExcReader, row: u32) -> *const CVariantExcEntry {
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    if er.entries.is_null() || er.n_entries == 0 || !unsafe { exc_row_maybe(er.mask, row) } {
        return ptr::null();
    }
    let n = er.n_entries as usize;
    // SAFETY: `er.entries` holds `n` entries sorted by `row_idx`.
    let e = unsafe { slice::from_raw_parts(er.entries, n) };
    let mut lo = 0usize;
    let mut hi = n;
    let cur = er.cursor as usize;
    if cur < n && u32::from(e[cur].row_idx) < row {
        let mut step = 1usize;
        lo = cur + 1;
        while lo + step - 1 < n && u32::from(e[lo + step - 1].row_idx) < row {
            lo += step;
            step <<= 1;
        }
        hi = n.min(lo + step);
    } else if cur < n {
        hi = cur + 1;
    }
    let pos = lo + e[lo..hi].partition_point(|x| u32::from(x.row_idx) < row);
    er.cursor = pos as u32;
    if pos >= n || u32::from(e[pos].row_idx) != row {
        return ptr::null();
    }
    er.cursor = (pos + 1) as u32;
    // SAFETY: `pos < n`.
    unsafe { er.entries.add(pos) }
}

/// # Safety
/// `er` is a valid `SiftExcReader*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_exc_reader_tag(er: *mut CExcReader, row: u32) -> u8 {
    if er.is_null() {
        return 0;
    }
    // SAFETY: `er` is valid.
    let e = unsafe { exc_seek(&mut *er, row) };
    if e.is_null() {
        0
    } else {
        // SAFETY: `e` points into `er.entries`.
        unsafe { (*e).reserved }
    }
}

/// # Safety
/// `er` is a valid `SiftExcReader*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_exc_reader_close(er: *mut CExcReader) {
    if er.is_null() {
        return;
    }
    // SAFETY: `er` is valid.
    let err = unsafe { &mut *er };
    if err.open {
        // SAFETY: closes chunk owned by `er`.
        unsafe { sift_chunk_close(&mut err.chunk) };
    }
    // SAFETY: zeroes `er`.
    unsafe { ptr::write_bytes(er, 0, 1) };
}

/// # Safety
/// `v` and `want` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_prepare_dicts(v: *mut CGranuleView, want: *const bool) {
    if v.is_null() || want.is_null() {
        return;
    }
    // SAFETY: `v` and `v.hdr` are valid.
    let vr = unsafe { &mut *v };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let nchunks = usize::from(unsafe { (*vr.hdr).nchunks });
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let chunks = unsafe { chunks_ptr(vr.hdr) };
    for c in 1..nchunks {
        // SAFETY: `want` holds `nchunks - 1` bools and `chunks` holds `nchunks` refs.
        if !unsafe { *want.add(c - 1) } {
            continue;
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let enc = unsafe { (*chunks.add(c)).enc };
        if (enc & SIFT_ENC_PART_DICT) == 0 {
            continue;
        }
        let kind = match enc & SIFT_ENC_MASK {
            SIFT_CENC_DICT_CODE => SIFT_DICT_KIND_STR,
            SIFT_CENC_STR_FSST => SIFT_DICT_KIND_FSST,
            _ => SIFT_DICT_KIND_ZSTD,
        };
        // SAFETY: warms part dictionary cache for `(c - 1, kind)`.
        let _ = unsafe { sift_granule_part_dict(vr, (c - 1) as c_int, kind) };
    }
    // SAFETY: reads `v->dict_part->dicts`.
    vr.dicts = unsafe { sift_f2d_gran_part_dicts_of(vr.dict_part) };
    vr.load_dict = None;
}

/// Converts a 32-bit `TransactionId` to a 64-bit `FullTransactionId`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_xid_to_fxid(xid: u32) -> u64 {
    // SAFETY: delegates `FullTransactionIdFromAllowableAt` to PG helper.
    unsafe { sift_f2d_gran_xid_to_fxid(xid) }
}

/// # Safety
/// `c` points to a readable `SiftColIn`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colin_slice(c: *const CColIn, from: c_int) -> CColIn {
    // SAFETY: `c` is readable.
    let mut s = unsafe { *c };
    let off = from as isize;
    // SAFETY: advances non-null column arrays by `from` elements.
    unsafe {
        if !s.i.is_null() {
            s.i = s.i.offset(off);
        }
        if !s.f.is_null() {
            s.f = s.f.offset(off);
        }
        if !s.s.is_null() {
            s.s = s.s.offset(off);
        }
        if !s.slen.is_null() {
            s.slen = s.slen.offset(off);
        }
        if !s.dcode.is_null() {
            s.dcode = s.dcode.offset(off);
        }
        if !s.isnull.is_null() {
            s.isnull = s.isnull.offset(off);
        }
        if !s.tag.is_null() {
            s.tag = s.tag.offset(off);
        }
        if !s.eoff.is_null() {
            s.eoff = s.eoff.offset(off);
        }
        if !s._res0.is_null() {
            // `xpay` (`const char **`) at offset 72.
            s._res0 = s._res0.cast::<*const c_char>().offset(off).cast::<c_void>();
        }
        if !s._res1.is_null() {
            // `xplen` (`const uint32 *`) at offset 80.
            s._res1 = s._res1.cast::<u32>().offset(off).cast::<c_void>();
        }
    }
    s
}

/// # Safety
/// Called via granule trampoline for `sift_granule_open`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_open(
    rec: *const c_char,
    len: u32,
    desc: *const CGranuleDesc,
    out_view: *mut CGranuleView,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let hdr_base = core::mem::size_of::<CGranuleHeader>() as u32;
        if rec.is_null() || len < hdr_base {
            return Err(corrupt_err("A granule does not start with its header."));
        }
        // SAFETY: `len >= 16`.
        let h = unsafe { &*rec.cast::<CGranuleHeader>() };
        if h.magic != SIFT_GRANULE_MAGIC
            || h.nrows == 0
            || usize::from(h.nrows) > SIFT_GRANULE_ROWS
            || h.nchunks == 0
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            || (!desc.is_null() && h.nrows != unsafe { (*desc).nrows })
        {
            return Err(corrupt_err("A granule does not start with its header."));
        }
        let hdrlen = hdr_base + u32::from(h.nchunks) * (core::mem::size_of::<CChunkRef>() as u32);
        if hdrlen > len {
            return Err(corrupt_err(
                "The header or the chunk table of a granule does not match its checksum.",
            ));
        }
        if !desc.is_null() {
            // SAFETY: `hdrlen <= len`.
            let got = crc32c(unsafe { slice::from_raw_parts(rec.cast::<u8>(), hdrlen as usize) });
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            if got != unsafe { (*desc).crc32c } {
                return Err(corrupt_err(
                    "The header or the chunk table of a granule does not match its checksum.",
                ));
            }
        }
        // SAFETY: `hdrlen <= len` covers `h.nchunks` chunk refs.
        let chunks = unsafe { slice::from_raw_parts(chunks_ptr(h), usize::from(h.nchunks)) };
        for (c, ch) in chunks.iter().enumerate() {
            if !ch.off.is_multiple_of(8)
                || u64::from(ch.off) + u64::from(ch.len) > u64::from(len)
                || ch.off < hdrlen
            {
                return Err(corrupt_err(format!(
                    "Chunk {c} of a granule lies outside it."
                )));
            }
        }
        // SAFETY: `out_view` is writable.
        unsafe {
            *out_view = CGranuleView {
                rec,
                len,
                _pad: 0,
                hdr: h,
                chunks: ptr::null(),
                dicts: ptr::null(),
                dict_rel: ptr::null_mut(),
                dict_part: ptr::null(),
                load_dict: None,
            };
        }
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_open_part`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_open_part(
    rel: *mut c_void,
    part: *const c_void,
    rec: *const c_char,
    len: u32,
    desc: *const CGranuleDesc,
    out_view: *mut CGranuleView,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: validates granule record and populates `out_view`.
            unsafe { sift_rs_granule_open(rec, len, desc, out_view, eb) }
        })?;
        // SAFETY: attaches lazy part dictionary loader to `out_view`.
        unsafe {
            (*out_view).dict_rel = rel;
            (*out_view).dict_part = part;
            (*out_view).load_dict = sift_f2d_gran_part_dict_load_fn();
        }
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_tids_head`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_tids_head(
    v: *const CGranuleView,
    w: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut c = core::mem::MaybeUninit::<CChunk>::zeroed();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: opens `_tid` chunk 0.
        let st =
            unsafe { sift_f2d_gran_chunk_open_try(v, SIFT_COL_TID_IDX, c.as_mut_ptr(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: `c` and `v.hdr` are valid.
        let cr = unsafe { c.assume_init_mut() };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let nrows = c_int::from(unsafe { (*(*v).hdr).nrows });
        let mut teb = SiftErrBuf::zeroed();
        // SAFETY: decodes first `w` TIDs.
        let tst = unsafe { sift_f2d_gran_chunk_tids_head_try(cr, nrows, w, out, &mut teb) };
        // SAFETY: closes chunk.
        unsafe { sift_chunk_close(cr) };
        if tst != SiftStatus::Ok {
            return Err(err_from_buf(tst, &teb));
        }
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_ints`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_ints(
    v: *const CGranuleView,
    col: c_int,
    out: *mut i64,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut c = core::mem::MaybeUninit::<CChunk>::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: opens chunk `col + 1`.
            unsafe { sift_f2d_gran_chunk_open_try(v, col + 1, c.as_mut_ptr(), eb) }
        })?;
        // SAFETY: `c` is initialized.
        let cr = unsafe { c.assume_init_mut() };
        let mut k = cr.nnonnull as usize;
        let mut ieb = SiftErrBuf::zeroed();
        // SAFETY: decodes all non-null ints into `out[0..k)`.
        let ist = unsafe { sift_f2d_gran_chunk_ints_try(cr, 0, cr.nnonnull, out, &mut ieb) };
        if ist == SiftStatus::Ok {
            for i in (0..(cr.nrows as usize)).rev() {
                // SAFETY: checks validity and scatters non-nulls into `out[i]`.
                let valid = unsafe { chunk_row_valid(cr, i as c_int) };
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe {
                    *isnull.add(i) = !valid;
                    if valid {
                        k -= 1;
                        *out.add(i) = *out.add(k);
                    } else {
                        *out.add(i) = 0;
                    }
                }
            }
        }
        // SAFETY: closes chunk.
        unsafe { sift_chunk_close(cr) };
        if ist != SiftStatus::Ok {
            return Err(err_from_buf(ist, &ieb));
        }
        Ok(())
    })
}

unsafe fn valid_ranks(
    c: &CChunk,
    rows: *const u16,
    nrows: usize,
    idx: &mut Vec<u32>,
    isnull: *mut bool,
) {
    let mut word: c_int = 0;
    let mut rank: c_int = 0;
    for j in 0..nrows {
        // SAFETY: `rows` holds `nrows` entries.
        let row = c_int::from(unsafe { *rows.add(j) });
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let nul = !unsafe { chunk_row_valid(c, row) };
        // SAFETY: writes `isnull[j]`.
        unsafe { *isnull.add(j) = nul };
        if !nul {
            // SAFETY: advances rank cursor.
            let rk = unsafe { sift_chunk_rank_advance(c, &mut word, &mut rank, row) };
            idx.push(rk as u32);
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn point_decode_scalar<T: Copy + Default>(
    v: *const CGranuleView,
    col: c_int,
    rows: *const u16,
    nrows: u16,
    out: *mut T,
    isnull: *mut bool,
    sel_fn: unsafe fn(*const CChunk, *const u32, c_int, *mut T, *mut SiftErrBuf) -> SiftStatus,
) -> Result<(), sift_host::SiftError> {
    let mut c = core::mem::MaybeUninit::<CChunk>::zeroed();
    crate::guard::host_try(|eb| {
        // SAFETY: opens chunk `col + 1`.
        unsafe { sift_f2d_gran_chunk_open_try(v, col + 1, c.as_mut_ptr(), eb) }
    })?;
    // SAFETY: `c` is initialized.
    let cr = unsafe { c.assume_init_mut() };
    let nr = usize::from(nrows);
    let res = if nr == 1 {
        // SAFETY: `rows`, `out`, `isnull` hold 1 element; avoids heap allocations for point fetches.
        let (row, nul) = unsafe {
            let row = c_int::from(*rows);
            let nul = !chunk_row_valid(cr, row);
            *isnull = nul;
            (row, nul)
        };
        if nul {
            // SAFETY: `out` is writable.
            unsafe { *out = T::default() };
            Ok(())
        } else {
            let mut word: c_int = 0;
            let mut rank: c_int = 0;
            // SAFETY: advances rank cursor to `row`.
            let rk = unsafe { sift_chunk_rank_advance(cr, &mut word, &mut rank, row) } as u32;
            let mut val = T::default();
            let r = crate::guard::host_try(|eb| {
                // SAFETY: decodes 1 scalar into stack `val`.
                unsafe { sel_fn(cr, &rk, 1, &mut val, eb) }
            });
            if r.is_ok() {
                // SAFETY: `out` is writable.
                unsafe { *out = val };
            }
            r
        }
    } else {
        let mut idx = Vec::with_capacity(nr);
        // SAFETY: collects valid ranks.
        unsafe { valid_ranks(cr, rows, nr, &mut idx, isnull) };
        let mut vals = vec![T::default(); idx.len().max(1)];
        let r = crate::guard::host_try(|eb| {
            // SAFETY: decodes selected scalars into `vals`.
            unsafe { sel_fn(cr, idx.as_ptr(), idx.len() as c_int, vals.as_mut_ptr(), eb) }
        });
        if r.is_ok() {
            let mut k = 0usize;
            for j in 0..nr {
                // SAFETY: scatters decoded values.
                unsafe {
                    if *isnull.add(j) {
                        *out.add(j) = T::default();
                    } else {
                        *out.add(j) = vals[k];
                        k += 1;
                    }
                }
            }
        }
        r
    };
    // SAFETY: closes chunk.
    unsafe { sift_chunk_close(cr) };
    res
}

/// # Safety
/// Called via granule trampoline for `sift_granule_point_ints`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_point_ints(
    v: *const CGranuleView,
    col: c_int,
    rows: *const u16,
    nrows: u16,
    out: *mut i64,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: decodes selected ints via shared helper.
        unsafe {
            point_decode_scalar(
                v,
                col,
                rows,
                nrows,
                out,
                isnull,
                sift_f2d_gran_chunk_ints_sel_try,
            )
        }
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_point_f8`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_point_f8(
    v: *const CGranuleView,
    col: c_int,
    rows: *const u16,
    nrows: u16,
    out: *mut f64,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: decodes selected doubles via shared helper.
        unsafe {
            point_decode_scalar(
                v,
                col,
                rows,
                nrows,
                out,
                isnull,
                sift_f2d_gran_chunk_f8_sel_try,
            )
        }
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_f8`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_f8(
    v: *const CGranuleView,
    col: c_int,
    out: *mut f64,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut c = core::mem::MaybeUninit::<CChunk>::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: opens chunk `col + 1`.
            unsafe { sift_f2d_gran_chunk_open_try(v, col + 1, c.as_mut_ptr(), eb) }
        })?;
        // SAFETY: `c` is initialized.
        let cr = unsafe { c.assume_init_mut() };
        let mut vals = vec![0.0f64; (cr.nnonnull as usize).max(1)];
        let res = crate::guard::host_try(|eb| {
            // SAFETY: decodes all non-null doubles into `vals`.
            unsafe { sift_f2d_gran_chunk_f8_try(cr, 0, cr.nnonnull, vals.as_mut_ptr(), eb) }
        });
        if res.is_ok() {
            let mut k = 0usize;
            for i in 0..(cr.nrows as usize) {
                // SAFETY: scatters decoded doubles and null flags.
                unsafe {
                    let valid = chunk_row_valid(cr, i as c_int);
                    *isnull.add(i) = !valid;
                    *out.add(i) = if valid {
                        let val = vals[k];
                        k += 1;
                        val
                    } else {
                        0.0
                    };
                }
            }
        }
        // SAFETY: closes chunk.
        unsafe { sift_chunk_close(cr) };
        res
    })
}

pub(crate) mod ext;
pub use ext::*;
