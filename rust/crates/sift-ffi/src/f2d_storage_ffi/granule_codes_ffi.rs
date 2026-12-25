//! Live C-ABI cutover for `src/col/granule/codes.c` and `src/col/granule/point_decode.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::corrupt_err;
use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::granule_abi::{
    CChunk, CFrameRef, CGranuleDict, CGranulePartDict, CGranuleView, CStrCell, SIFT_CENC_DICT_CODE,
    SIFT_CENC_FIXED16, SIFT_CENC_STR_BLOCK, SIFT_CENC_STR_FSST, SIFT_FRAME_ROWS, cc_cap32,
    chunk_row_valid, sift_cc_close, sift_chunk_close, sift_chunk_rank, sift_chunk_rank_advance,
    sift_chunk_release_strs, sift_f2d_gran_cc_blob_open_try, sift_f2d_gran_cc_decode_range_try,
    sift_f2d_gran_cc_decode_sel_try, sift_f2d_gran_cc_decode_u32_try, sift_f2d_gran_cc_min_max,
    sift_f2d_gran_chunk_dict_try, sift_f2d_gran_chunk_fixed16_sel_try,
    sift_f2d_gran_chunk_open_try, sift_f2d_gran_chunk_str_one_try, sift_f2d_gran_chunk_strs_try,
    sift_f2d_gran_dict_stat_code_u32, sift_f2d_scope_alloc, sift_f2d_scope_free,
};
use crate::f2d_storage_ffi::granule_core_ffi::{
    sift_exc_reader_close, sift_exc_reader_tag, sift_rs_exc_reader_open,
};
use crate::f2d_storage_ffi::granule_frame_ffi::{
    sift_chunk_framed, sift_rs_frame_strs, sift_rs_frames_f8, sift_rs_frames_strs_sel,
};
use crate::f2d_storage_ffi::granule_fsst_ffi::sift_rs_fsst_chunk_select;
use crate::ffi_guard;

/// # Safety
/// `v` points to a readable `SiftGranuleView`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_part_dict(
    v: *const CGranuleView,
    col: c_int,
    kind: c_int,
) -> *const CGranulePartDict {
    if v.is_null() {
        return ptr::null();
    }
    // SAFETY: `v` is readable.
    let vr = unsafe { &*v };
    if let Some(loader) = vr.load_dict {
        // SAFETY: invokes caller-configured dictionary loader.
        return unsafe { loader(vr.dict_rel, vr.dict_part, col, kind) };
    }
    if vr.dicts.is_null() {
        return ptr::null();
    }
    // SAFETY: `vr.dicts` holds `n` entries.
    let ds = unsafe { &*vr.dicts };
    if ds.n <= 0 || ds.d.is_null() {
        return ptr::null();
    }
    // SAFETY: `ds.d` holds `ds.n` entries.
    let arr = unsafe { slice::from_raw_parts(ds.d, ds.n as usize) };
    for (i, ent) in arr.iter().enumerate() {
        if c_int::from(ent.col) == col && c_int::from(ent.kind) == kind && ent.n != 0 {
            // SAFETY: `i < ds.n`.
            return unsafe { ds.d.add(i) };
        }
    }
    ptr::null()
}

