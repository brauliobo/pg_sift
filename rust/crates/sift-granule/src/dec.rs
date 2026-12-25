//! `GRN2` granule validator (`GranuleView`) and chunk opener (`OpenedChunk`)
//! mirroring `src/col/granule/{granule,dec,point_decode}.c`.

use std::borrow::Cow;

use sift_codec::CcAlg;
use sift_host::{Host, SiftError};
use sift_simd::bits::mask_to_sel16;

use crate::framed::{FrameRef, frame_strs, frames_f8_range, open_cc_blob};
use crate::tid::decode_tids_head;
use crate::{
    CENC_ALL_NULL, CENC_LIST_LEN, CENC_NUM64, CHUNK_ALL_NULL, CHUNK_ALL_VALID, CHUNK_HAS_KINDS,
    CHUNK_HAS_OVERFLOW, CHUNK_REF_SIZE, COL_TID_IDX, ChunkRef, DictKind, ENC_FRAMED,
    ENC_KEY_HAS_MASK, ENC_NONNULL_SPARSE, ENC_NULL_SPARSE, EXC_ENTRY_SIZE, EXC_HDR_SIZE,
    EXC_KINDS_PACKED, EXC_MASK_WORDS, EXC_MASKED, ExcEntry, ExcHeader, FRAME_ROWS,
    GRANULE_HDR_PREFIX, GRANULE_MAGIC, GRANULE_ROWS, GranuleDesc, GranuleHeader,
    KEY_PRESENT_HDR_SIZE, KeyPresentHdr, KeyPresentMode, PartDict, PartDicts, corrupt,
    granule_crc32c, host_decompress, invalid, read_i64_le, read_u16_le, read_u32_le, read_u64_le,
    rup8,
};

pub use crate::dec_read::ExcReader;

/// Decoded string cell (`SiftStrCell`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StrCell {
    pub bytes: Option<Vec<u8>>,
}

/// Decoded dictionary attached to a `DICT_CODE` chunk (`SiftGranuleDict`).
#[derive(Clone, Debug, Default)]
pub struct GranuleDict {
    pub off: Vec<u32>,
    pub bytes: Vec<u8>,
    pub from_part: bool,
}

impl GranuleDict {
    #[inline]
    pub fn len(&self) -> u32 {
        self.off.len().saturating_sub(1) as u32
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn get(&self, code: u32) -> Option<&[u8]> {
        let i = code as usize;
        if i + 1 >= self.off.len() {
            return None;
        }
        let s = self.off[i] as usize;
        let e = self.off[i + 1] as usize;
        self.bytes.get(s..e)
    }
}

/// Validated zero-copy view of a `GRN2` granule record (`SiftGranuleView`).
#[derive(Clone, Debug)]
pub struct GranuleView<'a> {
    rec: &'a [u8],
    hdr: GranuleHeader,
    chunks: Vec<ChunkRef>,
    dicts: Option<&'a PartDicts>,
}

impl<'a> GranuleView<'a> {
    /// Opens and validates a `GRN2` granule record (`sift_granule_open`).
    pub fn open(
        rec: &'a [u8],
        desc: Option<&GranuleDesc>,
        dicts: Option<&'a PartDicts>,
    ) -> Result<Self, SiftError> {
        let hdr = GranuleHeader::from_bytes(rec)?;
        if hdr.magic != GRANULE_MAGIC
            || hdr.nrows == 0
            || usize::from(hdr.nrows) > GRANULE_ROWS
            || hdr.nchunks == 0
            || desc.is_some_and(|d| d.nrows != hdr.nrows)
        {
            return Err(corrupt("granule does not start with a valid GRN2 header"));
        }
        let hdrlen = GranuleHeader::table_len(hdr.nchunks);
        if hdrlen > rec.len() {
            return Err(corrupt(
                "granule header and chunk table exceed record length",
            ));
        }
        if let Some(d) = desc
            && granule_crc32c(&rec[..hdrlen]) != d.crc32c
        {
            return Err(corrupt(
                "granule header or chunk table does not match its CRC32C checksum",
            ));
        }
        let mut chunks = Vec::with_capacity(usize::from(hdr.nchunks));
        for c in 0..usize::from(hdr.nchunks) {
            let off = GRANULE_HDR_PREFIX + c * CHUNK_REF_SIZE;
            let cref = ChunkRef::from_bytes(&rec[off..off + CHUNK_REF_SIZE])?;
            let end = (cref.off as usize)
                .checked_add(cref.len as usize)
                .ok_or_else(|| corrupt("chunk offset overflow"))?;
            if (cref.off & 7) != 0 || (cref.off as usize) < hdrlen || end > rec.len() {
                return Err(corrupt(format!("chunk {c} of granule lies outside it")));
            }
            chunks.push(cref);
        }
        Ok(Self {
            rec,
            hdr,
            chunks,
            dicts,
        })
    }

