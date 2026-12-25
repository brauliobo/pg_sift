//! Submodule `chunks` of `granule_dec_ffi`.

use super::*;

pub(crate) fn chunk_close_impl(c: &mut CChunk) {
    // SAFETY: pointers in `c` were allocated by `scope_alloc` when corresponding `OWN_*` bit is set.
    unsafe {
        if (c.owned & SIFT_CHUNK_OWN_EXC) != 0 {
            scope_free(c.exc.cast_mut().cast());
        }
        if (c.owned & SIFT_CHUNK_OWN_VALID) != 0 {
            scope_free(c.validity.cast_mut().cast());
        }
        if (c.owned & SIFT_CHUNK_OWN_RAW) != 0 {
            scope_free(chunk_raw(c).cast_mut().cast());
        }
    }
    c.owned = 0;
}

#[inline]
fn strs_borrow_raw(c: &CChunk) -> bool {
    matches!(
        c.enc,
        SIFT_CENC_STR_INLINE
            | SIFT_CENC_STR_VIEW
            | SIFT_CENC_UUID16
            | SIFT_CENC_NUM128
            | SIFT_CENC_INTERVAL16
            | SIFT_CENC_STR_PROMO
    )
}

pub(crate) fn chunk_release_strs_impl(c: &mut CChunk) {
    if strs_borrow_raw(c) {
        c.owned &= !SIFT_CHUNK_OWN_RAW;
    }
    chunk_close_impl(c);
}

pub(crate) fn chunk_rank_advance_impl(
    c: &CChunk,
    cur_word: &mut c_int,
    cur_rank: &mut c_int,
    target_row: c_int,
) -> c_int {
    // SAFETY: `c.ref_` is valid for an opened chunk.
    let rf = unsafe { &*c.ref_ };
    if (rf.flags & SIFT_CHUNK_ALL_NULL) != 0 {
        return 0;
    }
    if c.validity.is_null() {
        return target_row;
    }
    let tw = target_row >> 6;
    let rem = target_row & 63;
    if *cur_word > tw {
        *cur_word = 0;
        *cur_rank = 0;
    }
    while *cur_word < tw {
        let mut w = 0u64;
        // SAFETY: `*cur_word < tw` so 8 bytes are within `c.validity`.
        unsafe {
            ptr::copy_nonoverlapping(
                c.validity.add((*cur_word as usize) * 8),
                (&mut w as *mut u64).cast::<u8>(),
                8,
            );
        }
        *cur_rank += w.count_ones() as c_int;
        *cur_word += 1;
    }
    if rem == 0 {
        return *cur_rank;
    }
    let mut tail = 0u64;
    let nbytes = ((c.nrows + 7) >> 3) as usize;
    let avail = nbytes.saturating_sub((tw as usize) * 8).min(8);
    if avail > 0 {
        // SAFETY: `avail` bytes starting at `tw * 8` lie inside `c.validity`.
        unsafe {
            ptr::copy_nonoverlapping(
                c.validity.add((tw as usize) * 8),
                (&mut tail as *mut u64).cast::<u8>(),
                avail,
            );
        }
    }
    *cur_rank + (tail & ((1u64 << rem) - 1)).count_ones() as c_int
}

pub(crate) fn chunk_rank_impl(c: &CChunk, row: c_int) -> c_int {
    let mut w = 0;
    let mut r = 0;
    chunk_rank_advance_impl(c, &mut w, &mut r, row)
}

pub(super) fn chunk_validity_len_impl(rf: &CChunkRef, nrows: c_int) -> Result<u32, SiftError> {
    if (rf.flags & (SIFT_CHUNK_ALL_VALID | SIFT_CHUNK_ALL_NULL)) != 0 {
        return Ok(0);
    }
    check_validity_ref(rf, nrows)?;
    if (rf.enc & SIFT_ENC_NULL_SPARSE) != 0 {
        return Ok(maxalign(2 + 2 * (nrows as u32 - rf.nnonnull) as usize) as u32);
    }
    if (rf.enc & SIFT_ENC_NONNULL_SPARSE) != 0 {
        return Ok(maxalign(2 + 2 * rf.nnonnull as usize) as u32);
    }
    Ok(maxalign(((nrows + 7) / 8) as usize) as u32)
}