/// # Safety
/// Called via granule trampoline for `sift_chunk_open_dict_codes`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_chunk_open_dict_codes(
    v: *const CGranuleView,
    col: c_int,
    c: *mut CChunk,
    d: *mut CGranuleDict,
    codes: *mut *const c_char,
    codes_len: *mut u32,
    opened_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `opened_out` is writable.
        unsafe { *opened_out = false };
        crate::guard::host_try(|eb| {
            // SAFETY: arena/host-safe `sift_chunk_open`.
            unsafe { sift_f2d_gran_chunk_open_try(v, col + 1, c, eb) }
        })?;
        // SAFETY: `c` is initialized.
        if unsafe { (*c).enc } != SIFT_CENC_DICT_CODE {
            // SAFETY: closes opened chunk.
            unsafe { sift_chunk_close(c) };
            return Ok(());
        }
        let mut deb = SiftErrBuf::zeroed();
        // SAFETY: arena/host-safe `sift_chunk_dict`.
        let dst = unsafe { sift_f2d_gran_chunk_dict_try(c, d, codes, codes_len, &mut deb) };
        if dst != SiftStatus::Ok {
            return Err(err_from_buf(dst, &deb));
        }
        // SAFETY: `opened_out` is writable.
        unsafe { *opened_out = true };
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_dict_code`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_dict_code(
    v: i64,
    d: *const CGranuleDict,
    code_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `d` is readable.
        let dn = unsafe { (*d).n };
        if v < 0 || v >= i64::from(dn) {
            return Err(corrupt_err(
                "sift: a dictionary code is past its dictionary",
            ));
        }
        // SAFETY: `code_out` is writable.
        unsafe { *code_out = v as u32 };
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_cc_blob_u32`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_blob_u32(
    p: *const c_char,
    avail: u32,
    nvals: u32,
    max_val: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut cc: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: arena/host-safe `sift_cc_blob_open`.
            unsafe { sift_f2d_gran_cc_blob_open_try(p, avail, nvals, &mut cc, eb) }
        })?;
        let res = (|| -> Result<(), sift_host::SiftError> {
            if nvals > 0 {
                let mut mn = 0i64;
                let mut mx = 0i64;
                // SAFETY: reads cc min/max.
                unsafe { sift_f2d_gran_cc_min_max(cc, &mut mn, &mut mx) };
                if mn < 0 || mx >= i64::from(max_val) {
                    return Err(corrupt_err(
                        "sift: a dictionary code is past its dictionary",
                    ));
                }
                // SAFETY: increments dict stat counter.
                unsafe { sift_f2d_gran_dict_stat_code_u32() };
                let mut deb = SiftErrBuf::zeroed();
                // SAFETY: decodes u32 values.
                let dst = unsafe { sift_f2d_gran_cc_decode_u32_try(cc, out, &mut deb) };
                if dst != SiftStatus::Ok {
                    return Err(err_from_buf(dst, &deb));
                }
                // SAFETY: `out` holds `nvals` decoded u32s.
                let decoded = unsafe { slice::from_raw_parts(out, nvals as usize) };
                if decoded.iter().copied().max().unwrap_or(0) >= max_val {
                    return Err(corrupt_err(
                        "sift: a dictionary code is past its dictionary",
                    ));
                }
            }
            Ok(())
        })();
        // SAFETY: closes opened `SiftCc`.
        unsafe { sift_cc_close(cc) };
        res
    })
}

unsafe fn open_dict_codes_chunk(
    v: *const CGranuleView,
    col: c_int,
    c: &mut core::mem::MaybeUninit<CChunk>,
    dict: *mut CGranuleDict,
) -> Result<Option<(&mut CChunk, *const c_char, u32)>, sift_host::SiftError> {
    let mut blob: *const c_char = ptr::null();
    let mut blob_len = 0u32;
    let mut opened = false;
    crate::guard::host_try(|eb| {
        // SAFETY: opens dict-coded chunk.
        unsafe {
            sift_rs_chunk_open_dict_codes(
                v,
                col,
                c.as_mut_ptr(),
                dict,
                &mut blob,
                &mut blob_len,
                &mut opened,
                eb,
            )
        }
    })?;
    if !opened {
        return Ok(None);
    }
    // SAFETY: `c` was initialized by `sift_rs_chunk_open_dict_codes`.
    Ok(Some((unsafe { c.assume_init_mut() }, blob, blob_len)))
}

