//! Format 2 granule chunk checker (replaces `src/host_pg/f2_check_pg_chunks.c`).

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use core::slice;

use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_ZONE_PROMO};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::f2_root::check_chunks::{
    check_f8_zone_values, check_fsst_integrity, check_int_zone_values, check_key_present_rows,
    check_list_len_body, check_zone_header_meta, chunk_val_class,
};
use sift_host::SiftError;

use crate::f2_storage::key_enc::{SiftKeyValC, sift_key_enc_tuple, sift_key_val_encodable};
use crate::f2_storage::key_marks::SiftKeyMarksC;
use crate::f2d_storage_ffi::abi::CVariantExcSummary;
use crate::f2d_storage_ffi::granule_abi::{
    CChunk, CChunkRef, CFsstChunk, CGranuleView, SIFT_CENC_ALL_NULL, SIFT_CENC_STR_FSST,
    SIFT_CHUNK_HAS_KINDS, SIFT_CHUNK_HAS_OVERFLOW, SIFT_FSST_CHECKPOINT_ROWS,
};
use crate::f2d_storage_ffi::granule_fsst_ffi::sift_fsst_chunk_close;
use crate::f2d_storage_ffi::hybrid_ops_ffi::CSiftZone;
use crate::f2d_storage_ffi::marks_ffi::CKeySpec;
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf};
use crate::guard::opt_slice;
use crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_chunk_close;
use crate::r3_f2_pc_ffi::pg_mcxt_reset;

use crate::f2::storage::abi::consts::SIFT_CENC_KEY_PRESENT;
use crate::f2::storage::abi::consts::SIFT_CENC_LIST_LEN;
use crate::f2::storage::abi::consts::SIFT_KEY_BYTES_MAX;

use crate::f2::storage::abi::granule_gp::CKeyPresentHdr;

use super::prims::{
    sift_f2s3_chk_array_layout_try, sift_f2s3_chk_chunk_decode_try, sift_f2s3_chk_chunk_open_try,
    sift_f2s3_chk_fsst_open_try, sift_f2s3_chk_key_val_try, sift_f2s3_chk_mcxt_switch,
    sift_f2s3_chk_visit_wide_try,
};

/// Rust-owned state for checking all chunks of a part's granules.
pub(super) struct ChunkCheckState {
    pub rel: *mut c_void,
    pub part_gen: u64,
    pub kinds: *const i32,
    pub ngranules: u32,
    pub zones: *const CSiftZone,
    pub tid_ends: *const u32,
    pub has_marks: bool,
    pub marks: SiftKeyMarksC,
    pub km_spec: CKeySpec,
    pub sort_cols: *const u16,
    pub exc: *const CVariantExcSummary,
    pub nexc: u32,
    pub exc_at: u32,
    pub read_wide: *mut c_void,
    pub col_cx: *mut c_void,
}

#[inline]
fn chunk_err(cc: &ChunkCheckState, g: u32, c: usize, detail: impl core::fmt::Display) -> SiftError {
    corrupt_err(format!(
        "Part {}: column {c} of granule {g}: {detail}.",
        cc.part_gen
    ))
}

#[inline]
unsafe fn granule_tid_end(rec: *const core::ffi::c_char) -> u32 {
    // SAFETY: `SiftGranuleHeader` (16 bytes) is immediately followed by `chunks[0]` (`SIFT_COL_TID_IDX`).
    let tid_ref = unsafe { &*rec.add(16).cast::<CChunkRef>() };
    tid_ref.off.wrapping_add(tid_ref.len)
}

#[inline]
unsafe fn key_marks_lo(km: &SiftKeyMarksC, g: u32) -> &[u8] {
    let kb = km.key_bytes as usize;
    let stride = kb * if km.has_hi { 2 } else { 1 };
    // SAFETY: `km.base` covers `ngranules * stride` bytes.
    unsafe { slice::from_raw_parts(km.base.add((g as usize) * stride), kb) }
}