    #[inline]
    pub const fn nrows(&self) -> usize {
        self.hdr.nrows as usize
    }

    #[inline]
    pub const fn nchunks(&self) -> usize {
        self.hdr.nchunks as usize
    }

    #[inline]
    pub const fn ncols(&self) -> usize {
        self.nchunks().saturating_sub(1)
    }

    #[inline]
    pub const fn header(&self) -> GranuleHeader {
        self.hdr
    }

    #[inline]
    pub fn chunk_ref(&self, idx: usize) -> Result<ChunkRef, SiftError> {
        self.chunks
            .get(idx)
            .copied()
            .ok_or_else(|| invalid(format!("chunk {idx} is not in granule")))
    }

    #[inline]
    pub fn col_ref(&self, col: usize) -> Result<ChunkRef, SiftError> {
        self.chunk_ref(col + 1)
    }

    #[inline]
    pub fn chunk_bytes(&self, idx: usize) -> Result<&'a [u8], SiftError> {
        let r = self.chunk_ref(idx)?;
        let s = r.off as usize;
        let e = s + r.len as usize;
        self.rec
            .get(s..e)
            .ok_or_else(|| corrupt("chunk slice out of bounds"))
    }

    #[inline]
    pub fn part_dict(&self, col: usize, kind: DictKind) -> Option<&'a PartDict> {
        self.dicts.and_then(|ds| ds.find(col, kind))
    }

    /// Opens chunk `idx` (0 = `_tid`, `col + 1` = column `col`) (`sift_chunk_open`).
    pub fn open_chunk<H: Host>(&self, idx: usize, host: &H) -> Result<OpenedChunk<'a>, SiftError> {
        OpenedChunk::open(self, idx, host)
    }

    /// Opens column `col`'s chunk (`sift_chunk_open_col`).
    pub fn open_col<H: Host>(&self, col: usize, host: &H) -> Result<OpenedChunk<'a>, SiftError> {
        if col >= self.ncols() {
            return Err(invalid(format!("column {col} is not in granule")));
        }
        self.open_chunk(col + 1, host)
    }

    /// Decodes the first `w` TIDs (`sift_granule_tids_head`).
    pub fn decode_tids_head<H: Host>(
        &self,
        w: usize,
        out: &mut [u64],
        host: &H,
    ) -> Result<(), SiftError> {
        let c = self.open_chunk(COL_TID_IDX, host)?;
        decode_tids_head(c.enc, c.body(), self.nrows(), w, out, host)
    }

    /// Decodes all TIDs of the granule (`sift_granule_tids`).
    pub fn decode_tids<H: Host>(&self, host: &H) -> Result<Vec<u64>, SiftError> {
        let mut out = vec![0u64; self.nrows()];
        self.decode_tids_head(self.nrows(), &mut out, host)?;
        Ok(out)
    }

    /// Returns logical value count of `col` (`sift_granule_chunk_len`).
    pub fn chunk_len<H: Host>(&self, col: usize, host: &H) -> Result<usize, SiftError> {
        let r = self.col_ref(col)?;
        if !r.is_elems() {
            return Ok(self.nrows());
        }
        Ok(self.open_col(col, host)?.nrows)
    }

    /// Full decode of an integer / bool / numeric / list-len column (`sift_granule_ints`).
    pub fn decode_ints<H: Host>(
        &self,
        col: usize,
        host: &H,
    ) -> Result<(Vec<i64>, Vec<bool>), SiftError> {
        let c = self.open_col(col, host)?;
        let mut dense = vec![0i64; c.nnonnull];
        c.decode_ints_range(0, c.nnonnull, &mut dense, host)?;
        let mut vals = vec![0i64; c.nrows];
        let mut isnull = vec![false; c.nrows];
        let mut k = 0usize;
        for i in 0..c.nrows {
            if c.row_valid(i) {
                vals[i] = dense[k];
                k += 1;
            } else {
                isnull[i] = true;
            }
        }
        Ok((vals, isnull))
    }

    /// Full decode of a `CENC_NUM64` column, returning `(scale, scaled_vals, isnull)`.
    pub fn decode_num64<H: Host>(
        &self,
        col: usize,
        host: &H,
    ) -> Result<(u8, Vec<i64>, Vec<bool>), SiftError> {
        let c = self.open_col(col, host)?;
        let scale = if c.enc == CENC_NUM64 {
            read_i64_le(c.body(), 0)? as u8
        } else {
            0
        };
        let (vals, isnull) = self.decode_ints(col, host)?;
        Ok((scale, vals, isnull))
    }

    /// Full decode of a boolean column as `Vec<Option<bool>>`.
    pub fn decode_bools<H: Host>(
        &self,
        col: usize,
        host: &H,
    ) -> Result<Vec<Option<bool>>, SiftError> {
        let (vals, isnull) = self.decode_ints(col, host)?;
        Ok(vals
            .into_iter()
            .zip(isnull)
            .map(|(v, nl)| (!nl).then_some(v != 0))
            .collect())
    }

    /// Point decode of ascending row indices for an integer column (`sift_granule_point_ints`).
    pub fn point_ints<H: Host>(
        &self,
        col: usize,
        rows: &[u16],
        host: &H,
    ) -> Result<(Vec<i64>, Vec<bool>), SiftError> {
        let c = self.open_col(col, host)?;
        let (idx, isnull) = c.valid_ranks(rows)?;
        let mut vals = vec![0i64; idx.len()];
        c.decode_ints_sel(&idx, &mut vals, host)?;
        let mut out = vec![0i64; rows.len()];
        let mut k = 0usize;
        for j in 0..rows.len() {
            if !isnull[j] {
                out[j] = vals[k];
                k += 1;
            }
        }
        Ok((out, isnull))
    }

    /// Full decode of a float column (`sift_granule_f8`).
    pub fn decode_f8<H: Host>(
        &self,
        col: usize,
        host: &H,
    ) -> Result<(Vec<f64>, Vec<bool>), SiftError> {
        let c = self.open_col(col, host)?;
        let mut dense = vec![0.0f64; c.nnonnull];
        c.decode_f8_range(0, c.nnonnull, &mut dense, host)?;
        let mut out = vec![0.0f64; c.nrows];
        let mut isnull = vec![false; c.nrows];
        let mut k = 0usize;
        for i in 0..c.nrows {
            if c.row_valid(i) {
                out[i] = dense[k];
                k += 1;
            } else {
                isnull[i] = true;
            }
        }
        Ok((out, isnull))
    }

    /// Point decode of ascending row indices for a float column (`sift_granule_point_f8`).
    pub fn point_f8<H: Host>(
        &self,
        col: usize,
        rows: &[u16],
        host: &H,
    ) -> Result<(Vec<f64>, Vec<bool>), SiftError> {
        let c = self.open_col(col, host)?;
        let (idx, isnull) = c.valid_ranks(rows)?;
        let mut vals = vec![0.0f64; idx.len()];
        c.decode_f8_sel(&idx, &mut vals, host)?;
        let mut out = vec![0.0f64; rows.len()];
        let mut k = 0usize;
        for j in 0..rows.len() {
            if !isnull[j] {
                out[j] = vals[k];
                k += 1;
            }
        }
        Ok((out, isnull))
    }

    /// Full decode of a string / JSONB / fixed-16 column (`sift_granule_strs`).
    pub fn decode_strs<H: Host>(&self, col: usize, host: &H) -> Result<Vec<StrCell>, SiftError> {
        let c = self.open_col(col, host)?;
        self.decode_strs_range_chunk(&c, 0, c.nrows, host)
    }

    /// Range decode of rows `[from, to)` of a string column (`sift_granule_strs_range`).
    pub fn decode_strs_range<H: Host>(
        &self,
        col: usize,
        from: usize,
        to: usize,
        host: &H,
    ) -> Result<Vec<StrCell>, SiftError> {
        let c = self.open_col(col, host)?;
        self.decode_strs_range_chunk(&c, from, to, host)
    }

    fn decode_strs_range_chunk<H: Host>(
        &self,
        c: &OpenedChunk<'a>,
        from: usize,
        to: usize,
        host: &H,
    ) -> Result<Vec<StrCell>, SiftError> {
        if from > to || to > c.nrows {
            return Err(corrupt("string row range out of bounds"));
        }
        let k0 = c.rank(from);
        let k1 = if to == c.nrows {
            c.nnonnull
        } else {
            c.rank(to)
        };
        let dense = c.decode_strs_range(k0, k1, host)?;
        let mut out = Vec::with_capacity(to - from);
        let mut k = 0usize;
        for i in from..to {
            if c.row_valid(i) {
                out.push(StrCell {
                    bytes: Some(dense[k].clone()),
                });
                k += 1;
            } else {
                out.push(StrCell { bytes: None });
            }
        }
        Ok(out)
    }

    /// Single-row string point decode (`sift_granule_point_str`).
    pub fn point_str<H: Host>(
        &self,
        col: usize,
        row: u16,
        host: &H,
    ) -> Result<Option<Vec<u8>>, SiftError> {
        let c = self.open_col(col, host)?;
        let r = usize::from(row);
        if r >= c.nrows {
            return Err(corrupt("point_str row out of bounds"));
        }
        if !c.row_valid(r) {
            return Ok(None);
        }
        let rank = c.rank(r) as u32;
        let strs = c.decode_strs_sel(&[rank], host)?;
        Ok(strs.into_iter().next())
    }

    /// Multi-row point decode of strings (`sift_granule_point_strs`).
    pub fn point_strs<H: Host>(
        &self,
        col: usize,
        rows: &[u16],
        host: &H,
    ) -> Result<Vec<StrCell>, SiftError> {
        let c = self.open_col(col, host)?;
        let (idx, isnull) = c.valid_ranks(rows)?;
        let dense = c.decode_strs_sel(&idx, host)?;
        let mut out = Vec::with_capacity(rows.len());
        let mut k = 0usize;
        for &nl in &isnull {
            if nl {
                out.push(StrCell { bytes: None });
            } else {
                out.push(StrCell {
                    bytes: Some(dense[k].clone()),
                });
                k += 1;
            }
        }
        Ok(out)
    }

    /// Returns the frame coordinates of `row` in a framed chunk (`sift_granule_frame_ref`).
    pub fn frame_ref<H: Host>(
        &self,
        col: usize,
        row: u16,
        host: &H,
    ) -> Result<Option<FrameRef>, SiftError> {
        let c = self.open_col(col, host)?;
        let r = usize::from(row);
        if !c.is_framed() || r >= c.nrows || !c.row_valid(r) {
            return Ok(None);
        }
        let k = c.rank(r);
        Ok(Some(FrameRef {
            frame: (k / FRAME_ROWS) as u32,
            within: (k % FRAME_ROWS) as u16,
        }))
    }

    /// Decodes one string frame `frame` (`sift_granule_frame_str`).
    pub fn frame_str<H: Host>(
        &self,
        col: usize,
        frame: u32,
        host: &H,
    ) -> Result<(Vec<u32>, Vec<u8>), SiftError> {
        let c = self.open_col(col, host)?;
        frame_strs(c.body(), c.nnonnull, frame, host)
    }

    /// Decodes one float frame `frame` (`sift_granule_frame_f8`).
    pub fn frame_f8<H: Host>(
        &self,
        col: usize,
        frame: u32,
        host: &H,
    ) -> Result<Vec<f64>, SiftError> {
        let c = self.open_col(col, host)?;
        let base = (frame as usize) * FRAME_ROWS;
        let end = (base + FRAME_ROWS).min(c.nnonnull);
        let mut out = vec![0.0f64; end.saturating_sub(base)];
        frames_f8_range(c.body(), c.nnonnull, base, end, &mut out, host)?;
        Ok(out)
    }

    /// Decodes per-row exception tags (`sift_granule_tags`).
    pub fn decode_tags<H: Host>(&self, col: usize, host: &H) -> Result<Vec<u8>, SiftError> {
        let r = self.col_ref(col)?;
        if (r.flags & (CHUNK_HAS_OVERFLOW | CHUNK_HAS_KINDS)) == 0 {
            let n = self.chunk_len(col, host)?;
            return Ok(vec![0u8; n]);
        }
        let c = self.open_col(col, host)?;
        let mut tags = vec![0u8; c.nrows];
        for e in &c.exc_entries {
            tags[usize::from(e.row_idx)] = e.tag;
        }
        Ok(tags)
    }

    /// Returns the exception payload for `row`, if any (`sift_granule_exc_payload`).
    pub fn exc_payload<H: Host>(
        &self,
        col: usize,
        row: usize,
        host: &H,
    ) -> Result<Option<Vec<u8>>, SiftError> {
        let mut er = ExcReader::open(self, col, host)?;
        Ok(er.payload_at(row as u32).map(<[u8]>::to_vec))
    }

    /// Returns ascending non-null row indices up to `cap` (`sift_granule_nonnull_rows`),
    /// or `None` when more than `cap` rows are non-null.
    pub fn nonnull_rows<H: Host>(
        &self,
        col: usize,
        cap: usize,
        host: &H,
    ) -> Result<Option<Vec<u16>>, SiftError> {
        let r = self.col_ref(col)?;
        if r.is_elems() {
            return Err(corrupt("element column has no top-level row indices"));
        }
        let c = self.open_col(col, host)?;
        if (r.flags & CHUNK_ALL_NULL) != 0 {
            return Ok(Some(Vec::new()));
        }
        if c.nnonnull > cap {
            return Ok(None);
        }
        let Some(bm) = c.validity() else {
            return Ok(Some((0..c.nrows as u16).collect()));
        };
        let mut out = Vec::with_capacity(c.nnonnull);
        let mut base = 0usize;
        while base < c.nrows {
            let chunk = 512.min(c.nrows - base);
            let nw = chunk.div_ceil(64);
            let mut words = [0u64; 8];
            let byte_off = base >> 3;
            let nbytes = chunk.div_ceil(8);
            for (w, slot) in words.iter_mut().take(nw).enumerate() {
                let mut tmp = [0u8; 8];
                let start = byte_off + w * 8;
                let avail = (byte_off + nbytes).saturating_sub(start).min(8);
                tmp[..avail].copy_from_slice(&bm[start..start + avail]);
                *slot = u64::from_le_bytes(tmp);
            }
            if (chunk & 63) != 0 {
                words[nw - 1] &= (1u64 << (chunk & 63)) - 1;
            }
            let mut sel = [0u16; 512];
            let cnt = mask_to_sel16(&mut sel, &words[..nw], chunk as u16) as usize;
            for &s in &sel[..cnt] {
                out.push((base + usize::from(s)) as u16);
            }
            base += chunk;
        }
        Ok(Some(out))
    }
}

