//! Body decoders on [`OpenedChunk`] for integer, float, dictionary, FSST,
//! string, JSONB, and fixed-16 encodings (`src/col/granule/dec.c`).

use sift_codec::{
    AlpChunk, AlpRd, CcChunk, FsstChunk, decode_float_bss_range, decode_float_bss_sel, decode_strs,
};
use sift_host::{Host, SiftError};

use crate::dec::{GranuleDict, GranuleView, OpenedChunk};
use crate::framed::{
    frames_f8_range, frames_f8_sel, frames_ints_range, frames_ints_sel, frames_strs_range,
    frames_strs_sel, open_cc_blob,
};
use crate::{
    CENC_ALL_NULL, CENC_ALP, CENC_ALP_RD, CENC_BOOL_BITS, CENC_DICT_CODE, CENC_FIXED16,
    CENC_FLOAT_BSS, CENC_FLOAT_RAW, CENC_INT_CONST, CENC_INT_DELTA, CENC_INT_FOR, CENC_INTERVAL16,
    CENC_KEY_PRESENT, CENC_LIST_LEN, CENC_NUM64, CENC_NUM128, CENC_RLE, CENC_STR_BLOCK,
    CENC_STR_FSST, CENC_STR_INLINE, CENC_STR_VIEW, CENC_UUID16, CHUNK_HAS_KINDS,
    CHUNK_HAS_OVERFLOW, DICT_GRANULE_MAX, DictKind, ENC_PART_DICT, PartDict, corrupt, read_i64_le,
    read_u32_le, read_u64_le, rup8,
};

