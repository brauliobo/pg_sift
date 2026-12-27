//! `SIFT_CENC_STR_FSST` granule string chunk encoder, `FSCP` 256-row sparse
//! checkpoint reader, and compressed equality / IN / prefix filtering.

use sift_abi::align::align8;

use sift_host::{Host, SiftError};

use crate::chunk::{CcChunk, CcKind, encode_chunk};
use crate::policy::CcPolicy;
use crate::{corrupt, pad8, put_u32_le, read_u32_le};

use super::FsstTable;

/// Rows per sparse FSST checkpoint frame (`SIFT_FSST_CHECKPOINT_ROWS`).
pub(crate) const FSST_CHECKPOINT_ROWS: u32 = 256;
/// Magic word at `index[0]` of the sparse checkpoint array (`"FSCP"`).
pub(crate) const FSST_CHECKPOINT_MAGIC: u32 = 0x4653_4350;

/// Encodes `strings` into an `SIFT_CENC_STR_FSST` chunk body with optional
/// inline symbol table and `FSCP` 256-row sparse checkpoints (`put_fsst` / `put_fsst_payload`).
pub fn encode_fsst_chunk<H: Host>(
    out: &mut Vec<u8>,
    strings: &[&[u8]],
    external_table: Option<&FsstTable>,
    pol: &CcPolicy,
    host: &H,
) -> Result<(), SiftError> {
    let trained;
    let table = match external_table {
        Some(t) => t,
        None => {
            trained = FsstTable::train(strings).0;
            &trained
        }
    };

    let raw_total: u64 = strings.iter().map(|s| s.len() as u64).sum();
    let raw_bytes = u32::try_from(raw_total).map_err(|_| {
        SiftError::limit(
            "FSST chunk raw bytes exceed 4 GiB",
            "Split strings across multiple chunks.",
        )
    })?;

    let mut enc = Vec::with_capacity(raw_bytes as usize);
    let mut coded_lens = Vec::with_capacity(strings.len());
    for &s in strings {
        let cl = table.encode(s, &mut enc);
        coded_lens.push(cl as i64);
    }
    let coded_bytes = u32::try_from(enc.len()).map_err(|_| {
        SiftError::limit(
            "FSST chunk coded bytes exceed 4 GiB",
            "Split strings across multiple chunks.",
        )
    })?;

    if external_table.is_none() {
        table.write_table(out);
    }

    put_u32_le(out, raw_bytes);
    put_u32_le(out, coded_bytes);

    let mut lens_blob = Vec::new();
    encode_chunk(&mut lens_blob, CcKind::Int, &coded_lens, None, pol, host)?;
    put_u32_le(out, lens_blob.len() as u32);
    put_u32_le(out, 0);
    out.extend_from_slice(&lens_blob);
    pad8(out);

    out.extend_from_slice(&enc);
    out.push(0); // 1 NUL pad byte matching `enc_str.c:put_fsst_payload`
    pad8(out);

    if strings.len() > FSST_CHECKPOINT_ROWS as usize {
        put_u32_le(out, FSST_CHECKPOINT_MAGIC);
        let mut at = 0u32;
        for (k, &cl) in coded_lens.iter().enumerate() {
            if k > 0 && k % (FSST_CHECKPOINT_ROWS as usize) == 0 {
                put_u32_le(out, at);
            }
            at = at.wrapping_add(cl as u32);
        }
        pad8(out);
    }
    Ok(())
}

/// Validated reader for an `SIFT_CENC_STR_FSST` chunk (`SiftFsstChunk`).
#[derive(Debug)]
#[allow(dead_code)]
pub struct FsstChunk<'a> {
    table: TableRef<'a>,
    lens: CcChunk<'a>,
    coded: &'a [u8],
    raw_bytes: u32,
    coded_bytes: u32,
    checkpoints: Option<Vec<u32>>,
}

#[derive(Debug)]
enum TableRef<'a> {
    Owned(Box<FsstTable>),
    Borrowed(&'a FsstTable),
}

impl TableRef<'_> {
    #[inline]
    fn as_table(&self) -> &FsstTable {
        match self {
            Self::Owned(t) => t,
            Self::Borrowed(t) => t,
        }
    }
}