/// Validated, optionally decompressed chunk ready for decoding or filtering (`SiftChunk`).
#[derive(Clone, Debug)]
pub struct OpenedChunk<'a> {
    pub cref: ChunkRef,
    pub idx: usize,
    pub enc: u16,
    pub nrows: usize,
    pub nnonnull: usize,
    raw: Cow<'a, [u8]>,
    validity_owned: Option<Vec<u8>>,
    validity_range: Option<(usize, usize)>,
    pub exc_hdr: Option<ExcHeader>,
    pub exc_entries: Vec<ExcEntry>,
    exc_payload_range: Option<(usize, usize)>,
    pub keyp_hdr: Option<KeyPresentHdr>,
    keyp_data_range: Option<(usize, usize)>,
    body_start: usize,
    pub(crate) part_dicts: Option<&'a PartDicts>,
}

impl<'a> OpenedChunk<'a> {
    /// Opens and validates chunk `idx` from `view` (`sift_chunk_open`).
    pub fn open<H: Host>(view: &GranuleView<'a>, idx: usize, host: &H) -> Result<Self, SiftError> {
        let cref = view.chunk_ref(idx)?;
        let enc = cref.base_enc();
        let nrows = if cref.is_elems() {
            let group_col = cref.elem_group_col();
            if group_col >= view.ncols() {
                return Err(corrupt(format!(
                    "element chunk names column {group_col}, out of bounds"
                )));
            }
            if view.col_ref(group_col)?.is_elems() {
                return Err(corrupt("array lengths column cannot itself hold elements"));
            }
            let gchunk = Self::open(view, group_col + 1, host)?;
            if gchunk.enc == CENC_LIST_LEN {
                let b = gchunk.body();
                if b.len() < 8 {
                    return Err(corrupt("LIST_LEN chunk shorter than header"));
                }
                let total = read_u32_le(b, 4)? as usize;
                if total > GRANULE_ROWS {
                    return Err(corrupt("array elements exceed GRANULE_ROWS"));
                }
                total
            } else {
                0
            }
        } else {
            view.nrows()
        };

        let raw_slice = view.chunk_bytes(idx)?;
        let raw: Cow<'a, [u8]> = if cref.is_compressed() {
            if raw_slice.len() < 8 {
                return Err(corrupt("wrapped chunk shorter than header"));
            }
            let alg_id = read_u32_le(raw_slice, 0)?;
            let raw_len = read_u32_le(raw_slice, 4)? as usize;
            let alg = CcAlg::from_u8(alg_id as u8).ok_or_else(|| {
                SiftError::unsupported(
                    format!("chunk compression {alg_id} is not available"),
                    "Install a build with lz4 and zstd.",
                )
            })?;
            let mut out = vec![0u8; raw_len];
            host_decompress(host, alg, &raw_slice[8..], &mut out)?;
            Cow::Owned(out)
        } else {
            Cow::Borrowed(raw_slice)
        };