fn rows_of_bitmap(bm: *const u8, nrows: c_int, out: *mut u16, cap: u16) -> u16 {
    let mut n: u16 = 0;
    let mut tmp = [0u16; SIFT_VEC_LEN + SIFT_SEL_SLACK];
    let mut words = [0u64; SIFT_VEC_WORDS];
    let mut base = 0;
    while base < nrows {
        let chunk = (nrows - base).min(SIFT_VEC_LEN as c_int) as u16;
        let nw = ((chunk as usize) + 63) >> 6;
        words[nw - 1] = 0;
        let copy_bytes = ((chunk as usize) + 7) >> 3;
        // SAFETY: `bm` has `ceil(nrows / 8)` bytes and `base` is a multiple of 2048.
        unsafe {
            ptr::copy_nonoverlapping(
                bm.add((base >> 3) as usize),
                words.as_mut_ptr().cast::<u8>(),
                copy_bytes,
            );
        }
        if (chunk & 63) != 0 {
            words[nw - 1] &= (1u64 << (chunk & 63)) - 1;
        }
        // SAFETY: `tmp` has `SIFT_VEC_LEN + SIFT_SEL_SLACK` slots, `words` has `SIFT_VEC_WORDS`.
        let cnt = unsafe { sift_r3_mask_to_sel16(tmp.as_mut_ptr(), words.as_ptr(), chunk) };
        if cnt > cap.saturating_sub(n) {
            return cap + 1;
        }
        for &t in &tmp[..cnt as usize] {
            // SAFETY: `n < cap`.
            unsafe { *out.add(n as usize) = (base as u16) + t };
            n += 1;
        }
        base += SIFT_VEC_LEN as c_int;
    }
    n
}

pub(super) fn chunk_nonnull_rows_impl(
    rf: &CChunkRef,
    p: *const c_char,
    len: u32,
    nrows: c_int,
    out: *mut u16,
    cap: u16,
) -> Result<u16, SiftError> {
    if (rf.flags & SIFT_CHUNK_ALL_NULL) != 0 {
        return Ok(0);
    }
    if (rf.flags & SIFT_CHUNK_ALL_VALID) != 0 {
        if nrows > cap as c_int {
            return Ok(cap + 1);
        }
        for r in 0..nrows as usize {
            // SAFETY: `r < nrows <= cap`.
            unsafe { *out.add(r) = r as u16 };
        }
        return Ok(nrows as u16);
    }
    if rf.nnonnull > cap as u32 {
        return Ok(cap + 1);
    }
    let vlen = chunk_validity_len_impl(rf, nrows)?;
    if len < vlen {
        return Err(corrupt_err(
            "sift: the validity of a chunk is shorter than its rows say",
        ));
    }
    if (rf.enc & (SIFT_ENC_NULL_SPARSE | SIFT_ENC_NONNULL_SPARSE)) != 0 {
        check_row_list(rf, p.cast::<u8>(), nrows)?;
    }
    if (rf.enc & SIFT_ENC_NONNULL_SPARSE) != 0 {
        // SAFETY: `2 + 2 * rf.nnonnull <= vlen <= len` and `rf.nnonnull <= cap`.
        unsafe {
            ptr::copy_nonoverlapping(
                p.cast::<u8>().add(2),
                out.cast::<u8>(),
                2 * rf.nnonnull as usize,
            );
        }
        return Ok(rf.nnonnull as u16);
    }
    if (rf.enc & SIFT_ENC_NULL_SPARSE) != 0 {
        let nnull = nrows - rf.nnonnull as c_int;
        let mut i = 0;
        let mut n: u16 = 0;
        for r in 0..nrows {
            let null_row = if i < nnull {
                let mut rb = [0u8; 2];
                // SAFETY: `2 + 2 * i + 2 <= vlen <= len`.
                unsafe {
                    ptr::copy_nonoverlapping(
                        p.cast::<u8>().add(2 + 2 * i as usize),
                        rb.as_mut_ptr(),
                        2,
                    )
                };
                u16::from_ne_bytes(rb) as c_int
            } else {
                nrows
            };
            if null_row == r {
                i += 1;
            } else {
                // SAFETY: `n < rf.nnonnull <= cap`.
                unsafe { *out.add(n as usize) = r as u16 };
                n += 1;
            }
        }
        return Ok(n);
    }
    Ok(rows_of_bitmap(p.cast::<u8>(), nrows, out, cap))
}

