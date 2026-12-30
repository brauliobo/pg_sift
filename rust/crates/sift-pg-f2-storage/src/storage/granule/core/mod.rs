use crate::f2::storage::abi::GranuleViewRef;
use crate::f2::storage::abi::base::{CColIn, CGranuleDesc, SIFT_GRANULE_ROWS};
use crate::f2::storage::abi::granule::{
    CChunk, CChunkRef, CExcHeader, CExcReader, CGranuleHeader, CGranuleView, CStrCell,
    CVariantExcEntry, SIFT_CENC_ALL_NULL, SIFT_CENC_DICT_CODE, SIFT_CENC_STR_FSST,
    SIFT_CHUNK_COMPRESSED, SIFT_CHUNK_ELEMS, SIFT_CHUNK_HAS_KINDS, SIFT_CHUNK_HAS_OVERFLOW,
    SIFT_CHUNK_OWN_RAW, SIFT_COL_TID_IDX, SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_STR,
    SIFT_DICT_KIND_ZSTD, SIFT_ENC_MASK, SIFT_ENC_PART_DICT, SIFT_EXC_KINDS_PACKED, SIFT_EXC_MASKED,
    SIFT_GRANULE_MAGIC, cc_cap32, exc_block_len, exc_entries, sift_chunk_close, sift_chunk_rank,
    sift_chunk_release_strs, sift_chunk_validity_len, sift_f2d_gran_chunk_f8_try,
    sift_f2d_gran_chunk_ints_try, sift_f2d_gran_chunk_open_try, sift_f2d_gran_chunk_strs_try,
    sift_f2d_gran_chunk_tids_head_try, sift_f2d_gran_part_dict_load_fn,
    sift_f2d_gran_part_dicts_of, sift_f2d_gran_xid_to_fxid,
};
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::granule::codes::{sift_granule_part_dict, sift_rs_cc_blob_u32};
use crate::f2::storage::granule::dec::{chunk_f8_sel_impl, chunk_ints_sel_impl, validity};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::crc32c;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::{FromZeros, zero_slice};
pub use sift_pg_col::host::types::CGranuleWideVisitFn;
#[inline]
fn column(chunks: &[CChunkRef], col: c_int) -> Result<&CChunkRef, sift_host::SiftError> {
    let columns = &chunks[1..];
    columns.get(col as usize).ok_or_else(|| {
        corrupt_err(format!(
            "sift: column {col} is past the {} columns of the granule",
            columns.len()
        ))
    })
}
#[inline]
fn exc_mask_of(h: *const CExcHeader, flags: u16) -> *const u64 {
    if flags & SIFT_EXC_MASKED != 0 {
        h.wrapping_add(1).cast()
    } else {
        ptr::null()
    }
}
#[inline]
fn exc_row_maybe(mask: &[u64], row: u32) -> bool {
    mask.is_empty()
        || mask
            .get((row >> 6) as usize)
            .is_some_and(|word| word & (1 << (row & 63)) != 0)
}
fn exc_seek<'a>(
    entries: &'a [CVariantExcEntry],
    cursor: &mut u32,
    mask: &[u64],
    row: u32,
) -> Option<&'a [CVariantExcEntry]> {
    if !exc_row_maybe(mask, row) {
        return None;
    }
    let n = entries.len().checked_sub(1)?;
    let (mut lo, mut hi, cur) = (0usize, n, *cursor as usize);
    if cur < n && u32::from(entries[cur].row_idx) < row {
        let mut step = 1usize;
        lo = cur + 1;
        while lo + step - 1 < n && u32::from(entries[lo + step - 1].row_idx) < row {
            lo += step;
            step <<= 1;
        }
        hi = n.min(lo + step);
    } else if cur < n {
        hi = cur + 1;
    }
    let pos = lo + entries[lo..hi].partition_point(|x| u32::from(x.row_idx) < row);
    *cursor = pos as u32;
    if pos >= n || u32::from(entries[pos].row_idx) != row {
        return None;
    }
    *cursor += 1;
    Some(&entries[pos..=pos + 1])
}
pub unsafe fn sift_exc_reader_tag(er: *mut CExcReader, row: u32) -> u8 {
    unsafe {
        let Some(er) = er.as_mut() else { return 0 };
        let mask = opt_slice(er.mask, SIFT_GRANULE_ROWS.div_ceil(64));
        let entries = opt_slice(er.entries, er.n_entries as usize + 1);
        exc_seek(entries, &mut er.cursor, mask, row).map_or(0, |pair| pair[0].reserved)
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
        let chunks = GranuleViewRef::from_ref(vr).chunk_refs();
        let want = opt_slice(want, chunks.len() - 1);
        for (c, (chunk, &wanted)) in chunks[1..].iter().zip(want).enumerate() {
            if !wanted {
                continue;
            }
            let enc = chunk.enc;
            if (enc & SIFT_ENC_PART_DICT) == 0 {
                continue;
            }
            let kind = match enc & SIFT_ENC_MASK {
                SIFT_CENC_DICT_CODE => SIFT_DICT_KIND_STR,
                SIFT_CENC_STR_FSST => SIFT_DICT_KIND_FSST,
                _ => SIFT_DICT_KIND_ZSTD,
            };
            let _ = sift_granule_part_dict(vr, c as i32, i32::from(kind));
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
        let chunks = opt_slice(
            rec.cast::<CGranuleHeader>().add(1).cast::<CChunkRef>(),
            usize::from(h.nchunks),
        );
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
unsafe fn decode_column<T: FromZeros + Copy + Default>(
    v: *const CGranuleView,
    col: c_int,
    out: *mut T,
    isnull: *mut bool,
    decode: impl FnOnce(&CChunk, &mut [T]) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: the caller supplies one output and null flag per chunk row.
    unsafe {
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, col + 1, &mut c)?;
        let n = c.nrows as usize;
        let count = c.nnonnull as usize;
        zero_slice(out, n);
        zero_slice(isnull, n);
        let out = opt_slice_mut(out, n);
        let result = decode(&c, &mut out[..count]);
        if result.is_ok() {
            validity(&c).expand_column(count, out, opt_slice_mut(isnull, n));
        }
        sift_chunk_close(&mut c);
        result
    }
}
pub unsafe fn sift_rs_granule_ints(
    v: *const CGranuleView,
    col: c_int,
    out: *mut i64,
    isnull: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        decode_column(v, col, out, isnull, |c, values| {
            sift_f2d_gran_chunk_ints_try(c, 0, c.nnonnull, values.as_mut_ptr())
        })
    }
}
pub unsafe fn sift_rs_granule_f8(
    v: *const CGranuleView,
    col: c_int,
    out: *mut f64,
    isnull: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        decode_column(v, col, out, isnull, |c, values| {
            sift_f2d_gran_chunk_f8_try(c, 0, c.nnonnull, values.as_mut_ptr())
        })
    }
}
unsafe fn point_decode_scalar<T: FromZeros + Copy + Default>(
    v: *const CGranuleView,
    col: c_int,
    rows: *const u16,
    nrows: u16,
    out: *mut T,
    isnull: *mut bool,
    decode: impl FnOnce(&CChunk, &[u32], &mut [T]) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: the selection and both disjoint outputs span nrows entries.
    unsafe {
        let mut c = CChunk::default();
        sift_f2d_gran_chunk_open_try(v, col + 1, &mut c)?;
        let n = usize::from(nrows);
        zero_slice(out, n);
        zero_slice(isnull, n);
        let result = validity(&c).decode_points(
            opt_slice(rows, n),
            opt_slice_mut(out, n),
            opt_slice_mut(isnull, n),
            |indices, values| decode(&c, indices, values),
        );
        sift_chunk_close(&mut c);
        result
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
        point_decode_scalar(v, col, rows, nrows, out, isnull, |c, idx, dst| {
            chunk_ints_sel_impl(c, idx.as_ptr(), idx.len() as i32, dst.as_mut_ptr())
        })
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
        point_decode_scalar(v, col, rows, nrows, out, isnull, |c, idx, dst| {
            chunk_f8_sel_impl(c, idx.as_ptr(), idx.len() as i32, dst.as_mut_ptr())
        })
    }
}
pub mod chunk_read;
pub use chunk_read as ext;
pub use chunk_read::*;