        let len = raw.len();
        let mut pos = 0usize;
        let mut validity_owned = None;
        let mut validity_range = None;

        if (cref.flags & (CHUNK_ALL_VALID | CHUNK_ALL_NULL)) == 0 {
            if (cref.nnonnull as usize) > nrows
                || ((cref.enc & ENC_NULL_SPARSE) != 0 && (cref.enc & ENC_NONNULL_SPARSE) != 0)
            {
                return Err(corrupt("invalid chunk validity metadata"));
            }
            if (cref.enc & (ENC_NULL_SPARSE | ENC_NONNULL_SPARSE)) != 0 {
                let nulls = (cref.enc & ENC_NULL_SPARSE) != 0;
                if len - pos < 2 {
                    return Err(corrupt("sparse row list shorter than count"));
                }
                let listed = usize::from(read_u16_le(&raw, pos)?);
                let expected = if nulls {
                    nrows - (cref.nnonnull as usize)
                } else {
                    cref.nnonnull as usize
                };
                if listed != expected || 2 + 2 * listed > len - pos {
                    return Err(corrupt("sparse row list count mismatch"));
                }
                let bm_len = nrows.div_ceil(8);
                let mut bm = vec![if nulls { 0xFFu8 } else { 0u8 }; bm_len];
                if nulls && (nrows & 7) != 0 {
                    bm[bm_len - 1] &= (1u8 << (nrows & 7)) - 1;
                }
                let mut prev: Option<usize> = None;
                for i in 0..listed {
                    let row = usize::from(read_u16_le(&raw, pos + 2 + 2 * i)?);
                    if row >= nrows || prev.is_some_and(|p| row <= p) {
                        return Err(corrupt("sparse row list not strictly ascending"));
                    }
                    prev = Some(row);
                    if nulls {
                        bm[row >> 3] &= !(1u8 << (row & 7));
                    } else {
                        bm[row >> 3] |= 1u8 << (row & 7);
                    }
                }
                validity_owned = Some(bm);
                let adv = rup8(2 + 2 * listed);
                if adv > len - pos {
                    return Err(corrupt("sparse row list padding out of bounds"));
                }
                pos += adv;
            } else {
                let bm_bytes = nrows.div_ceil(8);
                let adv = rup8(bm_bytes);
                if adv > len - pos {
                    return Err(corrupt("validity bitmap shorter than nrows"));
                }
                validity_range = Some((pos, pos + bm_bytes));
                pos += adv;
            }
        }