#[inline]
unsafe fn key_marks_hi(km: &SiftKeyMarksC, g: u32) -> &[u8] {
    let kb = km.key_bytes as usize;
    let stride = kb * 2;
    // SAFETY: `km.has_hi` is true and `km.base` covers `ngranules * stride` bytes.
    unsafe { slice::from_raw_parts(km.base.add((g as usize) * stride + kb), kb) }
}

unsafe fn check_fsst(
    cc: &ChunkCheckState,
    g: u32,
    c: usize,
    ck: &CChunk,
    lens: *const u32,
) -> Result<(), SiftError> {
    // SAFETY: `CFsstChunk` is POD.
    let mut f: CFsstChunk = unsafe { zeroed() };
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2s3_chk_fsst_open_try` uses `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2s3_chk_fsst_open_try(ck, &mut f, &mut ok, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if !ok {
        return Err(chunk_err(
            cc,
            g,
            c,
            "the symbol table of its strings is damaged",
        ));
    }
    let nn = usize::try_from(ck.nnonnull).unwrap_or(0);
    let ncp = if nn == 0 {
        0
    } else {
        nn.div_ceil(SIFT_FSST_CHECKPOINT_ROWS as usize)
    };
    // SAFETY: `f.checkpoint`, `f.off`, and `lens` are valid for their respective lengths.
    let (cp_sl, off_sl, len_sl) = unsafe {
        (
            opt_slice(f.checkpoint, ncp),
            opt_slice(f.off, nn + 1),
            opt_slice(lens, nn),
        )
    };
    let cp_opt = if f.checkpoint.is_null() {
        None
    } else {
        Some(cp_sl)
    };
    let fsst_res = check_fsst_integrity(
        nn,
        SIFT_FSST_CHECKPOINT_ROWS as usize,
        cp_opt,
        off_sl,
        len_sl,
        f.raw_bytes,
    );
    let raw_bytes = f.raw_bytes;
    // SAFETY: releases FSST buffers allocated by `sift_fsst_chunk_open`.
    unsafe { sift_fsst_chunk_close((&raw mut f).cast()) };
    if let Err((rc, detail)) = fsst_res {
        if rc == 1 {
            return Err(chunk_err(
                cc,
                g,
                c,
                format!("the checkpoint of string {detail} is not where the coded lengths put it"),
            ));
        }
        return Err(chunk_err(
            cc,
            g,
            c,
            format!("its strings decode to {detail} bytes and it records {raw_bytes}"),
        ));
    }
    Ok(())
}

unsafe fn check_list_len(
    cc: &ChunkCheckState,
    v: &CGranuleView,
    g: u32,
    c: usize,
    ck: &CChunk,
) -> Result<(), SiftError> {
    // SAFETY: `CSiftArrayLayout` is POD.
    let mut layout: CSiftArrayLayout = unsafe { zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2s3_chk_array_layout_try` uses `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2s3_chk_array_layout_try(v, c as c_int, &mut layout, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let nrows = u32::try_from(ck.nrows).unwrap_or(0);
    let nblocks = (nrows as usize).div_ceil(64);
    // SAFETY: `ck.body` holds `ck.body_len` bytes; `block_elem_off` holds `nblocks + 1` u32s.
    let (body, boff) = unsafe {
        (
            opt_slice(ck.body.cast::<u8>(), ck.body_len as usize),
            opt_slice(layout.block_elem_off, nblocks + 1),
        )
    };
    let rc = check_list_len_body(nrows, body, layout.n_elems, SIFT_GRANULE_ROWS as u32, boff);
    if rc == 1 {
        return Err(chunk_err(
            cc,
            g,
            c,
            "its lengths of arrays are shorter than their blocks",
        ));
    }
    if rc == 2 {
        return Err(chunk_err(
            cc,
            g,
            c,
            "the lengths of its arrays do not add up to the blocks and the total it records",
        ));
    }
    Ok(())
}

unsafe fn check_key_rows(
    cc: &ChunkCheckState,
    g: u32,
    c: usize,
    ck: &CChunk,
) -> Result<(), SiftError> {
    let h_ptr = ck._f56.cast::<CKeyPresentHdr>();
    if h_ptr.is_null() {
        return Ok(());
    }
    // SAFETY: `h_ptr` points to a valid `SiftKeyPresentHdr` followed by payload bytes.
    let h = unsafe { *h_ptr };
    let nrows = u32::try_from(ck.nrows).unwrap_or(0);
    let body_bytes = if h.mode == 0 || h.mode == 1 {
        (h.count as usize) * 2
    } else {
        (nrows as usize).div_ceil(8)
    };
    // SAFETY: payload immediately follows `SiftKeyPresentHdr`.
    let body = unsafe { opt_slice(h_ptr.add(1).cast::<u8>(), body_bytes) };
    if let Err((rc, n)) = check_key_present_rows(nrows, h.mode, h.count, h.npresent, body) {
        if rc == 1 {
            return Err(chunk_err(
                cc,
                g,
                c,
                format!("its rows of a key name a row past its {}", ck.nrows),
            ));
        }
        return Err(chunk_err(
            cc,
            g,
            c,
            format!(
                "its rows of a key are {n} and its header counts {}",
                h.npresent
            ),
        ));
    }
    Ok(())
}

unsafe fn check_exceptions(
    cc: &ChunkCheckState,
    g: u32,
    c: usize,
    ck: &CChunk,
) -> Result<(), SiftError> {
    let mut listed = 0u32;
    if !cc.exc.is_null() {
        let mut i = cc.exc_at;
        while i < cc.nexc {
            // SAFETY: `i < cc.nexc` within `cc.exc`.
            let ex = unsafe { *cc.exc.add(i as usize) };
            if ex.granule != g {
                break;
            }
            if ex.col as usize == c {
                listed = ex.n_entries;
                break;
            }
            i += 1;
        }
    }
    // SAFETY: `ck.exc` is null or points to a valid `CExcHeader`; `ck.ref_` is non-null.
    let (held, flags) = unsafe {
        let h = if ck.exc.is_null() {
            0u32
        } else {
            (*ck.exc).n_entries as u32
        };
        (h, (*ck.ref_).flags)
    };
    let flag_zero = (flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) == 0;
    if listed != held || (held == 0) != flag_zero {
        return Err(chunk_err(
            cc,
            g,
            c,
            format!("it holds {held} exceptions and the part lists {listed}"),
        ));
    }
    Ok(())
}

unsafe fn check_zone(
    cc: &ChunkCheckState,
    g: u32,
    c: usize,
    ck: &CChunk,
    ints: *const i64,
    f8s: *const f64,
) -> Result<(), SiftError> {
    // SAFETY: `cc.zones` holds `ncols * ngranules` entries; `ck.ref_` is valid.
    let (z, ref_enc) = unsafe {
        (
            *cc.zones.add(c * (cc.ngranules as usize) + (g as usize)),
            (*ck.ref_).enc,
        )
    };
    let rc = check_zone_header_meta(
        z.nnull,
        z.flags,
        ref_enc,
        u32::try_from(ck.nrows).unwrap_or(0),
        u32::try_from(ck.nnonnull).unwrap_or(0),
    );
    if rc == 1 {
        return Err(chunk_err(
            cc,
            g,
            c,
            format!(
                "its zone counts {} nulls and it holds {}",
                z.nnull,
                ck.nrows - ck.nnonnull
            ),
        ));
    }
    if rc == 2 {
        return Err(chunk_err(
            cc,
            g,
            c,
            "its zone says another presence of its key than it does",
        ));
    }
    if (z.flags & SIFT_ZONE_PROMO) != 0 {
        return Ok(());
    }
    // SAFETY: `c < ncols` in `cc.kinds`.
    let kind = unsafe { *cc.kinds.add(c) };
    let nn = usize::try_from(ck.nnonnull).unwrap_or(0);
    if kind == SIFT_CELL_INT as i32 && !ints.is_null() && ck.enc != SIFT_CENC_KEY_PRESENT {
        // SAFETY: `ints` holds `nn` decoded `i64`s.
        let vals = unsafe { opt_slice(ints, nn) };
        if !check_int_zone_values(z.flags, z.lo_bits as i64, z.hi_bits as i64, vals) {
            return Err(chunk_err(
                cc,
                g,
                c,
                "its zone is not the range of its values",
            ));
        }
    } else if kind == SIFT_CELL_F8 as i32 && (!f8s.is_null() || ck.enc == SIFT_CENC_ALL_NULL) {
        // SAFETY: `f8s` holds `nn` decoded `f64`s (or empty when null).
        let vals = unsafe { opt_slice(f8s, nn) };
        let zmin = f64::from_bits(z.lo_bits);
        let zmax = f64::from_bits(z.hi_bits);
        if !check_f8_zone_values(z.flags, zmin, zmax, vals) {
            return Err(chunk_err(
                cc,
                g,
                c,
                "its zone is not the range of its doubles",
            ));
        }
    }
    Ok(())
}

unsafe fn check_column(
    cc: &ChunkCheckState,
    v: &CGranuleView,
    g: u32,
    c: usize,
) -> Result<(), SiftError> {
    // SAFETY: `CChunk` is POD.
    let mut ck: CChunk = unsafe { zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2s3_chk_chunk_open_try` uses `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2s3_chk_chunk_open_try(v, (c + 1) as c_int, &mut ck, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let res = (|| -> Result<(), SiftError> {
        let vc = chunk_val_class(ck.enc);
        if vc == 0 {
            return Err(chunk_err(
                cc,
                g,
                c,
                format!("its encoding {} is none a column is kept in", ck.enc),
            ));
        }
        let mut ints = ptr::null_mut();
        let mut f8s = ptr::null_mut();
        let mut lens = ptr::null_mut();
        // SAFETY: `sift_f2s3_chk_chunk_decode_try` uses `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_f2s3_chk_chunk_decode_try(
                &ck,
                vc as c_int,
                &mut ints,
                &mut f8s,
                &mut lens,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if vc == 3 && ck.enc == SIFT_CENC_STR_FSST {
            // SAFETY: `lens` holds `ck.nnonnull` decoded string lengths.
            unsafe { check_fsst(cc, g, c, &ck, lens)? };
        }
        if ck.enc == SIFT_CENC_LIST_LEN {
            // SAFETY: `v` and `ck` are valid.
            unsafe { check_list_len(cc, v, g, c, &ck)? };
        }
        // SAFETY: `ck` is open.
        unsafe {
            check_key_rows(cc, g, c, &ck)?;
            check_exceptions(cc, g, c, &ck)?;
            if !cc.zones.is_null() {
                check_zone(cc, g, c, &ck, ints, f8s)?;
            }
            if !cc.read_wide.is_null() && !ck.exc.is_null() {
                let st = sift_f2s3_chk_visit_wide_try(
                    cc.rel,
                    cc.read_wide,
                    v,
                    c as c_int,
                    ck.nrows,
                    &mut eb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
            }
        }
        Ok(())
    })();
    // SAFETY: releases chunk-owned buffers.
    unsafe { sift_chunk_close((&raw mut ck).cast()) };
    res
}

unsafe fn row_mark(
    cc: &ChunkCheckState,
    v: &CGranuleView,
    row: u16,
    out: &mut [u8; SIFT_KEY_BYTES_MAX],
) -> Result<(), SiftError> {
    let nk = cc.km_spec.ncols as usize;
    let mut kvs = [SiftKeyValC {
        isnull: true,
        i: 0,
        f: 0.0,
        p: ptr::null(),
        len: 0,
    }; 4];
    let mut eb = SiftErrBuf::zeroed();
    for (k, kv_slot) in kvs.iter_mut().enumerate().take(nk) {
        // SAFETY: `cc.sort_cols` holds `nk` indices, each `< ncols`.
        let col = unsafe { *cc.sort_cols.add(k) } as usize;
        // SAFETY: `cc.kinds` holds `ncols` entries.
        let kind = unsafe { *cc.kinds.add(col) };
        // SAFETY: `sift_f2s3_chk_key_val_try` uses `SIFT_HOST_TRY`.
        let st = unsafe { sift_f2s3_chk_key_val_try(v, col as c_int, kind, row, kv_slot, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: `cc.km_spec.cols[k]` and `kv_slot` are valid.
        let ok = unsafe { sift_key_val_encodable((&raw const cc.km_spec.cols[k]).cast(), kv_slot) };
        if !ok {
            return Err(corrupt_err(format!(
                "Part {}: row {row} of a granule holds a value of key column {k} its kind cannot have.",
                cc.part_gen
            )));
        }
    }
    let mut cut = false;
    // SAFETY: `cc.km_spec`, `kvs`, and `out` are valid.
    unsafe {
        let _ = sift_key_enc_tuple(
            (&raw const cc.km_spec).cast(),
            kvs.as_ptr(),
            nk as c_int,
            out.as_mut_ptr(),
            &mut cut,
        );
    }
    Ok(())
}

/// Validates every column chunk, key mark, and TID offset of granule `g`.
pub(super) unsafe fn check_chunks(
    cc: &mut ChunkCheckState,
    v: &CGranuleView,
    g: u32,
) -> Result<(), SiftError> {
    if !cc.tid_ends.is_null() {
        // SAFETY: `g < ngranules` in `cc.tid_ends`; `v.rec` holds granule header.
        let expected = unsafe { *cc.tid_ends.add(g as usize) };
        // SAFETY: `v.rec` points to a valid granule record.
        let actual = unsafe { granule_tid_end(v.rec) };
        if expected != actual {
            return Err(corrupt_err(format!(
                "Part {}: the addresses of granule {g} end at byte {actual} and SEC_TID_OFFSETS says {expected}.",
                cc.part_gen
            )));
        }
    }
    // SAFETY: `v.hdr` is valid.
    let (nrows, nchunks) = unsafe { ((*v.hdr).nrows, (*v.hdr).nchunks) };
    if cc.has_marks && nrows > 0 {
        let mut lo = [0u8; SIFT_KEY_BYTES_MAX];
        let mut hi = [0u8; SIFT_KEY_BYTES_MAX];
        // SAFETY: `v` is valid.
        unsafe {
            row_mark(cc, v, 0, &mut lo)?;
            row_mark(cc, v, nrows - 1, &mut hi)?;
        }
        let kb = cc.marks.key_bytes as usize;
        // SAFETY: `cc.marks` is valid for `g < ngranules`.
        let lo_ref = unsafe { key_marks_lo(&cc.marks, g) };
        let hi_bad = cc.marks.has_hi && {
            // SAFETY: `cc.marks.has_hi` is true.
            hi[..kb] != *unsafe { key_marks_hi(&cc.marks, g) }
        };
        if lo[..kb] != *lo_ref || hi_bad {
            return Err(corrupt_err(format!(
                "Part {}: the key marks of granule {g} are not the keys of its first and its last row.",
                cc.part_gen
            )));
        }
    }
    if !cc.exc.is_null() {
        while cc.exc_at < cc.nexc {
            // SAFETY: `cc.exc_at < cc.nexc`.
            if unsafe { (*cc.exc.add(cc.exc_at as usize)).granule } >= g {
                break;
            }
            cc.exc_at += 1;
        }
    }
    for c in 0..(nchunks as usize).saturating_sub(1) {
        // SAFETY: switches into `cc.col_cx`, restores and resets on every exit.
        let old = unsafe { sift_f2s3_chk_mcxt_switch(cc.col_cx) };
        // SAFETY: `cc`, `v` are valid.
        let res = unsafe { check_column(cc, v, g, c) };
        // SAFETY: restores caller context and resets per-column context.
        unsafe {
            sift_f2s3_chk_mcxt_switch(old);
            pg_mcxt_reset(cc.col_cx);
        }
        res?;
    }
    Ok(())
}