pub(super) fn checked_non_elem_chunk_ref<'a>(
    v: &'a CGranuleView,
    col: c_int,
    oob_msg: &str,
    elem_msg: &str,
) -> Result<&'a CChunkRef, SiftError> {
    // SAFETY: `v.hdr` is valid.
    let hdr = unsafe { &*v.hdr };
    if col < 0 || col + 1 >= hdr.nchunks as c_int {
        return Err(corrupt_err(oob_msg.to_owned()));
    }
    // SAFETY: `col + 1 < hdr.nchunks`.
    let rf = unsafe { &*view_hdr_chunks(v).add((col + 1) as usize) };
    if (rf.flags & SIFT_CHUNK_ELEMS) != 0 {
        return Err(corrupt_err(elem_msg.to_owned()));
    }
    Ok(rf)
}

pub(crate) fn granule_nonnull_rows_impl(
    v: &CGranuleView,
    col: c_int,
    out: *mut u16,
    cap: u16,
) -> Result<u16, SiftError> {
    let rf = checked_non_elem_chunk_ref(
        v,
        col,
        &format!("sift: column {col} is not in the granule"),
        &format!("sift: column {col} holds elements, which have no row of their own"),
    )?;
    // SAFETY: `v.hdr` is valid.
    let hdr = unsafe { &*v.hdr };
    if (rf.flags & SIFT_CHUNK_COMPRESSED) == 0 {
        // SAFETY: `col + 1 < hdr.nchunks`.
        let p = unsafe { chunk_ptr_checked(v, col + 1)? };
        return chunk_nonnull_rows_impl(rf, p, rf.len, hdr.nrows as c_int, out, cap);
    }
    let mut c = chunk_zeroed();
    chunk_open_impl(v, col + 1, &mut c)?;
    let res = if (rf.flags & (SIFT_CHUNK_ALL_VALID | SIFT_CHUNK_ALL_NULL)) != 0 {
        chunk_nonnull_rows_impl(rf, ptr::null(), 0, c.nrows, out, cap)
    } else if c.nnonnull > cap as c_int {
        Ok(cap + 1)
    } else {
        Ok(rows_of_bitmap(c.validity, c.nrows, out, cap))
    };
    chunk_close_impl(&mut c);
    res
}

pub(crate) fn chunk_exc_mask_impl(c: &CChunk) -> Result<*const u64, SiftError> {
    // SAFETY: caller ensures `c.exc` is non-null.
    let h = unsafe { &*c.exc };
    if (h.flags & SIFT_EXC_MASKED) != 0 {
        // SAFETY: mask immediately follows `CExcHeader`.
        return Ok(unsafe { (h as *const CExcHeader).add(1).cast::<u64>() });
    }
    let mask = scope_alloc_t::<u64>(SIFT_EXC_MASK_WORDS, true)?;
    // SAFETY: entries immediately follow `CExcHeader` when unmasked.
    let entries = unsafe { (h as *const CExcHeader).add(1).cast::<CVariantExcEntry>() };
    for i in 0..h.n_entries as usize {
        // SAFETY: `i < h.n_entries` and `row_idx < 8192`.
        let row = unsafe { (*entries.add(i)).row_idx as usize };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *mask.add(row >> 6) |= 1u64 << (row & 63) };
    }
    Ok(mask.cast_const())
}

pub(super) fn unsupported_enc(enc: u16) -> SiftError {
    unsupported_err(
        format!("sift: chunk encoding {enc} is not supported by this build"),
        "Upgrade pg_sift, or REINDEX the index with this version.",
    )
}

pub(super) fn values_hold(c: &CChunk, k0: i64, k1: i64) -> Result<c_int, SiftError> {
    if k0 < 0 || k1 < k0 || k1 > c.nnonnull as i64 {
        return Err(corrupt_err(format!(
            "sift: values [{k0}, {k1}) are read of a chunk that holds {}",
            c.nnonnull
        )));
    }
    Ok((k1 - k0) as c_int)
}