        let mut exc_hdr = None;
        let mut exc_entries = Vec::new();
        let mut exc_payload_range = None;
        if (cref.flags & (CHUNK_HAS_OVERFLOW | CHUNK_HAS_KINDS)) != 0 {
            let h = ExcHeader::from_bytes(&raw[pos..])?;
            if usize::from(h.n_entries) > GRANULE_ROWS || nrows > GRANULE_ROWS {
                return Err(corrupt("exception entry count exceeds granule limit"));
            }
            let blen = h.block_len();
            if blen > len - pos {
                return Err(corrupt("exceptions block does not fit chunk"));
            }
            if (h.flags & EXC_KINDS_PACKED) != 0 {
                let (cc, _) =
                    open_cc_blob(&raw[pos + EXC_HDR_SIZE..pos + blen], nrows as u32, host)?;
                let mut tags = vec![0i64; nrows];
                cc.decode(&mut tags)?;
                for (r, &t) in tags.iter().enumerate() {
                    if !(0..=255).contains(&t) {
                        return Err(corrupt("packed exception kind out of u8 range"));
                    }
                    if t != 0 {
                        let tb = t as u8;
                        exc_entries.push(ExcEntry {
                            row_idx: r as u16,
                            kind: if matches!(tb, 1 | 6 | 7) { 2 } else { 1 },
                            tag: tb,
                            payload_off: 0,
                        });
                    }
                }
                if exc_entries.len() != usize::from(h.n_entries) {
                    return Err(corrupt("packed exception count mismatch"));
                }
            } else {
                let e_start = pos + EXC_HDR_SIZE + h.mask_bytes();
                let nent = usize::from(h.n_entries);
                let mut entries = Vec::with_capacity(nent + 1);
                for i in 0..=nent {
                    entries.push(ExcEntry::from_bytes(
                        &raw[e_start + i * EXC_ENTRY_SIZE..e_start + (i + 1) * EXC_ENTRY_SIZE],
                    )?);
                }
                for i in 0..nent {
                    if usize::from(entries[i].row_idx) >= nrows
                        || (i > 0 && entries[i].row_idx <= entries[i - 1].row_idx)
                        || entries[i + 1].payload_off < entries[i].payload_off
                    {
                        return Err(corrupt("exception entries out of order or out of bounds"));
                    }
                }
                if entries[nent].payload_off > h.payload_bytes {
                    return Err(corrupt("exception payloads exceed header length"));
                }
                if (h.flags & EXC_MASKED) != 0 {
                    for w in (nrows / 64)..EXC_MASK_WORDS {
                        let word = read_u64_le(&raw, pos + EXC_HDR_SIZE + w * 8)?;
                        let bad_mask = if w == nrows / 64 {
                            !((1u64 << (nrows & 63)) - 1)
                        } else {
                            u64::MAX
                        };
                        if (word & bad_mask) != 0 {
                            return Err(corrupt("exception mask names row past nrows"));
                        }
                    }
                }
                let p_start = e_start + (nent + 1) * EXC_ENTRY_SIZE;
                exc_payload_range = Some((p_start, p_start + (h.payload_bytes as usize)));
                exc_entries = entries;
            }
            exc_hdr = Some(h);
            pos += blen;
        }

