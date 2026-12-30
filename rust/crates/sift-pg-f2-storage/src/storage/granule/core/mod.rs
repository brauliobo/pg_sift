use crate::f2::storage::abi::base::{CColIn, CGranuleDesc, SIFT_GRANULE_ROWS};
use crate::f2::storage::abi::granule::{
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
    sift_f2d_gran_part_dicts_of, sift_f2d_gran_xid_to_fxid,
};
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::granule::codes::{sift_granule_part_dict, sift_rs_cc_blob_u32};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::crc32c;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub use sift_pg_col::host::types::CGranuleWideVisitFn;
#[inline]
unsafe fn chunks_ptr(hdr: *const CGranuleHeader) -> *const CChunkRef {
    unsafe { hdr.add(1).cast::<CChunkRef>() }
}
#[inline]
fn check_col(v: &CGranuleView, col: c_int) -> Result<(), sift_host::SiftError> {
    let nchunks = c_int::from(unsafe { &*v.hdr }.nchunks);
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
    unsafe {
        if ((&*h).flags & SIFT_EXC_MASKED) != 0 {
            h.add(1).cast::<u64>()
        } else {
            ptr::null()
        }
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
    let words = unsafe { sift_pg_base::guard::opt_slice(mask, SIFT_GRANULE_ROWS.div_ceil(64)) };
    words[(row >> 6) as usize] & (1 << (row & 63)) != 0
}
fn exc_seek(er: &mut CExcReader, row: u32) -> *const CVariantExcEntry {
    unsafe {
        if er.entries.is_null() || er.n_entries == 0 || !exc_row_maybe(er.mask, row) {
            return ptr::null();
        }
        let n = er.n_entries as usize;
        let e = sift_pg_base::guard::opt_slice(er.entries, n);
        let (mut lo, mut hi, cur) = (0usize, n, er.cursor as usize);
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
        er.entries.add(pos)
    }
}
pub unsafe fn sift_exc_reader_tag(er: *mut CExcReader, row: u32) -> u8 {
    unsafe {
        if er.is_null() {
            return 0;
        }
        let e = exc_seek(&mut *er, row);
        e.as_ref().map_or(0, |e| e.reserved)
    }
}
pub unsafe fn sift_exc_reader_close(er: *mut CExcReader) {
    unsafe {
        if er.is_null() {
            return;
        }
        let err = &mut *er;
        if err.open {
            sift_chunk_close(&mut err.chunk);
        }
        *er = sift_pg_base::zero::FromZeros::new_zeroed();
    }
}
pub unsafe extern "C" fn sift_granule_prepare_dicts(v: *mut CGranuleView, want: *const bool) {
    unsafe {
        if v.is_null() || want.is_null() {
            return;
        }
        let vr = &mut *v;
        let nchunks = usize::from((&*vr.hdr).nchunks);
        let chunks = chunks_ptr(vr.hdr);
        for c in 1..nchunks {
            if !*want.add(c - 1) {
                continue;
            }
            let enc = (*chunks.add(c)).enc;
            if (enc & SIFT_ENC_PART_DICT) == 0 {
                continue;
            }
            let kind = match enc & SIFT_ENC_MASK {
                SIFT_CENC_DICT_CODE => SIFT_DICT_KIND_STR,
                SIFT_CENC_STR_FSST => SIFT_DICT_KIND_FSST,
                _ => SIFT_DICT_KIND_ZSTD,
            };
            let _ = sift_granule_part_dict(vr, (c - 1) as i32, i32::from(kind));
        }
        vr.dicts = sift_f2d_gran_part_dicts_of(vr.dict_part.cast());
        vr.load_dict = None;
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_xid_to_fxid(xid: u32) -> u64 {
    unsafe { sift_f2d_gran_xid_to_fxid(xid) }
}
pub unsafe extern "C" fn sift_colin_slice(c: *const CColIn, from: c_int) -> CColIn {
    unsafe {
        let (mut s, off) = (*c, from as isize);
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
            s._res0 = s._res0.cast::<*const c_char>().offset(off).cast();
        }
        if !s._res1.is_null() {
            s._res1 = s._res1.cast::<u32>().offset(off).cast();
        }
        s
    }
}
pub unsafe fn sift_rs_granule_open(
    rec: *const c_char,
    len: u32,
    desc: *const CGranuleDesc,
    out_view: *mut CGranuleView,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let hdr_base = core::mem::size_of::<CGranuleHeader>() as u32;
        if rec.is_null() || len < hdr_base {
            return Err(corrupt_err("A granule does not start with its header."));
        }
        let h = &*rec.cast::<CGranuleHeader>();
        let desc = desc.as_ref();
        if h.magic != SIFT_GRANULE_MAGIC
            || h.nrows == 0
            || usize::from(h.nrows) > SIFT_GRANULE_ROWS
            || h.nchunks == 0
            || desc.is_some_and(|d| h.nrows != d.nrows)
        {
            return Err(corrupt_err("A granule does not start with its header."));
        }
        let hdrlen = hdr_base + u32::from(h.nchunks) * (core::mem::size_of::<CChunkRef>() as u32);
        if hdrlen > len {
            return Err(corrupt_err(
                "The header or the chunk table of a granule does not match its checksum.",
            ));
        }
        if let Some(desc) = desc {
            let got = crc32c(sift_pg_base::guard::opt_slice(
                rec.cast::<u8>(),
                hdrlen as usize,
            ));
            if got != desc.crc32c {
                return Err(corrupt_err(
                    "The header or the chunk table of a granule does not match its checksum.",
                ));
            }
        }
        let chunks = sift_pg_base::guard::opt_slice(chunks_ptr(h), usize::from(h.nchunks));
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
        Ok(())
    }
}
pub unsafe fn sift_rs_granule_open_part(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    rec: *const c_char,
    len: u32,
    desc: *const CGranuleDesc,
    out_view: *mut CGranuleView,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        { sift_rs_granule_open(rec, len, desc, out_view) }?;
        let view = &mut *out_view;
        view.dict_rel = rel.cast();
        view.dict_part = part.cast();
        view.load_dict = sift_f2d_gran_part_dict_load_fn();
        Ok(())
    }
}
pub unsafe fn sift_rs_granule_tids_head(
    v: *const CGranuleView,
    w: c_int,
    out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, SIFT_COL_TID_IDX, &raw mut c)?;
        let cr = &mut c;
        let nrows = c_int::from((*(*v).hdr).nrows);
        let tst = sift_pg_base::host_result!(sift_f2d_gran_chunk_tids_head_try(cr, nrows, w, out));
        sift_chunk_close(cr);
        tst?;
        Ok(())
    }
}
pub unsafe fn sift_rs_granule_ints(
    v: *const CGranuleView,
    col: c_int,
    out: *mut i64,
    isnull: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, col + 1, &raw mut c)?;
        let cr = &mut c;
        let mut k = cr.nnonnull as usize;
        let ist = sift_f2d_gran_chunk_ints_try(cr, 0, cr.nnonnull, out);
        if ist.is_ok() {
            let out = opt_slice_mut(out, cr.nrows as usize);
            let isnull = opt_slice_mut(isnull, cr.nrows as usize);
            for i in (0..(cr.nrows as usize)).rev() {
                let valid = chunk_row_valid(cr, i as i32);
                isnull[i] = !valid;
                if valid {
                    k -= 1;
                    out[i] = out[k];
                } else {
                    out[i] = 0;
                }
            }
        }
        sift_chunk_close(cr);
        ist
    }
}
unsafe fn valid_ranks(
    c: &CChunk,
    rows: *const u16,
    nrows: usize,
    idx: &mut Vec<u32>,
    isnull: *mut bool,
) {
    unsafe {
        let mut word: c_int = 0;
        let mut rank: c_int = 0;
        let isnull = opt_slice_mut(isnull, nrows);
        for (j, &r) in opt_slice(rows, nrows).iter().enumerate() {
            let row = c_int::from(r);
            let nul = !chunk_row_valid(c, row);
            isnull[j] = nul;
            if !nul {
                let rk = sift_chunk_rank_advance(c, &mut word, &mut rank, row);
                idx.push(rk as u32);
            }
        }
    }
}
unsafe fn point_decode_scalar<T: Copy + Default>(
    v: *const CGranuleView,
    col: c_int,
    rows: *const u16,
    nrows: u16,
    out: &mut [T],
    isnull: *mut bool,
    sel_fn: impl FnOnce(&CChunk, *const u32, c_int, *mut T) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, col + 1, &raw mut c)?;
        let cr = &mut c;
        let nr = usize::from(nrows);
        let res = if nr == 1 {
            let (row, nul) = {
                let row = c_int::from(*rows);
                let nul = !chunk_row_valid(cr, row);
                *isnull = nul;
                (row, nul)
            };
            if nul {
                out[0] = T::default();
                Ok(())
            } else {
                let mut word: c_int = 0;
                let mut rank: c_int = 0;
                let rk = sift_chunk_rank_advance(cr, &mut word, &mut rank, row) as u32;
                let mut val = T::default();
                let r = sel_fn(cr, &rk, 1, &mut val);
                if r.is_ok() {
                    out[0] = val;
                }
                r
            }
        } else {
            let mut idx = Vec::with_capacity(nr);
            valid_ranks(cr, rows, nr, &mut idx, isnull);
            let mut vals = vec![T::default(); idx.len().max(1)];
            let r = sel_fn(cr, idx.as_ptr(), idx.len() as i32, vals.as_mut_ptr());
            if r.is_ok() {
                let mut k = 0usize;
                let isnull_s = sift_pg_base::guard::opt_slice(isnull, nr);
                for (&nul, dst) in isnull_s.iter().zip(out.iter_mut()) {
                    if nul {
                        *dst = T::default();
                    } else {
                        *dst = vals[k];
                        k += 1;
                    }
                }
            }
            r
        };
        sift_chunk_close(cr);
        res
    }
}
pub unsafe fn sift_rs_granule_point_ints(
    v: *const CGranuleView,
    col: c_int,
    rows: *const u16,
    nrows: u16,
    out: *mut i64,
    isnull: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        point_decode_scalar(
            v,
            col,
            rows,
            nrows,
            opt_slice_mut(out, usize::from(nrows)),
            isnull,
            |cr, idx, m, dst| sift_f2d_gran_chunk_ints_sel_try(cr, idx, m, dst),
        )
    }
}
pub unsafe fn sift_rs_granule_point_f8(
    v: *const CGranuleView,
    col: c_int,
    rows: *const u16,
    nrows: u16,
    out: *mut f64,
    isnull: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        point_decode_scalar(
            v,
            col,
            rows,
            nrows,
            opt_slice_mut(out, usize::from(nrows)),
            isnull,
            |cr, idx, m, dst| {
                sift_pg_base::host_result!(sift_f2d_gran_chunk_f8_sel_try(cr, idx, m, dst))
            },
        )
    }
}
pub unsafe fn sift_rs_granule_f8(
    v: *const CGranuleView,
    col: c_int,
    out: *mut f64,
    isnull: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, col + 1, &raw mut c)?;
        let cr = &mut c;
        let mut vals = vec![0.0f64; (cr.nnonnull as usize).max(1)];
        let res = sift_f2d_gran_chunk_f8_try(cr, 0, cr.nnonnull, vals.as_mut_ptr());
        if res.is_ok() {
            let out = opt_slice_mut(out, cr.nrows as usize);
            let isnull = opt_slice_mut(isnull, cr.nrows as usize);
            let mut k = 0usize;
            for i in 0..(cr.nrows as usize) {
                let valid = chunk_row_valid(cr, i as i32);
                isnull[i] = !valid;
                out[i] = if valid {
                    let val = vals[k];
                    k += 1;
                    val
                } else {
                    0.0
                };
            }
        }
        sift_chunk_close(cr);
        res
    }
}
pub mod chunk_read;
pub use chunk_read as ext;
pub use chunk_read::*;