pub(crate) fn cc_blob_open_impl(
    p: *const c_char,
    avail: u32,
    nvals: u32,
    whole: Option<&mut u32>,
) -> Result<*mut c_void, SiftError> {
    let len = blob_len(p, avail, "a codec blob")?;
    if let Some(w) = whole {
        *w = 8 + maxalign(len as usize) as u32;
    }
    let mut cc: *mut c_void = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: `p + 8` has `len` bytes verified by `blob_len`.
        unsafe { sift_r3_cc_open_rows_try(p.cast::<u8>().add(8), len as usize, nvals, &mut cc, eb) }
    })?;
    Ok(cc)
}

pub(crate) fn cc_blob_open_stack<'a>(
    p: *const c_char,
    avail: u32,
    nvals: u32,
) -> Result<sift_codec::CcChunk<'a>, SiftError> {
    let len = blob_len(p, avail, "a coded chunk")? as usize;
    // SAFETY: `blob_len` verified `8 + len <= avail`.
    let raw = unsafe { slice::from_raw_parts(p.cast::<u8>().add(8), len) };
    let chunk = sift_codec::CcChunk::open(raw, false, &crate::c_host::CAbiHost)?;
    if chunk.nrows() != nvals {
        return Err(corrupt_err(format!(
            "sift: chunk holds {} values, expected {}",
            chunk.nrows(),
            nvals
        )));
    }
    Ok(chunk)
}

fn chunk_cc_open_stack<'a>(c: &'a CChunk) -> Result<Option<sift_codec::CcChunk<'a>>, SiftError> {
    if chunk_framed(c) {
        return Ok(None);
    }
    let skip: u32 = match c.enc {
        SIFT_CENC_INT_FOR | SIFT_CENC_INT_DELTA | SIFT_CENC_RLE => 0,
        SIFT_CENC_NUM64 => 8,
        SIFT_CENC_LIST_LEN => 8 + maxalign((((c.nrows + 63) / 64 + 1) as usize) * 4) as u32,
        _ => return Ok(None),
    };
    body_holds(c, skip as u64)?;
    // SAFETY: `skip <= c.body_len`.
    let cc = cc_blob_open_stack(
        unsafe { c.body.add(skip as usize) },
        c.body_len - skip,
        c.nnonnull as u32,
    )?;
    Ok(Some(cc))
}

pub(crate) fn chunk_cc_open_impl(c: &CChunk) -> Result<*mut c_void, SiftError> {
    if chunk_framed(c) {
        return Ok(ptr::null_mut());
    }
    let skip: u32 = match c.enc {
        SIFT_CENC_INT_FOR | SIFT_CENC_INT_DELTA | SIFT_CENC_RLE => 0,
        SIFT_CENC_NUM64 => 8,
        SIFT_CENC_LIST_LEN => 8 + maxalign((((c.nrows + 63) / 64 + 1) as usize) * 4) as u32,
        _ => return Ok(ptr::null_mut()),
    };
    body_holds(c, skip as u64)?;
    // SAFETY: `skip <= c.body_len`.
    cc_blob_open_impl(
        unsafe { c.body.add(skip as usize) },
        c.body_len - skip,
        c.nnonnull as u32,
        None,
    )
}

