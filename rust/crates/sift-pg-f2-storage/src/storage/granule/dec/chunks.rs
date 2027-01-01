use super::*;
use crate::storage::granule::frame::Frames;
use sift_granule::selection::Validity;
use sift_pg_base::guard::opt_slice;
pub(crate) fn chunk_close_impl(c: &mut CChunk) {
    unsafe {
        if (c.owned & SIFT_CHUNK_OWN_EXC) != 0 {
            scope_free(c.exc.cast_mut().cast());
        }
        if (c.owned & SIFT_CHUNK_OWN_VALID) != 0 {
            scope_free(c.validity.cast_mut().cast());
        }
        if (c.owned & SIFT_CHUNK_OWN_RAW) != 0 {
            scope_free(c._raw.cast::<u8>().cast());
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
        if chunk_ref_flags(c) & SIFT_CHUNK_ALL_NULL != 0 {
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
pub fn chunk_validity_len_impl(rf: &CChunkRef, nrows: c_int) -> Result<u32, SiftError> {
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
pub fn chunk_nonnull_rows_impl(rf: &CChunkRef, body: &[u8], nrows: c_int, out: &mut [u16]) -> Result<u16, SiftError> {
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
        let rf = &crate::storage::abi::GranuleViewRef::from_ref(v).chunk_refs()[(col + 1) as usize];
        if (rf.flags & SIFT_CHUNK_ELEMS) != 0 {
            return Err(corrupt_err(elem_msg.to_owned()));
        }
        Ok(rf)
    }
}
pub fn granule_nonnull_rows_impl(v: &CGranuleView, col: c_int, out: &mut [u16]) -> Result<u16, SiftError> {
    let rf = checked_non_elem_chunk_ref(
        v,
        col,
        &format!("sift: column {col} is not in the granule"),
        &format!("sift: column {col} holds elements, which have no row of their own"),
    )?;
    let hdr = unsafe { &*v.hdr };
    if (rf.flags & SIFT_CHUNK_COMPRESSED) == 0 {
        let body = chunk_checked(v, col + 1)?;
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
pub fn chunk_exc_mask_impl(c: &CChunk) -> Result<&[u64], SiftError> {
    unsafe {
        let h = &*c.exc;
        if (h.flags & SIFT_EXC_MASKED) != 0 {
            return Ok(opt_slice(core::ptr::from_ref(h).add(1).cast(), SIFT_EXC_MASK_WORDS));
        }
        let mask = scope_alloc_t::<u64>(SIFT_EXC_MASK_WORDS, true)?.leak().as_mut_ptr().cast::<u64>();
        let entries = (h as *const CExcHeader).add(1).cast::<CVariantExcEntry>();
        for i in 0..h.n_entries as usize {
            let row = (*entries.add(i)).row_idx as usize;
            *mask.add(row >> 6) |= 1u64 << (row & 63);
        }
        Ok(sift_pg_base::guard::opt_slice(mask, SIFT_EXC_MASK_WORDS))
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
pub(crate) struct ChunkDecoder<'a> {
    handle: &'a mut sift_abi::handles::SiftCc,
}
impl Drop for ChunkDecoder<'_> {
    fn drop(&mut self) {
        unsafe { (crate::host::bindings().runtime.sift_cc_close)(self.handle) }
    }
}
impl<'a> ChunkDecoder<'a> {
    pub(crate) fn handle(&self) -> &sift_abi::handles::SiftCc {
        self.handle
    }
    pub(crate) fn keep(self) -> &'a mut sift_abi::handles::SiftCc {
        let mut held = core::mem::ManuallyDrop::new(self);
        unsafe { &mut *core::ptr::from_mut(&mut *held.handle) }
    }
}
pub(crate) fn cc_blob_open_impl<'a>(
    raw: &'a [u8],
    nvals: u32,
    whole: Option<&mut u32>,
) -> Result<ChunkDecoder<'a>, SiftError> {
    let len = blob_len(raw, "a codec blob")?;
    if let Some(w) = whole {
        *w = 8 + maxalign(len as usize) as u32;
    }
    let handle = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        sift_r3_cc_open_rows_try(raw[8..].as_ptr(), len as usize, nvals, output, eb)
    })?;
    let handle = unsafe { handle.as_mut() }.ok_or_else(|| SiftError::invariant("missing column decoder"))?;
    Ok(ChunkDecoder { handle })
}
pub(crate) fn cc_blob_open_stack(slice: &[u8], nvals: u32) -> Result<sift_codec::CcChunk<'_>, SiftError> {
    open_rows(slice, nvals, &crate::c::CAbiHost)
}
pub(super) fn open_rows<'a>(
    slice: &'a [u8],
    nvals: u32,
    host: &impl sift_host::Host,
) -> Result<sift_codec::CcChunk<'a>, SiftError> {
    let len = blob_len(slice, "a coded chunk")? as usize;
    sift_codec::CcChunk::open_rows(&slice[8..8 + len], false, nvals, host)
}
pub(super) fn fixed_lanes(body: &[u8], nvals: u32) -> Result<[sift_codec::CcChunk<'_>; 2], SiftError> {
    let second = 8 + maxalign(blob_len(body, "a coded chunk")? as usize);
    Ok([cc_blob_open_stack(body, nvals)?, cc_blob_open_stack(&body[second..], nvals)?])
}
fn chunk_encoded_body(c: &CChunk) -> Result<Option<&[u8]>, SiftError> {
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
    let body = unsafe { opt_slice(c.body.cast(), c.body_len as usize) };
    Ok(Some(&body[skip as usize..]))
}
fn chunk_cc_open_stack(c: &CChunk) -> Result<Option<sift_codec::CcChunk<'_>>, SiftError> {
    chunk_encoded_body(c)?.map(|raw| cc_blob_open_stack(raw, c.nnonnull as u32)).transpose()
}
pub(crate) fn chunk_cc_open_impl(c: &CChunk) -> Result<Option<ChunkDecoder<'_>>, SiftError> {
    chunk_encoded_body(c)?.map(|raw| cc_blob_open_impl(raw, c.nnonnull as u32, None)).transpose()
}
pub fn chunk_ints_impl(c: &CChunk, k0: c_int, k1: c_int, out: &mut [i64]) -> Result<(), SiftError> {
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
                let v = sift_abi::bytes::i64_at(body, 0);
                out[..n].fill(v);
                Ok(())
            }
            SIFT_CENC_INT_FOR | SIFT_CENC_INT_DELTA | SIFT_CENC_RLE => {
                if chunk_framed(c) {
                    sift_rs_frames_ints(Frames::open(c), k0, k1, out)?;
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
pub(crate) fn chunk_ints_sel_impl(c: &CChunk, idxs: &[u32], dst: &mut [i64]) -> Result<(), SiftError> {
    if idxs.is_empty() {
        return Ok(());
    }
    unsafe {
        if matches!(c.enc, SIFT_CENC_INT_FOR | SIFT_CENC_INT_DELTA | SIFT_CENC_RLE) && chunk_framed(c) {
            return sift_rs_frames_ints_sel(Frames::open(c), idxs, dst);
        }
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
pub fn chunk_f8_impl(c: &CChunk, k0: c_int, k1: c_int, out: &mut [f64]) -> Result<(), SiftError> {
    unsafe {
        let n = values_hold(c, k0 as i64, k1 as i64)?;
        let out = out.get_mut(..n as usize).ok_or_else(|| corrupt_err("sift: short floating point output"))?;
        let out_ptr = out.as_mut_ptr();
        match c.enc {
            SIFT_CENC_ALL_NULL => Ok(()),
            SIFT_CENC_FLOAT_RAW => {
                body_holds(c, (k1 as u64) * 8)?;
                if n > 0 {
                    sift_pg_base::guard::copy_opt(
                        c.body.cast::<u8>().add((k0 as usize) * 8),
                        out_ptr.cast::<u8>(),
                        (n.max(0) as usize) * 8,
                    );
                }
                Ok(())
            }
            SIFT_CENC_ALP_RD => open_alp_rd(c)?.decode_range(k0 as u32, out),
            SIFT_CENC_ALP => open_alp(c)?.decode_range(k0 as u32, out),
            FLOAT_BYTE_STREAM_SPLIT => {
                if chunk_framed(c) {
                    sift_rs_frames_f8(Frames::open(c), k0, k1, &mut out[..n.max(0) as usize])
                } else {
                    body_holds(c, (c.nnonnull as u64) * 8)?;
                    let nvals = c.nnonnull as usize;
                    let planes = opt_slice(c.body.cast::<u8>(), nvals * 8);
                    sift_simd::codec::bss_decode_f8(planes, nvals, k0 as usize, &mut out[..n as usize]);
                    Ok(())
                }
            }
            enc => Err(unsupported_enc(enc)),
        }
    }
}
fn alp_body(c: &CChunk) -> Result<&[u8], SiftError> {
    if c.body.is_null() {
        return Err(corrupt_err("null ALP chunk body"));
    }
    Ok(unsafe { opt_slice(c.body.cast::<u8>(), c.body_len as usize) })
}
pub(crate) fn open_alp_rd(c: &CChunk) -> Result<sift_codec::AlpRd<'_>, SiftError> {
    sift_codec::AlpRd::open(alp_body(c)?, c.nnonnull as u32)
}
fn open_alp(c: &CChunk) -> Result<sift_codec::AlpChunk<'_>, SiftError> {
    sift_codec::AlpChunk::open(alp_body(c)?, c.nnonnull as u32, false, &crate::c::CAbiHost)
}
pub fn chunk_f8_sel_impl(c: &CChunk, idx: &[u32], out: &mut [f64]) -> Result<(), SiftError> {
    if idx.is_empty() {
        return Ok(());
    }
    let out = out.get_mut(..idx.len()).ok_or_else(|| corrupt_err("sift: short floating point output"))?;
    unsafe {
        match c.enc {
            SIFT_CENC_ALP_RD => open_alp_rd(c)?.decode_sel(idx, out),
            SIFT_CENC_ALP => open_alp(c)?.decode_sel(idx, out),
            FLOAT_BYTE_STREAM_SPLIT if chunk_framed(c) => sift_rs_frames_f8_sel(Frames::open(c), idx, out),
            _ => {
                for (&ix, value) in idx.iter().zip(out) {
                    values_hold(c, ix as i64, ix as i64 + 1)?;
                    chunk_f8_impl(c, ix as i32, ix as i32 + 1, core::slice::from_mut(value))?;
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
) -> Result<(crate::storage::granule::DecodedStrings, u32), SiftError> {
    let len = blob_len(raw, "a list of strings")?;
    let strings = crate::storage::granule::DecodedStrings::decode(&raw[8..8 + len as usize], n, ddict)?;
    Ok((strings, 8 + maxalign(len as usize) as u32))
}
/// Fills `d` with the dictionary of the chunk and returns the codes of its rows.
pub fn chunk_dict_impl<'a>(c: &'a CChunk, d: &mut CGranuleDict) -> Result<&'a [u8], SiftError> {
    unsafe {
        if (chunk_ref_enc(c) & SIFT_ENC_PART_DICT) != 0 {
            let pd = part_dict(c, SIFT_DICT_KIND_STR as i32)?;
            *d = CGranuleDict { n: pd.n, off: pd.off, bytes: pd.bytes, part: true, gcx_gen: 0 };
            return Ok(opt_slice(c.body.cast::<u8>(), c.body_len as usize));
        }
        if c.body_len < 8 {
            return Err(corrupt_err("sift: a dictionary chunk is shorter than its header"));
        }
        let body = opt_slice(c.body.cast::<u8>(), c.body_len as usize);
        let nd = sift_abi::bytes::u32_at(body, 0);
        if nd > SIFT_DICT_GRANULE_MAX {
            return Err(corrupt_err(format!("sift: a dictionary of {nd} strings in a granule")));
        }
        let (strings, whole) = block_strs(&body[8..], nd, None)?;
        *d = CGranuleDict {
            n: nd,
            off: strings.offsets.leak().as_ptr(),
            bytes: strings.bytes.leak().as_ptr().cast(),
            part: false,
            gcx_gen: 0,
        };
        Ok(&body[8 + whole as usize..])
    }
}