impl<'a> OpenedChunk<'a> {
    /// Opens the underlying `0xC5` codec chunk for unframed integer-class encodings
    /// (`sift_chunk_cc_open`).
    pub fn open_cc<H: Host>(&self, host: &H) -> Result<Option<CcChunk<'_>>, SiftError> {
        if self.is_framed() {
            return Ok(None);
        }
        let skip = match self.enc {
            CENC_INT_FOR | CENC_INT_DELTA | CENC_RLE => 0usize,
            CENC_NUM64 => 8usize,
            CENC_LIST_LEN => 8 + rup8((self.nrows.div_ceil(64) + 1) * 4),
            _ => return Ok(None),
        };
        let body = self.body();
        if body.len() < skip {
            return Err(corrupt("integer chunk body shorter than prefix"));
        }
        let (cc, _) = open_cc_blob(&body[skip..], self.nnonnull as u32, host)?;
        Ok(Some(cc))
    }

    /// Decodes non-null integer range `[k0, k1)` (`sift_chunk_ints`).
    fn check_decode_range<T>(
        &self,
        k0: usize,
        k1: usize,
        out: &[T],
        kind: &str,
    ) -> Result<usize, SiftError> {
        if k0 > k1 || k1 > self.nnonnull {
            return Err(corrupt(format!("{kind} decode range out of bounds")));
        }
        let n = k1 - k0;
        if n > 0 && out.len() < n {
            return Err(corrupt(format!("{kind} output buffer too small")));
        }
        Ok(n)
    }

    pub fn decode_ints_range<H: Host>(
        &self,
        k0: usize,
        k1: usize,
        out: &mut [i64],
        host: &H,
    ) -> Result<(), SiftError> {
        let n = self.check_decode_range(k0, k1, out, "int")?;
        if n == 0 {
            return Ok(());
        }
        let body = self.body();
        match self.enc {
            CENC_ALL_NULL => Ok(()),
            CENC_KEY_PRESENT => {
                out[..n].fill(1);
                Ok(())
            }
            CENC_INT_CONST => {
                let v = read_i64_le(body, 0)?;
                out[..n].fill(v);
                Ok(())
            }
            CENC_INT_FOR | CENC_INT_DELTA | CENC_RLE => {
                if self.is_framed() {
                    frames_ints_range(body, self.nnonnull, k0, k1, &mut out[..n], host)
                } else {
                    let (cc, _) = open_cc_blob(body, self.nnonnull as u32, host)?;
                    if k0 == 0 && k1 == self.nnonnull {
                        cc.decode(&mut out[..n])
                    } else {
                        cc.decode_range(k0 as u32, &mut out[..n])
                    }
                }
            }
            CENC_NUM64 => {
                if body.len() < 8 {
                    return Err(corrupt("NUM64 body shorter than scale"));
                }
                let (cc, _) = open_cc_blob(&body[8..], self.nnonnull as u32, host)?;
                if k0 == 0 && k1 == self.nnonnull {
                    cc.decode(&mut out[..n])
                } else {
                    cc.decode_range(k0 as u32, &mut out[..n])
                }
            }
            CENC_BOOL_BITS => {
                if body.len() < k1.div_ceil(8) {
                    return Err(corrupt("BOOL_BITS body truncated"));
                }
                for (i, slot) in out[..n].iter_mut().enumerate() {
                    let pos = k0 + i;
                    *slot = i64::from((body[pos >> 3] >> (pos & 7)) & 1);
                }
                Ok(())
            }
            CENC_LIST_LEN => {
                let skip = 8 + rup8((self.nrows.div_ceil(64) + 1) * 4);
                if body.len() < skip {
                    return Err(corrupt("LIST_LEN body truncated"));
                }
                let (cc, _) = open_cc_blob(&body[skip..], self.nnonnull as u32, host)?;
                if k0 == 0 && k1 == self.nnonnull {
                    cc.decode(&mut out[..n])
                } else {
                    cc.decode_range(k0 as u32, &mut out[..n])
                }
            }
            other => Err(SiftError::unsupported(
                format!("chunk encoding {other} is not supported for integers"),
                "Upgrade or REINDEX the index.",
            )),
        }
    }

    /// Selective decode of non-null integer ranks `idx` (`sift_chunk_ints_sel`).
    pub fn decode_ints_sel<H: Host>(
        &self,
        idx: &[u32],
        out: &mut [i64],
        host: &H,
    ) -> Result<(), SiftError> {
        if idx.is_empty() {
            return Ok(());
        }
        if matches!(self.enc, CENC_INT_FOR | CENC_INT_DELTA | CENC_RLE) && self.is_framed() {
            return frames_ints_sel(self.body(), self.nnonnull, idx, out, host);
        }
        if let Some(cc) = self.open_cc(host)? {
            return cc.decode_sel(idx, out);
        }
        for (i, &k) in idx.iter().enumerate() {
            let ku = k as usize;
            self.decode_ints_range(ku, ku + 1, &mut out[i..i + 1], host)?;
        }
        Ok(())
    }

    /// Decodes non-null float range `[k0, k1)` (`sift_chunk_f8`).
    pub fn decode_f8_range<H: Host>(
        &self,
        k0: usize,
        k1: usize,
        out: &mut [f64],
        host: &H,
    ) -> Result<(), SiftError> {
        let n = self.check_decode_range(k0, k1, out, "float")?;
        if n == 0 {
            return Ok(());
        }
        let body = self.body();
        match self.enc {
            CENC_ALL_NULL => Ok(()),
            CENC_FLOAT_RAW => {
                if body.len() < k1 * 8 {
                    return Err(corrupt("FLOAT_RAW body truncated"));
                }
                for (i, slot) in out[..n].iter_mut().enumerate() {
                    let off = (k0 + i) * 8;
                    *slot = f64::from_le_bytes([
                        body[off],
                        body[off + 1],
                        body[off + 2],
                        body[off + 3],
                        body[off + 4],
                        body[off + 5],
                        body[off + 6],
                        body[off + 7],
                    ]);
                }
                Ok(())
            }
            CENC_ALP => {
                let alp = AlpChunk::open(body, self.nnonnull as u32, false, host)?;
                alp.decode_range(k0 as u32, &mut out[..n])
            }
            CENC_ALP_RD => {
                let rd = AlpRd::open(body, self.nnonnull as u32)?;
                rd.decode_range(k0 as u32, &mut out[..n])
            }
            CENC_FLOAT_BSS => {
                if self.is_framed() {
                    frames_f8_range(body, self.nnonnull, k0, k1, &mut out[..n], host)
                } else {
                    decode_float_bss_range(body, self.nnonnull, k0, &mut out[..n])
                }
            }
            other => Err(SiftError::unsupported(
                format!("chunk encoding {other} is not supported for floats"),
                "Upgrade or REINDEX the index.",
            )),
        }
    }

    /// Selective decode of non-null float ranks `idx` (`sift_chunk_f8_sel`).
    pub fn decode_f8_sel<H: Host>(
        &self,
        idx: &[u32],
        out: &mut [f64],
        host: &H,
    ) -> Result<(), SiftError> {
        if idx.is_empty() {
            return Ok(());
        }
        let body = self.body();
        match self.enc {
            CENC_ALP => {
                let alp = AlpChunk::open(body, self.nnonnull as u32, false, host)?;
                alp.decode_sel(idx, out)
            }
            CENC_ALP_RD => {
                let rd = AlpRd::open(body, self.nnonnull as u32)?;
                rd.decode_sel(idx, out)
            }
            CENC_FLOAT_BSS if self.is_framed() => {
                frames_f8_sel(body, self.nnonnull, idx, out, host)
            }
            CENC_FLOAT_BSS => decode_float_bss_sel(body, self.nnonnull, idx, out),
            _ => {
                for (i, &k) in idx.iter().enumerate() {
                    let ku = k as usize;
                    self.decode_f8_range(ku, ku + 1, &mut out[i..i + 1], host)?;
                }
                Ok(())
            }
        }
    }

    pub(crate) fn part_dict(&self, kind: DictKind) -> Result<&'a PartDict, SiftError> {
        let col = self.idx.saturating_sub(1);
        self.part_dicts
            .and_then(|ds| ds.find(col, kind))
            .ok_or_else(|| {
                corrupt(format!(
                    "column {col} requires a part dictionary of kind {kind:?}"
                ))
            })
    }

    /// Opens the dictionary and returns `(dict, codes_slice)` for a `DICT_CODE` chunk
    /// (`sift_chunk_dict`).
    pub fn open_dict<H: Host>(&self, host: &H) -> Result<(GranuleDict, &[u8]), SiftError> {
        let body = self.body();
        if (self.cref.enc & ENC_PART_DICT) != 0 {
            let pd = self.part_dict(DictKind::Str)?;
            return Ok((
                GranuleDict {
                    off: pd.off.clone(),
                    bytes: pd.bytes.clone(),
                    from_part: true,
                },
                body,
            ));
        }
        if body.len() < 16 {
            return Err(corrupt("dictionary chunk shorter than header"));
        }
        let nd = read_u32_le(body, 0)? as usize;
        if nd > DICT_GRANULE_MAX {
            return Err(corrupt(format!("granule dictionary has {nd} entries")));
        }
        let blen = read_u32_le(body, 8)? as usize;
        let whole = 8usize
            .checked_add(rup8(blen))
            .ok_or_else(|| corrupt("dictionary blob overflow"))?;
        if 8 + whole > body.len() {
            return Err(corrupt("dictionary string list truncated"));
        }
        let (off, bytes) = decode_strs(&body[16..16 + blen], nd as u32, host)?;
        Ok((
            GranuleDict {
                off,
                bytes,
                from_part: false,
            },
            &body[8 + whole..],
        ))
    }

    /// Opens an `FSST` chunk reader (`FsstChunk`) for `CENC_STR_FSST`.
    pub fn open_fsst<H: Host>(&self, host: &H) -> Result<FsstChunk<'_>, SiftError> {
        let ext = if (self.cref.enc & ENC_PART_DICT) != 0 {
            let pd = self.part_dict(DictKind::Fsst)?;
            Some(
                pd.fsst
                    .as_ref()
                    .ok_or_else(|| corrupt("part FSST dictionary missing table"))?,
            )
        } else {
            None
        };
        FsstChunk::open(self.body(), self.nnonnull as u32, ext, false, host)
    }

    /// Decodes non-null strings in `[k0, k1)` (`sift_chunk_strs`).
    pub fn decode_strs_range<H: Host>(
        &self,
        k0: usize,
        k1: usize,
        host: &H,
    ) -> Result<Vec<Vec<u8>>, SiftError> {
        if k0 > k1 || k1 > self.nnonnull {
            return Err(corrupt("string decode range out of bounds"));
        }
        let n = k1 - k0;
        if n == 0 {
            return Ok(Vec::new());
        }
        let body = self.body();
        match self.enc {
            CENC_ALL_NULL => Ok(Vec::new()),
            CENC_STR_INLINE => {
                let table = (self.nnonnull + 1) * 4;
                if body.len() < table {
                    return Err(corrupt("STR_INLINE offset table truncated"));
                }
                let mut out = Vec::with_capacity(n);
                for k in k0..k1 {
                    let s = read_u32_le(body, k * 4)? as usize;
                    let e = read_u32_le(body, (k + 1) * 4)? as usize;
                    if e < s || e > body.len() - table {
                        return Err(corrupt("STR_INLINE offset out of bounds"));
                    }
                    out.push(body[table + s..table + e].to_vec());
                }
                Ok(out)
            }
            CENC_STR_VIEW => {
                let table = self.nnonnull * 16;
                if body.len() < table {
                    return Err(corrupt("STR_VIEW table truncated"));
                }
                let heap = &body[table..];
                let mut out = Vec::with_capacity(n);
                for k in k0..k1 {
                    let v = &body[k * 16..(k + 1) * 16];
                    let slen = read_u32_le(v, 0)? as usize;
                    if slen <= 12 {
                        out.push(v[4..4 + slen].to_vec());
                    } else {
                        let off = read_u64_le(v, 8)? as usize;
                        let end = off
                            .checked_add(slen)
                            .ok_or_else(|| corrupt("STR_VIEW heap overflow"))?;
                        if end > heap.len() {
                            return Err(corrupt("STR_VIEW heap slice out of bounds"));
                        }
                        out.push(heap[off..end].to_vec());
                    }
                }
                Ok(out)
            }
            CENC_STR_BLOCK => {
                if self.is_framed() {
                    let (offs, bytes) = frames_strs_range(body, self.nnonnull, k0, k1, host)?;
                    Ok(split_strs(&offs, &bytes))
                } else {
                    if body.len() < 8 {
                        return Err(corrupt("STR_BLOCK shorter than length prefix"));
                    }
                    let blen = read_u32_le(body, 0)? as usize;
                    if 8 + blen > body.len() {
                        return Err(corrupt("STR_BLOCK blob out of bounds"));
                    }
                    let (offs, bytes) =
                        decode_strs(&body[8..8 + blen], self.nnonnull as u32, host)?;
                    let mut out = Vec::with_capacity(n);
                    for k in k0..k1 {
                        out.push(bytes[offs[k] as usize..offs[k + 1] as usize].to_vec());
                    }
                    Ok(out)
                }
            }
            CENC_STR_FSST => {
                let fsst = self.open_fsst(host)?;
                let (bytes, offs) = fsst.decode_range(k0 as u32, k1 as u32)?;
                Ok(split_strs(&offs, &bytes))
            }
            CENC_DICT_CODE => {
                let (dict, codes_buf) = self.open_dict(host)?;
                let (cc, _) = open_cc_blob(codes_buf, self.nnonnull as u32, host)?;
                let mut codes = vec![0i64; n];
                if k0 == 0 && k1 == self.nnonnull {
                    cc.decode(&mut codes)?;
                } else {
                    cc.decode_range(k0 as u32, &mut codes)?;
                }
                let mut out = Vec::with_capacity(n);
                for &code in &codes {
                    let cu =
                        u32::try_from(code).map_err(|_| corrupt("negative dictionary code"))?;
                    let s = dict
                        .get(cu)
                        .ok_or_else(|| corrupt("dictionary code past end of dictionary"))?;
                    out.push(s.to_vec());
                }
                Ok(out)
            }
            CENC_UUID16 | CENC_NUM128 | CENC_INTERVAL16 => {
                if body.len() < k1 * 16 {
                    return Err(corrupt("fixed16 chunk truncated"));
                }
                let mut out = Vec::with_capacity(n);
                for k in k0..k1 {
                    out.push(body[k * 16..(k + 1) * 16].to_vec());
                }
                Ok(out)
            }
            CENC_FIXED16 => {
                let (lo_cc, whole) = open_cc_blob(body, self.nnonnull as u32, host)?;
                let (hi_cc, _) = open_cc_blob(&body[whole..], self.nnonnull as u32, host)?;
                let mut lo = vec![0i64; n];
                let mut hi = vec![0i64; n];
                lo_cc.decode_range(k0 as u32, &mut lo)?;
                hi_cc.decode_range(k0 as u32, &mut hi)?;
                let mut out = Vec::with_capacity(n);
                for i in 0..n {
                    let mut v = Vec::with_capacity(16);
                    v.extend_from_slice(&lo[i].to_le_bytes());
                    v.extend_from_slice(&hi[i].to_le_bytes());
                    out.push(v);
                }
                Ok(out)
            }
            other => Err(SiftError::unsupported(
                format!("chunk encoding {other} is not supported for strings"),
                "Upgrade or REINDEX the index.",
            )),
        }
    }

    /// Selective decode of non-null string ranks `idx` (`sift_chunk_strs_sel`).
    pub fn decode_strs_sel<H: Host>(
        &self,
        idx: &[u32],
        host: &H,
    ) -> Result<Vec<Vec<u8>>, SiftError> {
        if idx.is_empty() {
            return Ok(Vec::new());
        }
        let body = self.body();
        match self.enc {
            CENC_STR_BLOCK if self.is_framed() => {
                let (offs, bytes) = frames_strs_sel(body, self.nnonnull, idx, host)?;
                Ok(split_strs(&offs, &bytes))
            }
            CENC_STR_FSST => {
                let fsst = self.open_fsst(host)?;
                let (bytes, offs) = fsst.decode_sel(idx)?;
                Ok(split_strs(&offs, &bytes))
            }
            CENC_DICT_CODE => {
                let (dict, codes_buf) = self.open_dict(host)?;
                let (cc, _) = open_cc_blob(codes_buf, self.nnonnull as u32, host)?;
                let mut codes = vec![0i64; idx.len()];
                cc.decode_sel(idx, &mut codes)?;
                let mut out = Vec::with_capacity(idx.len());
                for &code in &codes {
                    let cu =
                        u32::try_from(code).map_err(|_| corrupt("negative dictionary code"))?;
                    let s = dict
                        .get(cu)
                        .ok_or_else(|| corrupt("dictionary code past end of dictionary"))?;
                    out.push(s.to_vec());
                }
                Ok(out)
            }
            CENC_FIXED16 => {
                let (lo_cc, whole) = open_cc_blob(body, self.nnonnull as u32, host)?;
                let (hi_cc, _) = open_cc_blob(&body[whole..], self.nnonnull as u32, host)?;
                let mut lo = vec![0i64; idx.len()];
                let mut hi = vec![0i64; idx.len()];
                lo_cc.decode_sel(idx, &mut lo)?;
                hi_cc.decode_sel(idx, &mut hi)?;
                let mut out = Vec::with_capacity(idx.len());
                for i in 0..idx.len() {
                    let mut v = Vec::with_capacity(16);
                    v.extend_from_slice(&lo[i].to_le_bytes());
                    v.extend_from_slice(&hi[i].to_le_bytes());
                    out.push(v);
                }
                Ok(out)
            }
            _ => {
                let mut out = Vec::with_capacity(idx.len());
                for &k in idx {
                    let ku = k as usize;
                    let mut one = self.decode_strs_range(ku, ku + 1, host)?;
                    if let Some(s) = one.pop() {
                        out.push(s);
                    }
                }
                Ok(out)
            }
        }
    }
}