pub(crate) fn chunk_ints_impl(
    c: &CChunk,
    k0: c_int,
    k1: c_int,
    out: *mut i64,
) -> Result<(), SiftError> {
    let n = values_hold(c, k0 as i64, k1 as i64)?;
    match c.enc {
        SIFT_CENC_ALL_NULL => Ok(()),
        SIFT_CENC_KEY_PRESENT => {
            for i in 0..n as usize {
                // SAFETY: `out` has `n` slots.
                unsafe { *out.add(i) = 1 };
            }
            Ok(())
        }
        SIFT_CENC_INT_CONST => {
            body_holds(c, 8)?;
            let mut vb = [0u8; 8];
            // SAFETY: `c.body` has at least 8 bytes.
            unsafe { ptr::copy_nonoverlapping(c.body.cast::<u8>(), vb.as_mut_ptr(), 8) };
            let v = i64::from_ne_bytes(vb);
            for i in 0..n as usize {
                // SAFETY: `out` has `n` slots.
                unsafe { *out.add(i) = v };
            }
            Ok(())
        }
        SIFT_CENC_INT_FOR | SIFT_CENC_INT_DELTA | SIFT_CENC_RLE => {
            if chunk_framed(c) {
                crate::guard::host_try(|eb| {
                    // SAFETY: `sift_rs_frames_ints` is a pure Rust FFI function.
                    unsafe { sift_rs_frames_ints(c, k0, k1, out, eb) }
                })?;
                Ok(())
            } else {
                cc_blob_ints_impl(c.body, c.body_len, c.nnonnull as u32, k0, k1, out)
            }
        }
        SIFT_CENC_NUM64 => {
            body_holds(c, 8)?;
            // SAFETY: `c.body_len >= 8`.
            cc_blob_ints_impl(
                unsafe { c.body.add(8) },
                c.body_len - 8,
                c.nnonnull as u32,
                k0,
                k1,
                out,
            )
        }
        SIFT_CENC_BOOL_BITS => {
            body_holds(c, (k1 as u64).div_ceil(8))?;
            for i in 0..n as usize {
                let bit = k0 as usize + i;
                // SAFETY: `bit / 8 < c.body_len` and `out` has `n` slots.
                unsafe {
                    let b = *c.body.cast::<u8>().add(bit >> 3);
                    *out.add(i) = ((b >> (bit & 7)) & 1) as i64;
                }
            }
            Ok(())
        }
        SIFT_CENC_LIST_LEN => {
            let nb = ((c.nrows + 63) / 64 + 1) as usize;
            let skip = 8 + maxalign(nb * 4) as u32;
            body_holds(c, skip as u64)?;
            // SAFETY: `skip <= c.body_len`.
            cc_blob_ints_impl(
                unsafe { c.body.add(skip as usize) },
                c.body_len - skip,
                c.nnonnull as u32,
                k0,
                k1,
                out,
            )
        }
        enc => Err(unsupported_enc(enc)),
    }
}

pub(crate) fn chunk_ints_sel_impl(
    c: &CChunk,
    idx: *const u32,
    m: c_int,
    out: *mut i64,
) -> Result<(), SiftError> {
    if matches!(
        c.enc,
        SIFT_CENC_INT_FOR | SIFT_CENC_INT_DELTA | SIFT_CENC_RLE
    ) && chunk_framed(c)
    {
        return crate::guard::host_try(|eb| {
            // SAFETY: `sift_rs_frames_ints_sel` is a pure Rust FFI function.
            unsafe { sift_rs_frames_ints_sel(c, idx, m, out, eb) }
        });
    }
    if let Some(cc) = chunk_cc_open_stack(c)? {
        let count = m.max(0) as usize;
        if count == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees `idx` and `out` hold `count` entries.
        let idxs = unsafe { slice::from_raw_parts(idx, count) };
        // SAFETY: caller guarantees `out` holds `count` writable i64s.
        let dst = unsafe { slice::from_raw_parts_mut(out, count) };
        return cc.decode_sel(idxs, dst);
    }
    for i in 0..m as usize {
        // SAFETY: `idx` and `out` have `m` elements.
        let ix = unsafe { *idx.add(i) };
        values_hold(c, ix as i64, ix as i64 + 1)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        chunk_ints_impl(c, ix as c_int, ix as c_int + 1, unsafe { out.add(i) })?;
    }
    Ok(())
}