        let mut keyp_hdr = None;
        let mut keyp_data_range = None;
        if (cref.enc & ENC_KEY_HAS_MASK) != 0 {
            let kh = KeyPresentHdr::from_bytes(&raw[pos..])?;
            let mode = KeyPresentMode::from_u16(kh.mode)
                .ok_or_else(|| corrupt("unknown key-present mode"))?;
            let bytes = match mode {
                KeyPresentMode::Bitmap => rup8(nrows.div_ceil(8)),
                KeyPresentMode::Array16 | KeyPresentMode::NegArray16 => {
                    rup8(2 * usize::from(kh.count))
                }
            };
            if usize::from(kh.count) > nrows
                || (kh.npresent as usize) > nrows
                || (mode == KeyPresentMode::Bitmap && usize::from(kh.count) != nrows)
                || KEY_PRESENT_HDR_SIZE + bytes > len - pos
            {
                return Err(corrupt("key-present mask does not fit chunk"));
            }
            let dstart = pos + KEY_PRESENT_HDR_SIZE;
            if mode != KeyPresentMode::Bitmap {
                let mut prev: Option<usize> = None;
                for i in 0..usize::from(kh.count) {
                    let row = usize::from(read_u16_le(&raw, dstart + 2 * i)?);
                    if row >= nrows || prev.is_some_and(|p| row <= p) {
                        return Err(corrupt("key-present row list not strictly ascending"));
                    }
                    prev = Some(row);
                }
            }
            keyp_hdr = Some(kh);
            keyp_data_range = Some((dstart, dstart + bytes));
            pos += KEY_PRESENT_HDR_SIZE + bytes;
        }