impl<'a> FsstChunk<'a> {
    /// Opens and validates an `SIFT_CENC_STR_FSST` chunk body (`sift_fsst_chunk_open`).
    pub fn open<H: Host>(
        body: &'a [u8],
        nn: u32,
        external_table: Option<&'a FsstTable>,
        verify: bool,
        host: &H,
    ) -> Result<Self, SiftError> {
        let (table, at) = match external_table {
            Some(t) => (TableRef::Borrowed(t), 0usize),
            None => {
                let (t, consumed) = FsstTable::read_table(body)?;
                (TableRef::Owned(Box::new(t)), consumed)
            }
        };
        if body.len().saturating_sub(at) < 16 {
            return Err(corrupt("FSST chunk header truncated"));
        }
        let raw_bytes = read_u32_le(body, at)?;
        let coded_bytes = read_u32_le(body, at + 4)?;
        let cc_len = read_u32_le(body, at + 8)? as usize;
        let whole = 8usize
            .checked_add(align8(cc_len))
            .ok_or_else(|| corrupt("FSST lengths blob overflow"))?;
        let blob_start = at + 8;
        if whole > body.len() - blob_start {
            return Err(corrupt("FSST lengths blob truncated"));
        }
        let coded_start = blob_start + whole;
        let avail_after = body.len() - coded_start;
        if (coded_bytes as usize) >= avail_after
            || u64::from(coded_bytes) > u64::from(raw_bytes) * 2
        {
            return Err(corrupt("FSST coded bytes length out of bounds"));
        }

        let lens = CcChunk::open_rows(
            &body[blob_start + 8..blob_start + 8 + cc_len],
            verify,
            nn,
            host,
        )?;
        let coded = &body[coded_start..coded_start + (coded_bytes as usize)];

        let cat = coded_start
            .checked_add(align8((coded_bytes as usize) + 1))
            .ok_or_else(|| corrupt("FSST checkpoint offset overflow"))?;
        let count = nn.div_ceil(FSST_CHECKPOINT_ROWS) as usize;
        let checkpoints = if count > 1 && cat.checked_add(align8(count * 4)) == Some(body.len()) {
            let magic = read_u32_le(body, cat)?;
            if magic != FSST_CHECKPOINT_MAGIC {
                return Err(corrupt("the string checkpoints of a chunk are damaged"));
            }
            let mut idx = Vec::with_capacity(count);
            idx.push(0u32);
            let mut prev = 0u32;
            for k in 1..count {
                let off = read_u32_le(body, cat + k * 4)?;
                if off < prev || off > coded_bytes {
                    return Err(corrupt("a string checkpoint is past the end of its chunk"));
                }
                idx.push(off);
                prev = off;
            }
            Some(idx)
        } else {
            None
        };

        Ok(Self {
            table,
            lens,
            coded,
            raw_bytes,
            coded_bytes,
            checkpoints,
        })
    }

    #[inline]
    pub fn table(&self) -> &FsstTable {
        self.table.as_table()
    }

    #[inline]
    pub fn nrows(&self) -> u32 {
        self.lens.nrows()
    }

    fn frame_offsets(&self, frame: usize, cnt: u32) -> Result<Vec<u32>, SiftError> {
        let base = (frame as u32) * FSST_CHECKPOINT_ROWS;
        let mut lens = vec![0i64; cnt as usize];
        self.lens.decode_range(base, &mut lens)?;
        let start_off = match &self.checkpoints {
            Some(cp) if frame > 0 => cp[frame],
            _ => 0,
        };
        let mut off = Vec::with_capacity(cnt as usize + 1);
        off.push(start_off);
        let mut cur = start_off;
        for &l in &lens {
            if l < 0 || (l as u64) > u64::from(self.coded_bytes - cur) {
                return Err(corrupt("a coded string is past the end of its chunk"));
            }
            cur += l as u32;
            off.push(cur);
        }
        Ok(off)
    }

    fn all_offsets(&self) -> Result<(Vec<u32>, Vec<u32>), SiftError> {
        let nn = self.nrows() as usize;
        let mut clen_i64 = vec![0i64; nn];
        self.lens.decode(&mut clen_i64)?;
        let mut off = Vec::with_capacity(nn + 1);
        let mut clen = Vec::with_capacity(nn);
        off.push(0u32);
        let mut cur = 0u32;
        for &l in &clen_i64 {
            if l < 0 || (l as u64) > u64::from(self.coded_bytes - cur) {
                return Err(corrupt("a coded string is past the end of its chunk"));
            }
            let lu = l as u32;
            clen.push(lu);
            cur += lu;
            off.push(cur);
        }
        if cur != self.coded_bytes {
            return Err(corrupt("the coded string lengths do not match their chunk"));
        }
        Ok((off, clen))
    }