pub(crate) fn chunk_f8_impl(
    c: &CChunk,
    k0: c_int,
    k1: c_int,
    out: *mut f64,
) -> Result<(), SiftError> {
    let n = values_hold(c, k0 as i64, k1 as i64)?;
    match c.enc {
        SIFT_CENC_ALL_NULL => Ok(()),
        SIFT_CENC_FLOAT_RAW => {
            body_holds(c, (k1 as u64) * 8)?;
            if n > 0 {
                // SAFETY: `k1 * 8 <= c.body_len` and `out` has `n` `f64`s.
                unsafe {
                    ptr::copy_nonoverlapping(
                        c.body.cast::<u8>().add((k0 as usize) * 8),
                        out.cast::<u8>(),
                        (n as usize) * 8,
                    );
                }
            }
            Ok(())
        }
        SIFT_CENC_ALP | SIFT_CENC_ALP_RD => {
            decode_f8_alp_family(c, out, |rd| {
                if let Some(rd) = rd {
                    crate::guard::host_try(|eb| {
                        // SAFETY: `rd` is valid and `out` has `k1 - k0` `f64`s.
                        unsafe { sift_rs_alp_rd_f8((rd as *const CAlpRd).cast(), k0, k1, out, eb) }
                    })
                } else {
                    crate::guard::host_try(|eb| {
                        // SAFETY: `c` is valid and `out` has `n` `f64`s.
                        unsafe {
                            sift_rs_alp_f8(
                                c.body.cast::<u8>(),
                                c.body_len,
                                c.nnonnull as u32,
                                k0 as u32,
                                n as u32,
                                out,
                                eb,
                            )
                        }
                    })
                }
            })
        }
        SIFT_CENC_FLOAT_BSS => {
            if chunk_framed(c) {
                crate::guard::host_try(|eb| {
                    // SAFETY: `sift_rs_frames_f8` is a pure Rust FFI function.
                    unsafe { sift_rs_frames_f8(c, k0, k1, out, eb) }
                })
            } else {
                body_holds(c, (c.nnonnull as u64) * 8)?;
                // SAFETY: `c.body` has `c.nnonnull * 8` bytes.
                unsafe {
                    sift_f2d_gran_bss_decode_f8(
                        c.body.cast::<u8>(),
                        c.nnonnull as u32,
                        k0 as u32,
                        n as u32,
                        out,
                    );
                }
                Ok(())
            }
        }
        enc => Err(unsupported_enc(enc)),
    }
}

fn open_alp_rd(c: &CChunk) -> Result<CAlpRd, SiftError> {
    let mut rd = CAlpRd::default();
    crate::guard::host_try(|eb| {
        // SAFETY: `c` is valid; `rd` is initialized by `sift_rs_alp_rd_open`.
        unsafe {
            sift_rs_alp_rd_open(
                c.body.cast::<u8>(),
                c.body_len,
                c.nnonnull as u32,
                (&mut rd as *mut CAlpRd).cast(),
                eb,
            )
        }
    })?;
    Ok(rd)
}

fn decode_f8_alp_family(
    c: &CChunk,
    _out: *mut f64,
    decode: impl FnOnce(Option<&CAlpRd>) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    if c.enc == SIFT_CENC_ALP_RD {
        let rd = open_alp_rd(c)?;
        decode(Some(&rd))
    } else {
        decode(None)
    }
}

pub(crate) fn chunk_f8_sel_impl(
    c: &CChunk,
    idx: *const u32,
    m: c_int,
    out: *mut f64,
) -> Result<(), SiftError> {
    match c.enc {
        SIFT_CENC_ALP_RD => {
            let count = m.max(0) as usize;
            if count == 0 {
                return Ok(());
            }
            // SAFETY: `c.body` has `c.body_len` readable bytes; `idx`/`out` have `count` entries.
            let (body, idxs, dst) = unsafe {
                (
                    slice::from_raw_parts(c.body.cast::<u8>(), c.body_len as usize),
                    slice::from_raw_parts(idx, count),
                    slice::from_raw_parts_mut(out, count),
                )
            };
            let rd = sift_codec::AlpRd::open(body, c.nnonnull as u32)?;
            rd.decode_sel(idxs, dst)
        }
        SIFT_CENC_ALP => crate::guard::host_try(|eb| {
            // SAFETY: `c`, `idx`, `out` are valid for `m` entries.
            unsafe {
                sift_rs_alp_f8_sel(
                    c.body.cast::<u8>(),
                    c.body_len,
                    c.nnonnull as u32,
                    idx,
                    m as u32,
                    out,
                    eb,
                )
            }
        }),
        SIFT_CENC_FLOAT_BSS if chunk_framed(c) => crate::guard::host_try(|eb| {
            // SAFETY: `sift_rs_frames_f8_sel` is a pure Rust FFI function.
            unsafe { sift_rs_frames_f8_sel(c, idx, m, out, eb) }
        }),
        _ => {
            for i in 0..m as usize {
                // SAFETY: `idx` and `out` have `m` elements.
                let ix = unsafe { *idx.add(i) };
                values_hold(c, ix as i64, ix as i64 + 1)?;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                chunk_f8_impl(c, ix as c_int, ix as c_int + 1, unsafe { out.add(i) })?;
            }
            Ok(())
        }
    }
}