        if enc == CENC_ALL_NULL && cref.nnonnull != 0 {
            return Err(corrupt("ALL_NULL chunk has non-zero nnonnull"));
        }

        let chunk = Self {
            cref,
            idx,
            enc,
            nrows,
            nnonnull: cref.nnonnull as usize,
            raw,
            validity_owned,
            validity_range,
            exc_hdr,
            exc_entries,
            exc_payload_range,
            keyp_hdr,
            keyp_data_range,
            body_start: pos,
            part_dicts: view.dicts,
        };

        let expected_nn = if (cref.flags & CHUNK_ALL_NULL) != 0 {
            0
        } else if chunk.validity().is_none() {
            nrows
        } else {
            chunk.rank(nrows)
        };
        if chunk.nnonnull != expected_nn {
            return Err(corrupt(format!(
                "chunk says {} non-null rows, validity bitmap counts {expected_nn}",
                chunk.nnonnull
            )));
        }
        Ok(chunk)
    }

    #[inline]
    pub fn body(&self) -> &[u8] {
        &self.raw[self.body_start..]
    }

    #[inline]
    pub const fn is_framed(&self) -> bool {
        (self.cref.enc & ENC_FRAMED) != 0
    }

    #[inline]
    pub fn validity(&self) -> Option<&[u8]> {
        if let Some(v) = &self.validity_owned {
            Some(v.as_slice())
        } else if let Some((s, e)) = self.validity_range {
            Some(&self.raw[s..e])
        } else {
            None
        }
    }

    #[inline]
    pub fn keyp_data(&self) -> Option<&[u8]> {
        self.keyp_data_range.map(|(s, e)| &self.raw[s..e])
    }

    #[inline]
    pub fn exc_payload_slice(&self) -> Option<&[u8]> {
        self.exc_payload_range.map(|(s, e)| &self.raw[s..e])
    }

    #[inline]
    pub fn row_valid(&self, row: usize) -> bool {
        if (self.cref.flags & CHUNK_ALL_NULL) != 0 {
            return false;
        }
        match self.validity() {
            None => true,
            Some(bm) => ((bm[row >> 3] >> (row & 7)) & 1) != 0,
        }
    }

    /// Number of valid rows in `[0, row)` (`sift_chunk_rank`).
    pub fn rank(&self, row: usize) -> usize {
        if (self.cref.flags & CHUNK_ALL_NULL) != 0 {
            return 0;
        }
        let Some(bm) = self.validity() else {
            return row;
        };
        let mut total = 0usize;
        let full_bytes = row >> 3;
        let mut i = 0usize;
        while i + 8 <= full_bytes {
            let w = u64::from_le_bytes([
                bm[i],
                bm[i + 1],
                bm[i + 2],
                bm[i + 3],
                bm[i + 4],
                bm[i + 5],
                bm[i + 6],
                bm[i + 7],
            ]);
            total += w.count_ones() as usize;
            i += 8;
        }
        while i < full_bytes {
            total += bm[i].count_ones() as usize;
            i += 1;
        }
        let rem = row & 7;
        if rem != 0 {
            total += (bm[full_bytes] & ((1u8 << rem) - 1)).count_ones() as usize;
        }
        total
    }

    /// Incremental rank advance for ascending row lookups (`sift_chunk_rank_advance`).
    pub fn rank_advance(&self, cur_word: &mut usize, cur_rank: &mut usize, target: usize) -> usize {
        if (self.cref.flags & CHUNK_ALL_NULL) != 0 {
            return 0;
        }
        let Some(bm) = self.validity() else {
            return target;
        };
        let tw = target >> 6;
        let rem = target & 63;
        if *cur_word > tw {
            *cur_word = 0;
            *cur_rank = 0;
        }
        while *cur_word < tw {
            let off = *cur_word * 8;
            let w = u64::from_le_bytes([
                bm[off],
                bm[off + 1],
                bm[off + 2],
                bm[off + 3],
                bm[off + 4],
                bm[off + 5],
                bm[off + 6],
                bm[off + 7],
            ]);
            *cur_rank += w.count_ones() as usize;
            *cur_word += 1;
        }
        if rem == 0 {
            return *cur_rank;
        }
        let mut tail = [0u8; 8];
        let off = tw * 8;
        let avail = bm.len().saturating_sub(off).min(8);
        tail[..avail].copy_from_slice(&bm[off..off + avail]);
        let w = u64::from_le_bytes(tail);
        *cur_rank + (w & ((1u64 << rem) - 1)).count_ones() as usize
    }

    pub fn valid_ranks(&self, rows: &[u16]) -> Result<(Vec<u32>, Vec<bool>), SiftError> {
        let mut idx = Vec::new();
        let mut isnull = Vec::with_capacity(rows.len());
        let mut cur_word = 0usize;
        let mut cur_rank = 0usize;
        for &r in rows {
            let ru = usize::from(r);
            if ru >= self.nrows {
                return Err(corrupt("point read row out of bounds"));
            }
            let valid = self.row_valid(ru);
            isnull.push(!valid);
            if valid {
                let k = self.rank_advance(&mut cur_word, &mut cur_rank, ru);
                idx.push(k as u32);
            }
        }
        Ok((idx, isnull))
    }
}
