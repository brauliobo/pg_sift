use crate::f2::storage::abi::granule::{
    CChunk, CFrameRef, CGranuleDict, CGranulePartDict, CGranuleView, CStrCell, GRANULE_FRAME_ROWS,
    SIFT_CENC_DICT_CODE, SIFT_CENC_FIXED16, SIFT_CENC_STR_BLOCK, SIFT_CENC_STR_FSST, cc_cap32,
    chunk_row_valid, sift_cc_close, sift_chunk_close, sift_chunk_rank, sift_chunk_rank_advance,
    sift_chunk_release_strs, sift_f2d_gran_cc_blob_open_try, sift_f2d_gran_cc_decode_range_try,
    sift_f2d_gran_cc_decode_sel_try, sift_f2d_gran_cc_decode_u32_try, sift_f2d_gran_cc_min_max,
    sift_f2d_gran_chunk_dict_try, sift_f2d_gran_chunk_fixed16_sel_try,
    sift_f2d_gran_chunk_open_try, sift_f2d_gran_chunk_str_one_try, sift_f2d_gran_chunk_strs_try,
    sift_f2d_gran_dict_stat_code_u32, sift_f2d_scope_alloc, sift_f2d_scope_free,
};
use crate::f2::storage::common::{corrupt_err, err_from_buf};
use crate::f2::storage::granule::core::{
    sift_exc_reader_close, sift_exc_reader_tag, sift_rs_exc_reader_open,
};
use crate::f2::storage::granule::frame::{
    sift_chunk_framed, sift_rs_frame_strs, sift_rs_frames_f8, sift_rs_frames_strs_sel,
};
use crate::f2::storage::granule::fsst::sift_rs_fsst_chunk_select;
use core::ffi::{c_char, c_int};
use core::{ptr, slice};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub unsafe extern "C" fn sift_granule_part_dict(
    v: *const CGranuleView,
    col: c_int,
    kind: c_int,
) -> *const CGranulePartDict {
    unsafe {
        if v.is_null() {
            return ptr::null();
        }
        let vr = &*v;
        if let Some(loader) = vr.load_dict {
            return loader(vr.dict_rel.cast(), vr.dict_part, col, kind);
        }
        if vr.dicts.is_null() {
            return ptr::null();
        }
        let ds = &*vr.dicts;
        if ds.n <= 0 || ds.d.is_null() {
            return ptr::null();
        }
        let arr = slice::from_raw_parts(ds.d, ds.n as usize);
        for (i, ent) in arr.iter().enumerate() {
            if c_int::from(ent.col) == col && c_int::from(ent.kind) == kind && ent.n != 0 {
                return ds.d.add(i).cast_const().cast();
            }
        }
        ptr::null()
    }
}
pub(crate) unsafe fn sift_rs_chunk_open_dict_codes(
    v: *const CGranuleView,
    col: c_int,
    c: *mut CChunk,
    d: *mut CGranuleDict,
    codes: &mut *const c_char,
    codes_len: &mut u32,
    opened_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *opened_out = false;
        sift_f2d_gran_chunk_open_try(v, col + 1, c)?;
        if (*c).enc != SIFT_CENC_DICT_CODE {
            sift_chunk_close(c);
            return Ok(());
        }
        sift_f2d_gran_chunk_dict_try(c, d, codes, codes_len)?;
        *opened_out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_granule_dict_code(
    v: i64,
    d: *const CGranuleDict,
    code_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let dn = (*d).n;
                if v < 0 || v >= i64::from(dn) {
                    return Err(corrupt_err(
                        "sift: a dictionary code is past its dictionary",
                    ));
                }
                *code_out = v as u32;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub(crate) unsafe fn sift_rs_cc_blob_u32(
    p: *const c_char,
    avail: u32,
    nvals: u32,
    max_val: u32,
    out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cc = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_f2d_gran_cc_blob_open_try(p, avail, nvals, output, eb)
        })?;
        let res = (|| -> Result<(), sift_host::SiftError> {
            if nvals > 0 {
                let mut mn = 0i64;
                let mut mx = 0i64;
                sift_f2d_gran_cc_min_max(cc.cast(), &mut mn, &mut mx);
                if mn < 0 || mx >= i64::from(max_val) {
                    return Err(corrupt_err(
                        "sift: a dictionary code is past its dictionary",
                    ));
                }
                sift_f2d_gran_dict_stat_code_u32();
                let mut deb = SiftErrBuf::default();
                let dst = sift_f2d_gran_cc_decode_u32_try(cc.cast(), out, &mut deb);
                if dst != SiftStatus::Ok {
                    return Err(err_from_buf(dst, &deb));
                }
                let decoded = slice::from_raw_parts(out, nvals as usize);
                if decoded.iter().copied().max().unwrap_or(0) >= max_val {
                    return Err(corrupt_err(
                        "sift: a dictionary code is past its dictionary",
                    ));
                }
            }
            Ok(())
        })();
        sift_cc_close(cc.cast());
        res
    }
}
unsafe fn open_dict_codes_chunk(
    v: *const CGranuleView,
    col: c_int,
    c: &mut core::mem::MaybeUninit<CChunk>,
    dict: *mut CGranuleDict,
) -> Result<Option<(&mut CChunk, *const c_char, u32)>, sift_host::SiftError> {
    unsafe {
        let (mut blob, mut blob_len, mut opened) = (ptr::null(), 0u32, false);
        sift_rs_chunk_open_dict_codes(
            v,
            col,
            c.as_mut_ptr(),
            dict,
            &mut blob,
            &mut blob_len,
            &mut opened,
        )?;
        if !opened {
            return Ok(None);
        }
        Ok(Some((c.assume_init_mut(), blob, blob_len)))
    }
}
pub unsafe fn sift_rs_granule_str_codes_cap(
    v: *const CGranuleView,
    col: c_int,
    codes: *mut u32,
    cap: u32,
    isnull: *mut bool,
    dict: *mut CGranuleDict,
    coded_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *coded_out = false;
        let mut c = core::mem::MaybeUninit::new(<CChunk as FromZeros>::new_zeroed());
        let Some((cr, blob, blob_len)) = open_dict_codes_chunk(v, col, &mut c, dict)? else {
            return Ok(());
        };
        let (nrows, nn) = (cr.nrows as usize, cr.nnonnull as usize);
        let res = (|| -> Result<(), sift_host::SiftError> {
            if nn == 0 {
                if nrows > 0 {
                    ptr::write_bytes(isnull, 1, nrows);
                    ptr::write_bytes(codes, 0, nrows);
                }
                return Ok(());
            }
            let dn = (*dict).n;
            let need0 = cc_cap32(0) as u32;
            let need_nn = cc_cap32(nn) as u32;
            if cap >= need_nn && cap >= need0 {
                sift_rs_cc_blob_u32(blob, blob_len, nn as u32, dn, codes)?;
                if nn == nrows {
                    ptr::write_bytes(isnull, 0, nrows);
                } else {
                    let mut k = nn;
                    for r in (0..nrows).rev() {
                        let valid = chunk_row_valid(cr, r as i32);
                        *isnull.add(r) = !valid;
                        if valid {
                            k -= 1;
                            *codes.add(r) = *codes.add(k);
                        } else {
                            *codes.add(r) = 0;
                        }
                    }
                }
            } else {
                let mut vals = vec![0u32; cc_cap32(nn)];
                sift_rs_cc_blob_u32(blob, blob_len, nn as u32, dn, vals.as_mut_ptr())?;
                if nn == nrows {
                    ptr::write_bytes(isnull, 0, nrows);
                    ptr::copy_nonoverlapping(vals.as_ptr(), codes, nrows);
                } else {
                    let mut k = 0usize;
                    for r in 0..nrows {
                        let valid = chunk_row_valid(cr, r as i32);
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
            Ok(())
        })();
        sift_chunk_close(cr);
        res?;
        *coded_out = true;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsGranuleStrCodesRunsArgs {
    pub v: *const CGranuleView,
    pub col: c_int,
    pub runs: *const [u32; 2],
    pub nruns: c_int,
    pub codes: *mut u32,
    pub valid: *mut u64,
    pub dict: *mut CGranuleDict,
    pub coded_out: *mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_granule_str_codes_runs(
    SiftRsGranuleStrCodesRunsArgs {
        v,
        col,
        runs,
        nruns,
        codes,
        valid,
        dict,
        coded_out,
        err,
    }: SiftRsGranuleStrCodesRunsArgs,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                *coded_out = false;
                let mut c = core::mem::MaybeUninit::new(<CChunk as FromZeros>::new_zeroed());
                let Some((cr, blob, blob_len)) = open_dict_codes_chunk(v, col, &mut c, dict)?
                else {
                    return Ok(());
                };
                if cr.nnonnull == 0 || nruns <= 0 {
                    sift_chunk_close(cr);
                    *coded_out = true;
                    return Ok(());
                }
                let mut cc = ptr::null_mut();
                let mut ceb = SiftErrBuf::default();
                let cst = sift_f2d_gran_cc_blob_open_try(
                    blob,
                    blob_len,
                    cr.nnonnull as u32,
                    &mut cc,
                    &mut ceb,
                );
                if cst != SiftStatus::Ok {
                    sift_chunk_close(cr);
                    return Err(err_from_buf(cst, &ceb));
                }
                let dn = (*dict).n;
                let res = (|| -> Result<(), sift_host::SiftError> {
                    let mut mn = 0i64;
                    let mut mx = 0i64;
                    sift_f2d_gran_cc_min_max(cc.cast(), &mut mn, &mut mx);
                    if mn < 0 || mx >= i64::from(dn) {
                        return Err(corrupt_err(
                            "sift: a dictionary code is past its dictionary",
                        ));
                    }
                    let rslice = slice::from_raw_parts(runs, nruns as usize);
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
                                let mut reb = SiftErrBuf::default();
                                let rst = sift_f2d_gran_cc_decode_range_try(
                                    cc.cast(),
                                    at,
                                    cnt,
                                    tmp.as_mut_ptr(),
                                    &mut reb,
                                );
                                sift_pg_base::pg::error::check_status(rst, &reb)?;
                                for (i, &val) in tmp.iter().enumerate().take(cnt as usize) {
                                    if val < 0 || val >= i64::from(dn) {
                                        return Err(corrupt_err(
                                            "sift: a dictionary code is past its dictionary",
                                        ));
                                    }
                                    let pos = (at as usize) + i;
                                    *codes.add(pos) = val as u32;
                                    *valid.add(pos >> 6) |= 1u64 << (pos & 63);
                                }
                            } else {
                                let k0 = sift_chunk_rank_advance(
                                    &*cr,
                                    &mut cur_word,
                                    &mut cur_rank,
                                    at as i32,
                                );
                                let k1 = sift_chunk_rank_advance(
                                    &*cr,
                                    &mut cur_word,
                                    &mut cur_rank,
                                    (at + cnt) as i32,
                                );
                                if k1 > k0 {
                                    let mut reb = SiftErrBuf::default();
                                    let rst = sift_f2d_gran_cc_decode_range_try(
                                        cc.cast(),
                                        k0 as u32,
                                        (k1 - k0) as u32,
                                        tmp.as_mut_ptr(),
                                        &mut reb,
                                    );
                                    sift_pg_base::pg::error::check_status(rst, &reb)?;
                                    let mut j = 0usize;
                                    for i in 0..(cnt as usize) {
                                        let pos = (at as usize) + i;
                                        if chunk_row_valid(cr, pos as i32) {
                                            let val = tmp[j];
                                            j += 1;
                                            if val < 0 || val >= i64::from(dn) {
                                                return Err(corrupt_err(
                                                    "sift: a dictionary code is past its dictionary",
                                                ));
                                            }
                                            *codes.add(pos) = val as u32;
                                            *valid.add(pos >> 6) |= 1u64 << (pos & 63);
                                        }
                                    }
                                }
                            }
                            at += cnt;
                        }
                    }
                    Ok(())
                })();
                sift_cc_close(cc.cast());
                sift_chunk_close(cr);
                res?;
                *coded_out = true;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe fn sift_rs_granule_point_str(
    v: *const CGranuleView,
    col: c_int,
    row: u16,
    p: *mut *const c_char,
    len: *mut u32,
    valid_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, col + 1, &raw mut c)?;
        let cr = &mut c;
        let valid = chunk_row_valid(cr, c_int::from(row));
        let res = if valid {
            let rank = sift_chunk_rank(&*cr, c_int::from(row));
            let mut seb = SiftErrBuf::default();
            let sst = sift_f2d_gran_chunk_str_one_try(cr, rank, p, len, &mut seb);
            if sst != SiftStatus::Ok {
                Err(err_from_buf(sst, &seb))
            } else {
                Ok(())
            }
        } else {
            Ok(())
        };
        sift_chunk_release_strs(cr);
        res?;
        *valid_out = valid;
        Ok(())
    }
}
pub unsafe fn sift_rs_granule_point_strs(
    v: *const CGranuleView,
    col: c_int,
    rows: *const u16,
    nrows: u16,
    out: *mut CStrCell,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, col + 1, &raw mut c)?;
        let cr = &mut c;
        let nr = usize::from(nrows);
        let mut k = Vec::with_capacity(nr);
        let res = (|| -> Result<(), sift_host::SiftError> {
            let (mut word, mut rank) = (0, 0);
            for (j, &raw_row) in slice::from_raw_parts(rows, nr).iter().enumerate() {
                let row = c_int::from(raw_row);
                let isnull = !chunk_row_valid(cr, row);
                *out.add(j) = CStrCell {
                    p: ptr::null(),
                    len: 0,
                    isnull,
                };
                if !isnull {
                    let rk = sift_chunk_rank_advance(cr, &mut word, &mut rank, row);
                    k.push(rk as u32);
                }
            }
            let m = k.len();
            if m > 0 {
                let framed_str = (cr.enc == SIFT_CENC_STR_BLOCK || cr.enc == SIFT_CENC_STR_FSST)
                    && sift_chunk_framed(cr);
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
                let mut seb = SiftErrBuf::default();
                let sst = if sparse && cr.enc == SIFT_CENC_STR_FSST {
                    sift_pg_base::guard::run_ffi(&mut seb, || {
                        sift_rs_fsst_chunk_select(
                            cr,
                            k.as_ptr(),
                            m as i32,
                            p_arr.as_mut_ptr(),
                            l_arr.as_mut_ptr(),
                            ptr::null_mut(),
                        )
                    })
                } else if sparse && cr.enc == SIFT_CENC_STR_BLOCK {
                    sift_pg_base::guard::run_ffi(&mut seb, || {
                        sift_rs_frames_strs_sel(
                            cr,
                            opt_slice(k.as_ptr(), (m as i32).max(0) as usize),
                            m as i32,
                            p_arr.as_mut_ptr(),
                            l_arr.as_mut_ptr(),
                        )
                    })
                } else if sparse {
                    sift_f2d_gran_chunk_fixed16_sel_try(
                        cr,
                        k.as_ptr(),
                        m as i32,
                        p_arr.as_mut_ptr(),
                        l_arr.as_mut_ptr(),
                        &mut seb,
                    )
                } else {
                    sift_f2d_gran_chunk_strs_try(
                        cr,
                        k[0] as i32,
                        (k[m - 1] + 1) as i32,
                        p_arr.as_mut_ptr(),
                        l_arr.as_mut_ptr(),
                        &mut seb,
                    )
                };
                sift_pg_base::pg::error::check_status(sst, &seb)?;
                let mut i = 0usize;
                for j in 0..nr {
                    let cell = &mut *out.add(j);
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
        sift_chunk_release_strs(cr);
        res
    }
}
#[derive(Debug)]
pub struct SiftRsGranulePointStrCodesArgs {
    pub v: *const CGranuleView,
    pub col: c_int,
    pub rows: *const u16,
    pub nrows: u16,
    pub codes: *mut u32,
    pub isnull: *mut bool,
    pub dict: *mut CGranuleDict,
    pub coded_out: *mut bool,
}
pub unsafe fn sift_rs_granule_point_str_codes(
    SiftRsGranulePointStrCodesArgs {
        v,
        col,
        rows,
        nrows,
        codes,
        isnull,
        dict,
        coded_out,
    }: SiftRsGranulePointStrCodesArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *coded_out = false;
        let mut c = core::mem::MaybeUninit::new(<CChunk as FromZeros>::new_zeroed());
        let Some((cr, blob, blob_len)) = open_dict_codes_chunk(v, col, &mut c, dict)? else {
            return Ok(());
        };
        let nr = usize::from(nrows);
        let mut k = Vec::with_capacity(nr);
        let (mut word, mut rank) = (0, 0);
        let res = (|| -> Result<(), sift_host::SiftError> {
            for j in 0..nr {
                let (row, nul) = {
                    let row = c_int::from(*rows.add(j));
                    let nul = !chunk_row_valid(cr, row);
                    *isnull.add(j) = nul;
                    (row, nul)
                };
                if !nul {
                    let rk = sift_chunk_rank_advance(&*cr, &mut word, &mut rank, row);
                    k.push(rk as u32);
                }
            }
            let mut vals = vec![0i64; k.len().max(1)];
            if !k.is_empty() {
                let mut cc = ptr::null_mut();
                sift_pg_base::host_result!(sift_f2d_gran_cc_blob_open_try(
                    blob,
                    blob_len,
                    cr.nnonnull as u32,
                    &mut cc
                ))?;
                let mut deb = SiftErrBuf::default();
                let dst = sift_f2d_gran_cc_decode_sel_try(
                    cc.cast(),
                    k.as_ptr(),
                    k.len() as u32,
                    vals.as_mut_ptr(),
                    &mut deb,
                );
                sift_cc_close(cc.cast());
                sift_pg_base::pg::error::check_status(dst, &deb)?;
            }
            let (dn, mut i) = ((*dict).n, 0usize);
            for (j, &nul) in opt_slice(isnull, nr).iter().enumerate() {
                if nul {
                    *codes.add(j) = 0;
                } else {
                    let val = vals[i];
                    i += 1;
                    if val < 0 || val >= i64::from(dn) {
                        return Err(corrupt_err(
                            "sift: a dictionary code is past its dictionary",
                        ));
                    }
                    *codes.add(j) = val as u32;
                }
            }
            Ok(())
        })();
        sift_chunk_close(cr);
        res?;
        *coded_out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_granule_frame_ref(
    v: *const CGranuleView,
    col: c_int,
    row: u16,
    ref_out: *mut CFrameRef,
    framed_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, col + 1, &raw mut c)?;
        let cr = &mut c;
        let framed = sift_chunk_framed(cr) && chunk_row_valid(cr, c_int::from(row));
        if framed {
            let k = sift_chunk_rank(&*cr, c_int::from(row)) as u32;
            *ref_out = CFrameRef {
                frame: k / GRANULE_FRAME_ROWS,
                row: (k % GRANULE_FRAME_ROWS) as u16,
                _pad: 0,
            };
        }
        sift_chunk_release_strs(cr);
        *framed_out = framed;
        Ok(())
    }
}
pub unsafe fn sift_rs_granule_frame_str(
    v: *const CGranuleView,
    col: c_int,
    frame: u32,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
    n_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, col + 1, &raw mut c)?;
        let cr = &mut c;
        let mut feb = SiftErrBuf::default();
        let fst = sift_pg_base::guard::run_ffi(&mut feb, || {
            sift_rs_frame_strs(&*cr, frame, off, bytes, n_out)
        });
        sift_chunk_release_strs(cr);
        sift_pg_base::pg::error::check_status(fst, &feb)?;
        Ok(())
    }
}
pub unsafe fn sift_rs_granule_frame_f8(
    v: *const CGranuleView,
    col: c_int,
    frame: u32,
    out: *mut f64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, col + 1, &raw mut c)?;
        let cr = &mut c;
        let k0 = (frame * GRANULE_FRAME_ROWS) as i32;
        let k1 = (((frame + 1) * GRANULE_FRAME_ROWS) as i32).min(cr.nnonnull);
        let mut feb = SiftErrBuf::default();
        let fst = sift_pg_base::guard::run_ffi(&mut feb, || sift_rs_frames_f8(&*cr, k0, k1, out));
        sift_chunk_release_strs(cr);
        sift_pg_base::pg::error::check_status(fst, &feb)?;
        Ok(())
    }
}
pub unsafe fn sift_rs_granule_point_tag(
    v: *const CGranuleView,
    col: c_int,
    row: u16,
    tag_out: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut er = FromZeros::new_zeroed();
        sift_rs_exc_reader_open(v, col, &raw mut er)?;
        let er_ref = &mut er;
        let tag = sift_exc_reader_tag(er_ref, u32::from(row));
        sift_exc_reader_close(er_ref);
        *tag_out = tag;
        let _ = (sift_f2d_scope_alloc, sift_f2d_scope_free);
        Ok(())
    }
}