pub(super) fn part_dict(c: &CChunk, kind: c_int) -> Result<&'static CGranulePartDict, SiftError> {
    let mut pd: *const CGranulePartDict = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: `sift_r3_granule_part_dict_try` wraps `sift_granule_part_dict` in `f2d_gran_run`.
        unsafe { sift_r3_granule_part_dict_try(c.view, c.idx - 1, kind, &mut pd, eb) }
    })?;
    if pd.is_null() {
        return Err(corrupt_err(format!(
            "sift: column {} is coded by a dictionary of its part, which the part does not have",
            c.idx - 1
        )));
    }
    // SAFETY: `pd` lives for the duration of the part / granule view.
    Ok(unsafe { &*pd })
}

pub(super) fn block_strs(
    p: *const c_char,
    avail: u32,
    n: u32,
    ddict: *const c_void,
) -> Result<(*mut u32, *mut c_char, u32), SiftError> {
    let len = blob_len(p, avail, "a list of strings")?;
    let mut off: *mut u32 = ptr::null_mut();
    let mut bytes: *mut c_char = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: `p + 8` has `len` bytes verified by `blob_len`.
        unsafe {
            sift_r3_cc_decode_strs_dict_try(
                p.cast::<u8>().add(8),
                len as usize,
                n,
                ddict,
                &mut off,
                &mut bytes,
                eb,
            )
        }
    })?;
    Ok((off, bytes, 8 + maxalign(len as usize) as u32))
}

pub(crate) fn chunk_dict_impl(
    c: &CChunk,
    d: &mut CGranuleDict,
    codes: &mut *const c_char,
    codes_len: &mut u32,
) -> Result<(), SiftError> {
    // SAFETY: `c.ref_` is valid for an opened chunk.
    let rf = unsafe { &*c.ref_ };
    if (rf.enc & SIFT_ENC_PART_DICT) != 0 {
        let pd = part_dict(c, SIFT_DICT_KIND_STR)?;
        *d = CGranuleDict {
            n: pd.n,
            _pad0: 0,
            off: pd.off,
            bytes: pd.bytes,
            part: true,
            _pad1: [0; 7],
            gcx_gen: 0,
        };
        *codes = c.body;
        *codes_len = c.body_len;
        return Ok(());
    }
    if c.body_len < 8 {
        return Err(corrupt_err(
            "sift: a dictionary chunk is shorter than its header",
        ));
    }
    let mut nb = [0u8; 4];
    // SAFETY: `c.body_len >= 8`.
    unsafe { ptr::copy_nonoverlapping(c.body.cast::<u8>(), nb.as_mut_ptr(), 4) };
    let nd = u32::from_ne_bytes(nb);
    if nd > SIFT_DICT_GRANULE_MAX {
        return Err(corrupt_err(format!(
            "sift: a dictionary of {nd} strings in a granule"
        )));
    }
    // SAFETY: `c.body_len >= 8`.
    let (off, bytes, whole) =
        block_strs(unsafe { c.body.add(8) }, c.body_len - 8, nd, ptr::null())?;
    *d = CGranuleDict {
        n: nd,
        _pad0: 0,
        off: off.cast_const(),
        bytes: bytes.cast_const(),
        part: false,
        _pad1: [0; 7],
        gcx_gen: 0,
    };
    // SAFETY: `8 + whole <= c.body_len` guaranteed by `block_strs`.
    *codes = unsafe { c.body.add(8 + whole as usize) };
    *codes_len = c.body_len - 8 - whole;
    Ok(())
}