fn split_strs(offs: &[u32], bytes: &[u8]) -> Vec<Vec<u8>> {
    let n = offs.len().saturating_sub(1);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        out.push(bytes[offs[i] as usize..offs[i + 1] as usize].to_vec());
    }
    out
}

/// Streaming reader over a chunk's exceptions (`SiftExcReader`).
#[derive(Clone, Debug)]
pub struct ExcReader<'a> {
    chunk: Option<OpenedChunk<'a>>,
    cursor: usize,
}

impl<'a> ExcReader<'a> {
    pub fn open<H: Host>(view: &GranuleView<'a>, col: usize, host: &H) -> Result<Self, SiftError> {
        let r = view.col_ref(col)?;
        if (r.flags & (CHUNK_HAS_OVERFLOW | CHUNK_HAS_KINDS)) == 0 {
            return Ok(Self {
                chunk: None,
                cursor: 0,
            });
        }
        let chunk = view.open_col(col, host)?;
        Ok(Self {
            chunk: Some(chunk),
            cursor: 0,
        })
    }

    fn seek(&mut self, row: u32) -> Option<usize> {
        let c = self.chunk.as_ref()?;
        let n = c.exc_hdr.map_or(0, |h| usize::from(h.n_entries));
        if n == 0 {
            return None;
        }
        let entries = &c.exc_entries[..n];
        let mut lo = 0usize;
        let mut hi = n;
        if self.cursor < n && u32::from(entries[self.cursor].row_idx) < row {
            let mut step = 1usize;
            lo = self.cursor + 1;
            while lo + step - 1 < n && u32::from(entries[lo + step - 1].row_idx) < row {
                lo += step;
                step <<= 1;
            }
            hi = n.min(lo + step);
        } else if self.cursor < n {
            hi = self.cursor + 1;
        }
        let rel = entries[lo..hi].partition_point(|e| u32::from(e.row_idx) < row);
        let pos = lo + rel;
        self.cursor = pos;
        if pos >= n || u32::from(entries[pos].row_idx) != row {
            return None;
        }
        self.cursor = pos + 1;
        Some(pos)
    }

    pub fn tag_at(&mut self, row: u32) -> u8 {
        let Some(pos) = self.seek(row) else {
            return 0;
        };
        self.chunk.as_ref().map_or(0, |c| c.exc_entries[pos].tag)
    }

    pub fn payload_at(&mut self, row: u32) -> Option<&[u8]> {
        let pos = self.seek(row)?;
        let c = self.chunk.as_ref()?;
        let payloads = c.exc_payload_slice()?;
        let start = c.exc_entries[pos].payload_off as usize;
        let end = c.exc_entries.get(pos + 1)?.payload_off as usize;
        if end <= start {
            None
        } else {
            payloads.get(start..end)
        }
    }
}