/// # Safety
/// Called via granule trampoline for `sift_granule_str_codes_cap`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_str_codes_cap(
    v: *const CGranuleView,
    col: c_int,
    codes: *mut u32,
    cap: u32,
    isnull: *mut bool,
    dict: *mut CGranuleDict,
    coded_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `coded_out` is writable.
        unsafe { *coded_out = false };
        let mut c = core::mem::MaybeUninit::<CChunk>::zeroed();
        // SAFETY: opens dict-coded chunk.
        let Some((cr, blob, blob_len)) = (unsafe { open_dict_codes_chunk(v, col, &mut c, dict)? })
        else {
            return Ok(());
        };
        let nrows = cr.nrows as usize;
        let nn = cr.nnonnull as usize;
        let res = (|| -> Result<(), sift_host::SiftError> {
            if nn == 0 {
                if nrows > 0 {
                    // SAFETY: output buffers hold `nrows` entries.
                    unsafe {
                        ptr::write_bytes(isnull, 1, nrows);
                        ptr::write_bytes(codes, 0, nrows);
                    }
                }
                return Ok(());
            }
            // SAFETY: `dict` was populated by `sift_chunk_dict`.
            let dn = unsafe { (*dict).n };
            let need0 = cc_cap32(0) as u32;
            let need_nn = cc_cap32(nn) as u32;
            if cap >= need_nn && cap >= need0 {
                let mut ueb = SiftErrBuf::zeroed();
                // SAFETY: decodes directly into `codes`.
                let ust =
                    unsafe { sift_rs_cc_blob_u32(blob, blob_len, nn as u32, dn, codes, &mut ueb) };
                if ust != SiftStatus::Ok {
                    return Err(err_from_buf(ust, &ueb));
                }
                if nn == nrows {
                    // SAFETY: `isnull` holds `nrows` bools.
                    unsafe { ptr::write_bytes(isnull, 0, nrows) };
                } else {
                    let mut k = nn;
                    for r in (0..nrows).rev() {
                        // SAFETY: `r < nrows`.
                        let valid = unsafe { chunk_row_valid(cr, r as c_int) };
                        // SAFETY: writes `isnull[r]` and scatters `codes[r]`.
                        unsafe {
                            *isnull.add(r) = !valid;
                            if valid {
                                k -= 1;
                                *codes.add(r) = *codes.add(k);
                            } else {
                                *codes.add(r) = 0;
                            }
                        }
                    }
                }
            } else {
                let mut vals = vec![0u32; cc_cap32(nn)];
                let mut ueb = SiftErrBuf::zeroed();
                // SAFETY: decodes into scratch `vals`.
                let ust = unsafe {
                    sift_rs_cc_blob_u32(blob, blob_len, nn as u32, dn, vals.as_mut_ptr(), &mut ueb)
                };
                if ust != SiftStatus::Ok {
                    return Err(err_from_buf(ust, &ueb));
                }
                if nn == nrows {
                    // SAFETY: copies dense codes and clears `isnull`.
                    unsafe {
                        ptr::write_bytes(isnull, 0, nrows);
                        ptr::copy_nonoverlapping(vals.as_ptr(), codes, nrows);
                    }
                } else {
                    let mut k = 0usize;
                    for r in 0..nrows {
                        // SAFETY: `r < nrows`.
                        let valid = unsafe { chunk_row_valid(cr, r as c_int) };
                        // SAFETY: writes `isnull[r]` and `codes[r]`.
                        unsafe {
                            *isnull.add(r) = !valid;
                            if valid {
                                *codes.add(r) = vals[k];
                                k += 1;
                            } else {
                                *codes.add(r) = 0;
                            }
                        }
                    }
                }
            }
            Ok(())
        })();
        // SAFETY: closes opened chunk.
        unsafe { sift_chunk_close(cr) };
        res?;
        // SAFETY: `coded_out` is writable.
        unsafe { *coded_out = true };
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_str_codes_runs`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_str_codes_runs(
    v: *const CGranuleView,
    col: c_int,
    runs: *const [u32; 2],
    nruns: c_int,
    codes: *mut u32,
    valid: *mut u64,
    dict: *mut CGranuleDict,
    coded_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `coded_out` is writable.
        unsafe { *coded_out = false };
        let mut c = core::mem::MaybeUninit::<CChunk>::zeroed();
        // SAFETY: opens dict-coded chunk.
        let Some((cr, blob, blob_len)) = (unsafe { open_dict_codes_chunk(v, col, &mut c, dict)? })
        else {
            return Ok(());
        };
        if cr.nnonnull == 0 || nruns <= 0 {
            // SAFETY: closes chunk.
            unsafe {
                sift_chunk_close(cr);
                *coded_out = true;
            }
            return Ok(());
        }
        let mut cc: *mut c_void = ptr::null_mut();
        let mut ceb = SiftErrBuf::zeroed();
        // SAFETY: opens cc blob.
        let cst = unsafe {
            sift_f2d_gran_cc_blob_open_try(blob, blob_len, cr.nnonnull as u32, &mut cc, &mut ceb)
        };
        if cst != SiftStatus::Ok {
            // SAFETY: closes chunk on error.
            unsafe { sift_chunk_close(cr) };
            return Err(err_from_buf(cst, &ceb));
        }
        // SAFETY: `dict` is valid.
        let dn = unsafe { (*dict).n };
        let res = (|| -> Result<(), sift_host::SiftError> {
            let mut mn = 0i64;
            let mut mx = 0i64;
            // SAFETY: checks cc min/max.
            unsafe { sift_f2d_gran_cc_min_max(cc, &mut mn, &mut mx) };
            if mn < 0 || mx >= i64::from(dn) {
                return Err(corrupt_err(
                    "sift: a dictionary code is past its dictionary",
                ));
            }
            // SAFETY: `runs` holds `nruns` pairs.
            let rslice = unsafe { slice::from_raw_parts(runs, nruns as usize) };
            let mut tmp = [0i64; 1024 + 16];
            let mut cur_word: c_int = 0;
            let mut cur_rank: c_int = 0;
            for &[start, end] in rslice {
                if start >= end {
                    continue;
                }
                if end > cr.nrows as u32 {
                    return Err(corrupt_err("sift: element run is past its chunk"));
                }
                let mut at = start;
                while at < end {
                    let cnt = 1024u32.min(end - at);
                    if cr.nnonnull == cr.nrows {
                        let mut reb = SiftErrBuf::zeroed();
                        // SAFETY: decodes `[at..at + cnt)` into `tmp`.
                        let rst = unsafe {
                            sift_f2d_gran_cc_decode_range_try(
                                cc,
                                at,
                                cnt,
                                tmp.as_mut_ptr(),
                                &mut reb,
                            )
                        };
                        if rst != SiftStatus::Ok {
                            return Err(err_from_buf(rst, &reb));
                        }
                        for (i, &val) in tmp.iter().enumerate().take(cnt as usize) {
                            if val < 0 || val >= i64::from(dn) {
                                return Err(corrupt_err(
                                    "sift: a dictionary code is past its dictionary",
                                ));
                            }
                            let pos = (at as usize) + i;
                            // SAFETY: writes `codes[pos]` and sets `valid` bit.
                            unsafe {
                                *codes.add(pos) = val as u32;
                                *valid.add(pos >> 6) |= 1u64 << (pos & 63);
                            }
                        }
                    } else {
                        // SAFETY: advances validity rank cursor.
                        let k0 = unsafe {
                            sift_chunk_rank_advance(cr, &mut cur_word, &mut cur_rank, at as c_int)
                        };
                        // SAFETY: advances validity rank cursor.
                        let k1 = unsafe {
                            sift_chunk_rank_advance(
                                cr,
                                &mut cur_word,
                                &mut cur_rank,
                                (at + cnt) as c_int,
                            )
                        };
                        if k1 > k0 {
                            let mut reb = SiftErrBuf::zeroed();
                            // SAFETY: decodes non-null range `[k0..k1)`.
                            let rst = unsafe {
                                sift_f2d_gran_cc_decode_range_try(
                                    cc,
                                    k0 as u32,
                                    (k1 - k0) as u32,
                                    tmp.as_mut_ptr(),
                                    &mut reb,
                                )
                            };
                            if rst != SiftStatus::Ok {
                                return Err(err_from_buf(rst, &reb));
                            }
                            let mut j = 0usize;
                            for i in 0..(cnt as usize) {
                                let pos = (at as usize) + i;
                                // SAFETY: checks row validity.
                                if unsafe { chunk_row_valid(cr, pos as c_int) } {
                                    let val = tmp[j];
                                    j += 1;
                                    if val < 0 || val >= i64::from(dn) {
                                        return Err(corrupt_err(
                                            "sift: a dictionary code is past its dictionary",
                                        ));
                                    }
                                    // SAFETY: writes `codes[pos]` and sets `valid` bit.
                                    unsafe {
                                        *codes.add(pos) = val as u32;
                                        *valid.add(pos >> 6) |= 1u64 << (pos & 63);
                                    }
                                }
                            }
                        }
                    }
                    at += cnt;
                }
            }
            Ok(())
        })();
        // SAFETY: releases cc and chunk.
        unsafe {
            sift_cc_close(cc);
            sift_chunk_close(cr);
        }
        res?;
        // SAFETY: `coded_out` is writable.
        unsafe { *coded_out = true };
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_point_str`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_point_str(
    v: *const CGranuleView,
    col: c_int,
    row: u16,
    p: *mut *const c_char,
    len: *mut u32,
    valid_out: *mut bool,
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
        // SAFETY: checks row validity.
        let valid = unsafe { chunk_row_valid(cr, c_int::from(row)) };
        let res = if valid {
            // SAFETY: computes rank of `row`.
            let rank = unsafe { sift_chunk_rank(cr, c_int::from(row)) };
            let mut seb = SiftErrBuf::zeroed();
            // SAFETY: decodes single string at `rank`.
            let sst = unsafe { sift_f2d_gran_chunk_str_one_try(cr, rank, p, len, &mut seb) };
            if sst != SiftStatus::Ok {
                Err(err_from_buf(sst, &seb))
            } else {
                Ok(())
            }
        } else {
            Ok(())
        };
        // SAFETY: releases non-string resources while keeping returned string memory alive.
        unsafe { sift_chunk_release_strs(cr) };
        res?;
        // SAFETY: `valid_out` is writable.
        unsafe { *valid_out = valid };
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_point_strs`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_point_strs(
    v: *const CGranuleView,
    col: c_int,
    rows: *const u16,
    nrows: u16,
    out: *mut CStrCell,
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
        let nr = usize::from(nrows);
        let mut k = Vec::with_capacity(nr);
        let res = (|| -> Result<(), sift_host::SiftError> {
            let (mut word, mut rank) = (0, 0);
            // SAFETY: `rows` and `out` hold `nr` entries.
            for (j, &raw_row) in unsafe { slice::from_raw_parts(rows, nr) }
                .iter()
                .enumerate()
            {
                let row = c_int::from(raw_row);
                // SAFETY: checks row validity and initializes `out[j]`.
                let isnull = unsafe { !chunk_row_valid(cr, row) };
                // SAFETY: `j < nr`.
                unsafe {
                    *out.add(j) = CStrCell {
                        p: ptr::null(),
                        len: 0,
                        isnull,
                        _pad: [0; 3],
                    };
                }
                if !isnull {
                    // SAFETY: advances rank cursor.
                    let rk = unsafe { sift_chunk_rank_advance(cr, &mut word, &mut rank, row) };
                    k.push(rk as u32);
                }
            }
            let m = k.len();
            if m > 0 {
                // SAFETY: checks framed flag on chunk.
                let framed_str = cr.enc == SIFT_CENC_STR_BLOCK && unsafe { sift_chunk_framed(cr) };
                let sparse = framed_str
                    || ((cr.enc == SIFT_CENC_STR_FSST || cr.enc == SIFT_CENC_FIXED16)
                        && (m as u32) * 4 < k[m - 1] - k[0] + 1);
                let base = if sparse { 0 } else { k[0] };
                let span = if sparse {
                    m
                } else {
                    (k[m - 1] - k[0] + 1) as usize
                };
                let mut p_arr: Vec<*const c_char> = vec![ptr::null(); span];
                let mut l_arr: Vec<u32> = vec![0u32; span];
                let mut seb = SiftErrBuf::zeroed();
                let sst = if sparse && cr.enc == SIFT_CENC_STR_FSST {
                    // SAFETY: decodes selected FSST strings.
                    unsafe {
                        sift_rs_fsst_chunk_select(
                            cr,
                            k.as_ptr(),
                            m as c_int,
                            p_arr.as_mut_ptr(),
                            l_arr.as_mut_ptr(),
                            ptr::null_mut(),
                            &mut seb,
                        )
                    }
                } else if sparse && cr.enc == SIFT_CENC_STR_BLOCK {
                    // SAFETY: decodes selected framed strings.
                    unsafe {
                        sift_rs_frames_strs_sel(
                            cr,
                            k.as_ptr(),
                            m as c_int,
                            p_arr.as_mut_ptr(),
                            l_arr.as_mut_ptr(),
                            &mut seb,
                        )
                    }
                } else if sparse {
                    // SAFETY: decodes selected fixed16 strings.
                    unsafe {
                        sift_f2d_gran_chunk_fixed16_sel_try(
                            cr,
                            k.as_ptr(),
                            m as c_int,
                            p_arr.as_mut_ptr(),
                            l_arr.as_mut_ptr(),
                            &mut seb,
                        )
                    }
                } else {
                    // SAFETY: decodes contiguous string range `[k[0]..=k[m-1]]`.
                    unsafe {
                        sift_f2d_gran_chunk_strs_try(
                            cr,
                            k[0] as c_int,
                            (k[m - 1] + 1) as c_int,
                            p_arr.as_mut_ptr(),
                            l_arr.as_mut_ptr(),
                            &mut seb,
                        )
                    }
                };
                if sst != SiftStatus::Ok {
                    return Err(err_from_buf(sst, &seb));
                }
                let mut i = 0usize;
                for j in 0..nr {
                    // SAFETY: `j < nr`.
                    let cell = unsafe { &mut *out.add(j) };
                    if !cell.isnull {
                        let at = if sparse { i } else { (k[i] - base) as usize };
                        cell.p = p_arr[at];
                        cell.len = l_arr[at];
                        i += 1;
                    }
                }
            }
            Ok(())
        })();
        // SAFETY: releases chunk non-string resources.
        unsafe { sift_chunk_release_strs(cr) };
        res
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_point_str_codes`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_point_str_codes(
    v: *const CGranuleView,
    col: c_int,
    rows: *const u16,
    nrows: u16,
    codes: *mut u32,
    isnull: *mut bool,
    dict: *mut CGranuleDict,
    coded_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `coded_out` is writable.
        unsafe { *coded_out = false };
        let mut c = core::mem::MaybeUninit::<CChunk>::zeroed();
        // SAFETY: opens dict-coded chunk.
        let Some((cr, blob, blob_len)) = (unsafe { open_dict_codes_chunk(v, col, &mut c, dict)? })
        else {
            return Ok(());
        };
        let nr = usize::from(nrows);
        let mut k = Vec::with_capacity(nr);
        let (mut word, mut rank) = (0, 0);
        let res = (|| -> Result<(), sift_host::SiftError> {
            for j in 0..nr {
                // SAFETY: `rows` holds `nr` entries; checks validity and writes `isnull[j]`.
                let (row, nul) = unsafe {
                    let row = c_int::from(*rows.add(j));
                    let nul = !chunk_row_valid(cr, row);
                    *isnull.add(j) = nul;
                    (row, nul)
                };
                if !nul {
                    // SAFETY: advances rank cursor.
                    let rk = unsafe { sift_chunk_rank_advance(cr, &mut word, &mut rank, row) };
                    k.push(rk as u32);
                }
            }
            let mut vals = vec![0i64; k.len().max(1)];
            if !k.is_empty() {
                let mut cc: *mut c_void = ptr::null_mut();
                let mut ceb = SiftErrBuf::zeroed();
                // SAFETY: opens cc blob.
                let cst = unsafe {
                    sift_f2d_gran_cc_blob_open_try(
                        blob,
                        blob_len,
                        cr.nnonnull as u32,
                        &mut cc,
                        &mut ceb,
                    )
                };
                if cst != SiftStatus::Ok {
                    return Err(err_from_buf(cst, &ceb));
                }
                let mut deb = SiftErrBuf::zeroed();
                // SAFETY: decodes selected codes.
                let dst = unsafe {
                    sift_f2d_gran_cc_decode_sel_try(
                        cc,
                        k.as_ptr(),
                        k.len() as u32,
                        vals.as_mut_ptr(),
                        &mut deb,
                    )
                };
                // SAFETY: closes cc handle.
                unsafe { sift_cc_close(cc) };
                if dst != SiftStatus::Ok {
                    return Err(err_from_buf(dst, &deb));
                }
            }
            // SAFETY: `dict` is valid.
            let dn = unsafe { (*dict).n };
            let mut i = 0usize;
            for j in 0..nr {
                // SAFETY: `j < nr`.
                let nul = unsafe { *isnull.add(j) };
                if nul {
                    // SAFETY: writes `codes[j]`.
                    unsafe { *codes.add(j) = 0 };
                } else {
                    let val = vals[i];
                    i += 1;
                    if val < 0 || val >= i64::from(dn) {
                        return Err(corrupt_err(
                            "sift: a dictionary code is past its dictionary",
                        ));
                    }
                    // SAFETY: writes `codes[j]`.
                    unsafe { *codes.add(j) = val as u32 };
                }
            }
            Ok(())
        })();
        // SAFETY: closes chunk.
        unsafe { sift_chunk_close(cr) };
        res?;
        // SAFETY: `coded_out` is writable.
        unsafe { *coded_out = true };
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_frame_ref`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_frame_ref(
    v: *const CGranuleView,
    col: c_int,
    row: u16,
    ref_out: *mut CFrameRef,
    framed_out: *mut bool,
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
        // SAFETY: checks framed flag and row validity.
        let framed = unsafe { sift_chunk_framed(cr) && chunk_row_valid(cr, c_int::from(row)) };
        if framed {
            // SAFETY: computes rank of `row`.
            let k = unsafe { sift_chunk_rank(cr, c_int::from(row)) } as u32;
            // SAFETY: `ref_out` is writable.
            unsafe {
                *ref_out = CFrameRef {
                    frame: k / SIFT_FRAME_ROWS,
                    row: (k % SIFT_FRAME_ROWS) as u16,
                    _pad: 0,
                };
            }
        }
        // SAFETY: releases chunk resources.
        unsafe {
            sift_chunk_release_strs(cr);
            *framed_out = framed;
        }
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_frame_str`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_frame_str(
    v: *const CGranuleView,
    col: c_int,
    frame: u32,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
    n_out: *mut c_int,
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
        let mut feb = SiftErrBuf::zeroed();
        // SAFETY: decodes string frame `frame`.
        let fst = unsafe { sift_rs_frame_strs(cr, frame, off, bytes, n_out, &mut feb) };
        // SAFETY: releases chunk resources.
        unsafe { sift_chunk_release_strs(cr) };
        if fst != SiftStatus::Ok {
            return Err(err_from_buf(fst, &feb));
        }
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_frame_f8`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_frame_f8(
    v: *const CGranuleView,
    col: c_int,
    frame: u32,
    out: *mut f64,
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
        let k0 = (frame * SIFT_FRAME_ROWS) as c_int;
        let k1 = (((frame + 1) * SIFT_FRAME_ROWS) as c_int).min(cr.nnonnull);
        let mut feb = SiftErrBuf::zeroed();
        // SAFETY: decodes double frame `frame`.
        let fst = unsafe { sift_rs_frames_f8(cr, k0, k1, out, &mut feb) };
        // SAFETY: releases chunk resources.
        unsafe { sift_chunk_release_strs(cr) };
        if fst != SiftStatus::Ok {
            return Err(err_from_buf(fst, &feb));
        }
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_granule_point_tag`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_granule_point_tag(
    v: *const CGranuleView,
    col: c_int,
    row: u16,
    tag_out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut er = core::mem::MaybeUninit::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: opens exception reader for `(v, col)`.
            unsafe { sift_rs_exc_reader_open(v, col, er.as_mut_ptr(), eb) }
        })?;
        // SAFETY: `er` is initialized.
        let er_ref = unsafe { er.assume_init_mut() };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let tag = unsafe { sift_exc_reader_tag(er_ref, u32::from(row)) };
        // SAFETY: closes exception reader and writes `tag_out`.
        unsafe {
            sift_exc_reader_close(er_ref);
            *tag_out = tag;
        }
        let _ = (sift_f2d_scope_alloc, sift_f2d_scope_free);
        Ok(())
    })
}