    fn selected_offsets(&self, idx: &[u32]) -> Result<(Vec<u32>, Vec<u32>), SiftError> {
        let nn = self.nrows();
        for &r in idx {
            if r >= nn {
                return Err(corrupt(format!(
                    "string {r} is read of a chunk that holds {nn}"
                )));
            }
        }
        if self.checkpoints.is_none() {
            let (off, clen) = self.all_offsets()?;
            let mut starts = Vec::with_capacity(idx.len());
            let mut lens = Vec::with_capacity(idx.len());
            for &r in idx {
                starts.push(off[r as usize]);
                lens.push(clen[r as usize]);
            }
            return Ok((starts, lens));
        }

        let mut starts = vec![0u32; idx.len()];
        let mut lens = vec![0u32; idx.len()];
        let mut i = 0usize;
        while i < idx.len() {
            let frame = (idx[i] / FSST_CHECKPOINT_ROWS) as usize;
            let base = (frame as u32) * FSST_CHECKPOINT_ROWS;
            let frame_end = base + FSST_CHECKPOINT_ROWS;
            let mut top = idx[i];
            let mut end = i + 1;
            while end < idx.len() && idx[end] >= base && idx[end] < frame_end {
                top = top.max(idx[end]);
                end += 1;
            }
            let off = self.frame_offsets(frame, top - base + 1)?;
            while i < end {
                let rel = (idx[i] - base) as usize;
                starts[i] = off[rel];
                lens[i] = off[rel + 1] - off[rel];
                i += 1;
            }
        }
        Ok((starts, lens))
    }

    /// Decodes strings in `[k0, k1)` returning `(out_bytes, out_offsets[0..=k1-k0])`.
    pub fn decode_range(&self, k0: u32, k1: u32) -> Result<(Vec<u8>, Vec<u32>), SiftError> {
        let nn = self.nrows();
        if k0 > k1 || k1 > nn {
            return Err(corrupt("FSST range out of bounds"));
        }
        let n = (k1 - k0) as usize;
        if n == 0 {
            return Ok((Vec::new(), vec![0]));
        }
        let idx: Vec<u32> = (k0..k1).collect();
        let (starts, lens) = self.selected_offsets(&idx)?;
        let base = starts[0];
        let mut rel_off = Vec::with_capacity(n + 1);
        rel_off.push(0u32);
        let mut acc = 0u32;
        for k in 0..n {
            if u64::from(base) + u64::from(acc) != u64::from(starts[k]) {
                return Err(corrupt(
                    "the string checkpoints of a chunk do not follow its coded lengths",
                ));
            }
            acc = acc
                .checked_add(lens[k])
                .ok_or_else(|| corrupt("FSST offset overflow"))?;
            rel_off.push(acc);
        }
        if u64::from(base) + u64::from(acc) > u64::from(self.coded_bytes) {
            return Err(corrupt("a coded string is past the end of its chunk"));
        }
        let mut out_bytes = Vec::new();
        let mut out_off = Vec::new();
        self.table().decode_strs(
            &self.coded[base as usize..],
            &rel_off,
            &mut out_bytes,
            &mut out_off,
        )?;
        Ok((out_bytes, out_off))
    }

    /// Decodes all strings in the chunk.
    pub fn decode_all(&self) -> Result<(Vec<u8>, Vec<u32>), SiftError> {
        self.decode_range(0, self.nrows())
    }

    /// Decodes selected rows `idx` using 256-row sparse checkpoints.
    pub fn decode_sel(&self, idx: &[u32]) -> Result<(Vec<u8>, Vec<u32>), SiftError> {
        if idx.is_empty() {
            return Ok((Vec::new(), vec![0]));
        }
        let (starts, lens) = self.selected_offsets(idx)?;
        let mut out_bytes = Vec::new();
        let mut out_off = Vec::with_capacity(idx.len() + 1);
        out_off.push(0);
        for (&s, &l) in starts.iter().zip(lens.iter()) {
            let end = (s as usize)
                .checked_add(l as usize)
                .ok_or_else(|| corrupt("FSST coded string range overflow"))?;
            if end > self.coded.len() {
                return Err(corrupt("FSST coded string out of bounds"));
            }
            self.table()
                .decode(&self.coded[s as usize..end], &mut out_bytes)?;
            out_off.push(out_bytes.len() as u32);
        }
        Ok((out_bytes, out_off))
    }
}
