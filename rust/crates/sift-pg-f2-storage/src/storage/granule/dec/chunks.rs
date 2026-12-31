use super::*;
use sift_granule::selection::Validity;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub(crate) fn chunk_close_impl(c: &mut CChunk) {
    unsafe {
        if (c.owned & SIFT_CHUNK_OWN_EXC) != 0 {
            scope_free(c.exc.cast_mut());
        }
        if (c.owned & SIFT_CHUNK_OWN_VALID) != 0 {
            scope_free(c.validity.cast_mut());
        }
        if (c.owned & SIFT_CHUNK_OWN_RAW) != 0 {
            scope_free(chunk_raw(c).cast_mut());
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
pub(crate) unsafe fn validity(c: &CChunk) -> Validity<'_> {
    // SAFETY: the opened chunk owns or borrows its reference and bitmap until close.
    unsafe {
        if (*c.ref_).flags & SIFT_CHUNK_ALL_NULL != 0 {
            Validity::None
        } else if c.validity.is_null() {
            Validity::All
        } else {
            Validity::Bitmap(opt_slice(c.validity, (c.nrows as usize).div_ceil(8)))
        }
    }
}
pub(crate) fn chunk_rank_advance_impl(
    c: &CChunk,
    cur_word: &mut c_int,
    cur_rank: &mut c_int,
    target_row: c_int,
) -> c_int {
    unsafe { validity(c) }.rank(cur_word, cur_rank, target_row)
}
pub(crate) fn chunk_rank_impl(c: &CChunk, row: c_int) -> c_int {
    let (mut w, mut r) = (0, 0);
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
fn rows_of_bitmap(bm: &[u8], nrows: c_int, out: &mut [u16]) -> u16 {
    let cap = out.len() as u16;
    let mut n = 0u16;
    let mut tmp = [0u16; SIFT_VEC_LEN + SIFT_SEL_SLACK];
    let mut words = [0u64; SIFT_VEC_WORDS];
    for base in (0..nrows).step_by(SIFT_VEC_LEN) {
        let chunk = (nrows - base).min(SIFT_VEC_LEN as i32) as u16;
        let nw = ((chunk as usize) + 63) >> 6;
        words[nw - 1] = 0;
        let copy_bytes = ((chunk as usize) + 7) >> 3;
        let src = &bm[(base >> 3) as usize..(base >> 3) as usize + copy_bytes];
        for (i, w) in words[..nw].iter_mut().enumerate() {
            let mut b = [0u8; 8];
            let s = &src[i * 8..(i * 8 + 8).min(copy_bytes)];
            b[..s.len()].copy_from_slice(s);
            *w = u64::from_ne_bytes(b);
        }
        if (chunk & 63) != 0 {
            words[nw - 1] &= (1u64 << (chunk & 63)) - 1;
        }
        let cnt = sift_simd::bits::mask_to_sel16(&mut tmp, &words, chunk);
        if cnt > cap.saturating_sub(n) {
            return cap + 1;
        }
        for &t in &tmp[..cnt as usize] {
            out[n as usize] = (base as u16) + t;
            n += 1;
        }
    }
    n
}
pub(super) fn chunk_nonnull_rows_impl(
    rf: &CChunkRef,
    body: &[u8],
    nrows: c_int,
    out: &mut [u16],
) -> Result<u16, SiftError> {
    let cap = out.len() as u16;
    if (rf.flags & SIFT_CHUNK_ALL_NULL) != 0 {
        return Ok(0);
    }
    if (rf.flags & SIFT_CHUNK_ALL_VALID) != 0 {
        if nrows > i32::from(cap) {
            return Ok(cap + 1);
        }
        for (r, slot) in out.iter_mut().enumerate().take(nrows as usize) {
            *slot = r as u16;
        }
        return Ok(nrows as u16);
    }
    if rf.nnonnull > cap as u32 {
        return Ok(cap + 1);
    }
    let vlen = chunk_validity_len_impl(rf, nrows)?;
    if (body.len() as u32) < vlen {
        return Err(corrupt_err("sift: the validity of a chunk is shorter than its rows say"));
    }
    if (rf.enc & (SIFT_ENC_NULL_SPARSE | SIFT_ENC_NONNULL_SPARSE)) != 0 {
        check_row_list(rf, body, nrows)?;
    }
    if (rf.enc & SIFT_ENC_NONNULL_SPARSE) != 0 {
        for (dst, pair) in out.iter_mut().zip(body[2..].chunks_exact(2)).take(rf.nnonnull as usize) {
            *dst = u16::from_ne_bytes([pair[0], pair[1]]);
        }
        return Ok(rf.nnonnull as u16);
    }
    if (rf.enc & SIFT_ENC_NULL_SPARSE) != 0 {
        let (nnull, mut i, mut n) = (nrows - rf.nnonnull as i32, 0, 0u16);
        for r in 0..nrows {
            let null_row = if i < nnull {
                let off = 2 + 2 * i as usize;
                i32::from(u16::from_ne_bytes([body[off], body[off + 1]]))
            } else {
                nrows
            };
            if null_row == r {
                i += 1;
            } else {
                out[n as usize] = r as u16;
                n += 1;
            }
        }
        return Ok(n);
    }
    Ok(rows_of_bitmap(body, nrows, out))
}
pub(super) fn checked_non_elem_chunk_ref<'a>(
    v: &'a CGranuleView,
    col: c_int,
    oob_msg: &str,
    elem_msg: &str,
) -> Result<&'a CChunkRef, SiftError> {
    unsafe {
        let hdr = &*v.hdr;
        if col < 0 || col + 1 >= i32::from(hdr.nchunks) {
            return Err(corrupt_err(oob_msg.to_owned()));
        }
        let rf = &*view_hdr_chunks(v).add((col + 1) as usize);
        if (rf.flags & SIFT_CHUNK_ELEMS) != 0 {
            return Err(corrupt_err(elem_msg.to_owned()));
        }
        Ok(rf)
    }
}
pub(crate) fn granule_nonnull_rows_impl(v: &CGranuleView, col: c_int, out: &mut [u16]) -> Result<u16, SiftError> {
    let rf = checked_non_elem_chunk_ref(
        v,
        col,
        &format!("sift: column {col} is not in the granule"),
        &format!("sift: column {col} holds elements, which have no row of their own"),
    )?;
    let hdr = unsafe { &*v.hdr };
    if (rf.flags & SIFT_CHUNK_COMPRESSED) == 0 {
        let p = chunk_ptr_checked(v, col + 1)?;
        let body = unsafe { opt_slice(p.cast::<u8>(), rf.len as usize) };
        return chunk_nonnull_rows_impl(rf, body, i32::from(hdr.nrows), out);
    }
    let mut c = chunk_zeroed();
    chunk_open_impl(v, col + 1, &mut c)?;
    let res = if (rf.flags & (SIFT_CHUNK_ALL_VALID | SIFT_CHUNK_ALL_NULL)) != 0 {
        chunk_nonnull_rows_impl(rf, &[], c.nrows, out)
    } else if c.nnonnull > out.len() as i32 {
        Ok(out.len() as u16 + 1)
    } else {
        let bm = unsafe { opt_slice(c.validity, ((c.nrows + 7) >> 3) as usize) };
        Ok(rows_of_bitmap(bm, c.nrows, out))
    };
    chunk_close_impl(&mut c);
    res
}
pub(crate) fn chunk_exc_mask_impl(c: &CChunk) -> Result<*const u64, SiftError> {
    unsafe {
        let h = &*c.exc;
        if (h.flags & SIFT_EXC_MASKED) != 0 {
            return Ok((h as *const CExcHeader).add(1).cast::<u64>());
        }
        let mask = scope_alloc_t::<u64>(SIFT_EXC_MASK_WORDS, true)?;
        let entries = (h as *const CExcHeader).add(1).cast::<CVariantExcEntry>();
        for i in 0..h.n_entries as usize {
            let row = (*entries.add(i)).row_idx as usize;
            *mask.add(row >> 6) |= 1u64 << (row & 63);
        }
        Ok(mask.cast_const())
    }
}
pub(super) fn unsupported_enc(enc: u16) -> SiftError {
    unsupported_err(
        format!("sift: chunk encoding {enc} is not supported by this build"),
        "Upgrade pg_sift, or REINDEX the index with this version.",
    )
}
pub(super) fn values_hold(c: &CChunk, k0: i64, k1: i64) -> Result<c_int, SiftError> {
    if k0 < 0 || k1 < k0 || k1 > c.nnonnull as i64 {
        return Err(corrupt_err(format!("sift: values [{k0}, {k1}) are read of a chunk that holds {}", c.nnonnull)));
    }
    Ok((k1 - k0) as i32)
}
pub(crate) fn cc_blob_open_impl(
    raw: &[u8],
    nvals: u32,
    whole: Option<&mut u32>,
) -> Result<*mut sift_abi::handles::SiftCc, SiftError> {
    let len = blob_len(raw, "a codec blob")?;
    if let Some(w) = whole {
        *w = 8 + maxalign(len as usize) as u32;
    }
    sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        sift_r3_cc_open_rows_try(raw[8..].as_ptr(), len as usize, nvals, output, eb)
    })
}
pub(crate) fn cc_blob_open_stack<'a>(
    p: *const c_char,
    avail: u32,
    nvals: u32,
) -> Result<sift_codec::CcChunk<'a>, SiftError> {
    let slice = unsafe { opt_slice(p.cast::<u8>(), avail as usize) };
    let len = blob_len(slice, "a coded chunk")? as usize;
    let chunk = sift_codec::CcChunk::open(&slice[8..8 + len], false, &crate::c::CAbiHost)?;
    if chunk.nrows() != nvals {
        return Err(corrupt_err(format!("sift: chunk holds {} values, expected {}", chunk.nrows(), nvals)));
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
    let cc = cc_blob_open_stack(unsafe { c.body.add(skip as usize) }, c.body_len - skip, c.nnonnull as u32)?;
    Ok(Some(cc))
}
pub(crate) fn chunk_cc_open_impl(c: &CChunk) -> Result<*mut sift_abi::handles::SiftCc, SiftError> {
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
    let raw = unsafe { opt_slice(c.body.cast::<u8>().add(skip as usize), (c.body_len - skip) as usize) };
    cc_blob_open_impl(raw, c.nnonnull as u32, None)
}
pub(crate) fn chunk_ints_impl(c: &CChunk, k0: c_int, k1: c_int, out: &mut [i64]) -> Result<(), SiftError> {
    unsafe {
        let n = values_hold(c, k0 as i64, k1 as i64)? as usize;
        let body = opt_slice(c.body.cast::<u8>(), c.body_len as usize);
        match c.enc {
            SIFT_CENC_ALL_NULL => Ok(()),
            SIFT_CENC_KEY_PRESENT => {
                out[..n].fill(1);
                Ok(())
            }
            SIFT_CENC_INT_CONST => {
                body_holds(c, 8)?;
                let v = i64::from_ne_bytes(body[..8].try_into().unwrap());
                out[..n].fill(v);
                Ok(())
            }
            SIFT_CENC_INT_FOR | SIFT_CENC_INT_DELTA | SIFT_CENC_RLE => {
                if chunk_framed(c) {
                    sift_rs_frames_ints(c, k0, k1, out.as_mut_ptr())?;
                    Ok(())
                } else {
                    cc_blob_ints_impl(body, c.nnonnull as u32, k0, k1, out)
                }
            }
            SIFT_CENC_NUM64 => {
                body_holds(c, 8)?;
                cc_blob_ints_impl(&body[8..], c.nnonnull as u32, k0, k1, out)
            }
            SIFT_CENC_BOOL_BITS => {
                body_holds(c, (k1 as u64).div_ceil(8))?;
                for (i, slot) in out[..n].iter_mut().enumerate() {
                    let bit = k0 as usize + i;
                    *slot = ((body[bit >> 3] >> (bit & 7)) & 1) as i64;
                }
                Ok(())
            }
            SIFT_CENC_LIST_LEN => {
                let nb = ((c.nrows + 63) / 64 + 1) as usize;
                let skip = 8 + maxalign(nb * 4);
                body_holds(c, skip as u64)?;
                cc_blob_ints_impl(&body[skip..], c.nnonnull as u32, k0, k1, out)
            }
            enc => Err(unsupported_enc(enc)),
        }
    }
}
pub(crate) fn chunk_ints_sel_impl(c: &CChunk, idx: *const u32, m: c_int, out: *mut i64) -> Result<(), SiftError> {
    unsafe {
        if matches!(c.enc, SIFT_CENC_INT_FOR | SIFT_CENC_INT_DELTA | SIFT_CENC_RLE) && chunk_framed(c) {
            return sift_rs_frames_ints_sel(c, opt_slice(idx, m.max(0) as usize), m, out);
        }
        let count = m.max(0) as usize;
        if count == 0 {
            return Ok(());
        }
        let (idxs, dst) = (opt_slice(idx, count), opt_slice_mut(out, count));
        if let Some(cc) = chunk_cc_open_stack(c)? {
            return cc.decode_sel(idxs, dst);
        }
        for (i, &ix) in idxs.iter().enumerate() {
            values_hold(c, ix as i64, ix as i64 + 1)?;
            chunk_ints_impl(c, ix as i32, ix as i32 + 1, &mut dst[i..i + 1])?;
        }
        Ok(())
    }
}
pub(crate) fn chunk_f8_impl(c: &CChunk, k0: c_int, k1: c_int, out: *mut f64) -> Result<(), SiftError> {
    unsafe {
        let n = values_hold(c, k0 as i64, k1 as i64)?;
        match c.enc {
            SIFT_CENC_ALL_NULL => Ok(()),
            SIFT_CENC_FLOAT_RAW => {
                body_holds(c, (k1 as u64) * 8)?;
                if n > 0 {
                    sift_pg_base::guard::copy_opt(
                        c.body.cast::<u8>().add((k0 as usize) * 8),
                        out.cast::<u8>(),
                        (n.max(0) as usize) * 8,
                    );
                }
                Ok(())
            }
            SIFT_CENC_ALP | SIFT_CENC_ALP_RD => decode_f8_alp_family(c, |rd| {
                if let Some(rd) = rd {
                    sift_rs_alp_rd_f8((rd as *const CAlpRd).cast(), k0, k1, out)
                } else {
                    sift_rs_alp_f8(c.body.cast::<u8>(), c.body_len, c.nnonnull as u32, k0 as u32, n as u32, out)
                }
            }),
            FLOAT_BYTE_STREAM_SPLIT => {
                if chunk_framed(c) {
                    sift_rs_frames_f8(c, k0, k1, out)
                } else {
                    body_holds(c, (c.nnonnull as u64) * 8)?;
                    let nvals = c.nnonnull as usize;
                    let planes = opt_slice(c.body.cast::<u8>(), nvals * 8);
                    sift_simd::codec::bss_decode_f8(planes, nvals, k0 as usize, opt_slice_mut(out, n as usize));
                    Ok(())
                }
            }
            enc => Err(unsupported_enc(enc)),
        }
    }
}
fn open_alp_rd(c: &CChunk) -> Result<CAlpRd, SiftError> {
    let mut rd = CAlpRd::default();
    unsafe { sift_rs_alp_rd_open(c.body.cast::<u8>(), c.body_len, c.nnonnull as u32, (&raw mut rd).cast()) }?;
    Ok(rd)
}
fn decode_f8_alp_family(
    c: &CChunk,
    decode: impl FnOnce(Option<&CAlpRd>) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    if c.enc == SIFT_CENC_ALP_RD {
        let rd = open_alp_rd(c)?;
        decode(Some(&rd))
    } else {
        decode(None)
    }
}
pub(crate) fn chunk_f8_sel_impl(c: &CChunk, idx: *const u32, m: c_int, out: *mut f64) -> Result<(), SiftError> {
    unsafe {
        match c.enc {
            SIFT_CENC_ALP_RD => {
                let count = m.max(0) as usize;
                if count == 0 {
                    return Ok(());
                }
                let (body, idxs, dst) = (
                    sift_pg_base::guard::opt_slice(c.body.cast::<u8>(), c.body_len as usize),
                    sift_pg_base::guard::opt_slice(idx, count),
                    sift_pg_base::guard::opt_slice_mut(out, count),
                );
                let rd = sift_codec::AlpRd::open(body, c.nnonnull as u32)?;
                rd.decode_sel(idxs, dst)
            }
            SIFT_CENC_ALP => sift_rs_alp_f8_sel(c.body.cast::<u8>(), c.body_len, c.nnonnull as u32, idx, m as u32, out),
            FLOAT_BYTE_STREAM_SPLIT if chunk_framed(c) => {
                sift_rs_frames_f8_sel(c, opt_slice(idx, m.max(0) as usize), m, out)
            }
            _ => {
                for (i, &ix) in opt_slice(idx, m.max(0) as usize).iter().enumerate() {
                    values_hold(c, ix as i64, ix as i64 + 1)?;
                    chunk_f8_impl(c, ix as i32, ix as i32 + 1, out.add(i))?;
                }
                Ok(())
            }
        }
    }
}
pub(super) fn part_dict(c: &CChunk, kind: c_int) -> Result<&'static CGranulePartDict, SiftError> {
    unsafe {
        let pd = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
            sift_r3_granule_part_dict_try(c.view, c.idx - 1, kind, output, eb)
        })?;
        if pd.is_null() {
            return Err(corrupt_err(format!(
                "sift: column {} is coded by a dictionary of its part, which the part does not have",
                c.idx - 1
            )));
        }
        Ok(&*pd)
    }
}
pub(super) fn block_strs(
    raw: &[u8],
    n: u32,
    ddict: Option<&sift_abi::handles::ZstdDDict>,
) -> Result<(*mut u32, *mut c_char, u32), SiftError> {
    let len = blob_len(raw, "a list of strings")?;
    let ddict_ptr = ddict.map_or(ptr::null(), core::ptr::from_ref);
    let (off, bytes) = sift_pg_base::guard::host_out((ptr::null_mut(), ptr::null_mut()), |(off, bytes), eb| unsafe {
        sift_r3_cc_decode_strs_dict_try(raw[8..].as_ptr(), len as usize, n, ddict_ptr, off, bytes, eb)
    })?;
    Ok((off, bytes, 8 + maxalign(len as usize) as u32))
}
pub(crate) fn chunk_dict_impl(
    c: &CChunk,
    d: &mut CGranuleDict,
    codes: &mut *const c_char,
    codes_len: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let rf = &*c.ref_;
        if (rf.enc & SIFT_ENC_PART_DICT) != 0 {
            let pd = part_dict(c, SIFT_DICT_KIND_STR as i32)?;
            *d = CGranuleDict { n: pd.n, off: pd.off, bytes: pd.bytes, part: true, gcx_gen: 0 };
            *codes = c.body;
            *codes_len = c.body_len;
            return Ok(());
        }
        if c.body_len < 8 {
            return Err(corrupt_err("sift: a dictionary chunk is shorter than its header"));
        }
        let body = opt_slice(c.body.cast::<u8>(), c.body_len as usize);
        let nd = u32::from_ne_bytes(body[..4].try_into().unwrap());
        if nd > SIFT_DICT_GRANULE_MAX {
            return Err(corrupt_err(format!("sift: a dictionary of {nd} strings in a granule")));
        }
        let (off, bytes, whole) = block_strs(&body[8..], nd, None)?;
        *d = CGranuleDict { n: nd, off: off.cast_const(), bytes: bytes.cast_const(), part: false, gcx_gen: 0 };
        *codes = c.body.add(8 + whole as usize);
        *codes_len = c.body_len - 8 - whole;
        Ok(())
    }
}
