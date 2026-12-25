//! Partial / lazy granule I/O (`LazyGranule`, `sift_lazy_granule_load_framed`)
//! and `RangeZone` wire format mirroring `src/col/granule/part/{read,range_zone}.c`.

use std::sync::atomic::{AtomicU64, Ordering};

use sift_host::SiftError;

use crate::dec::GranuleView;
use crate::framed::frame_table_len;
use crate::{
    CHUNK_ALL_NULL, CHUNK_ALL_VALID, CHUNK_COMPRESSED, CHUNK_ELEMS, CHUNK_HAS_KINDS,
    CHUNK_HAS_OVERFLOW, ChunkFrameHdr, ChunkRef, ENC_FRAMED, ENC_KEY_ANY, FRAME_ROWS,
    GRANULE_HDR_PREFIX, GRANULE_MAGIC, GRANULE_ROWS, GranuleDesc, GranuleHeader, PartDicts,
    corrupt, granule_crc32c, put_i64_le, put_u16_le, put_u32_le, read_u32_le,
};

/// Minimum framed chunk byte size before `load_framed` performs partial frame I/O
/// (matches `ref->len > 8192` in `src/col/granule/part/read.c`).
pub const LAZY_FRAMED_MIN_BYTES: u32 = 8192;

/// Random-access byte source backing lazy granule reads.
pub trait ByteSource {
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError>;
}

/// Borrowed slice implementation of [`ByteSource`].
#[derive(Copy, Clone, Debug)]
pub struct SliceSource<'a> {
    data: &'a [u8],
}

impl<'a> SliceSource<'a> {
    #[inline]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.data.len()
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

impl ByteSource for SliceSource<'_> {
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let start = usize::try_from(off).map_err(|_| corrupt("read offset overflow"))?;
        let end = start
            .checked_add(dst.len())
            .ok_or_else(|| corrupt("read length overflow"))?;
        let slice = self
            .data
            .get(start..end)
            .ok_or_else(|| corrupt("byte source read past end"))?;
        dst.copy_from_slice(slice);
        Ok(())
    }
}

/// Instrumented [`ByteSource`] wrapper that counts exact bytes read and read operations.
#[derive(Debug)]
pub struct CountingSource<S> {
    inner: S,
    bytes_read: AtomicU64,
    read_ops: AtomicU64,
}

impl<S> CountingSource<S> {
    pub const fn new(inner: S) -> Self {
        Self {
            inner,
            bytes_read: AtomicU64::new(0),
            read_ops: AtomicU64::new(0),
        }
    }

    #[inline]
    pub fn bytes_read(&self) -> u64 {
        self.bytes_read.load(Ordering::Acquire)
    }

    #[inline]
    pub fn read_ops(&self) -> u64 {
        self.read_ops.load(Ordering::Acquire)
    }

    pub fn reset_counts(&self) {
        self.bytes_read.store(0, Ordering::Release);
        self.read_ops.store(0, Ordering::Release);
    }

    pub fn inner(&self) -> &S {
        &self.inner
    }
}

impl<S: ByteSource> ByteSource for CountingSource<S> {
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.inner.read_at(off, dst)?;
        self.bytes_read
            .fetch_add(dst.len() as u64, Ordering::AcqRel);
        self.read_ops.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
}

#[derive(Copy, Clone, Debug)]
struct ByteRange {
    off: u64,
    len: usize,
    dst_off: usize,
}

fn read_coalesced_ranges<S: ByteSource>(
    src: &S,
    ranges: &mut [ByteRange],
    rec: &mut [u8],
) -> Result<u64, SiftError> {
    if ranges.is_empty() {
        return Ok(0);
    }
    ranges.sort_unstable_by_key(|r| r.off);
    let mut merged: Vec<ByteRange> = Vec::with_capacity(ranges.len());
    for r in ranges.iter().copied() {
        if let Some(prev) = merged.last_mut() {
            let prev_end = prev.off + (prev.len as u64);
            if r.off <= prev_end {
                let new_end = prev_end.max(r.off + (r.len as u64));
                prev.len = (new_end - prev.off) as usize;
                continue;
            }
        }
        merged.push(r);
    }
    let mut total = 0u64;
    for r in merged {
        let end = r
            .dst_off
            .checked_add(r.len)
            .ok_or_else(|| corrupt("lazy read dst overflow"))?;
        if end > rec.len() {
            return Err(corrupt("lazy read range exceeds granule record"));
        }
        src.read_at(r.off, &mut rec[r.dst_off..end])?;
        total += r.len as u64;
    }
    Ok(total)
}

/// Lazy granule reader that loads only the header + chunk table on open, and
/// fetches only requested chunks or surviving 256-row frames (`SiftLazyGranule`).
#[derive(Clone, Debug)]
pub struct LazyGranule {
    desc: GranuleDesc,
    base: u64,
    prefix_len: usize,
    nchunks: usize,
    rec: Vec<u8>,
    loaded: Vec<bool>,
    hdr: GranuleHeader,
    chunks: Vec<ChunkRef>,
    /// Optional per-chunk loaded frame table flag.
    frame_table_loaded: Vec<bool>,
    /// Optional per-chunk bitmask of loaded 256-row frames (up to 256 frames).
    loaded_frames: Vec<[u64; 4]>,
    /// Minimum framed chunk size to use partial frame I/O (default `8192`).
    min_framed_bytes: u32,
}

impl LazyGranule {
    /// Opens a granule by reading ONLY its 16-byte header + chunk directory table
    /// (`sift_lazy_granule_open_desc`).
    pub fn open<S: ByteSource>(
        src: &S,
        section_base: u64,
        desc: GranuleDesc,
        ncols: usize,
    ) -> Result<Self, SiftError> {
        let nchunks = ncols + 1;
        let hdrlen = GranuleHeader::table_len(nchunks as u16);
        if desc.nrows == 0
            || usize::from(desc.nrows) > GRANULE_ROWS
            || (desc.data_len as usize) < hdrlen
        {
            return Err(corrupt("lazy granule descriptor out of bounds"));
        }
        let base = section_base
            .checked_add(desc.data_off)
            .ok_or_else(|| corrupt("lazy granule base offset overflow"))?;
        let mut rec = vec![0u8; desc.data_len as usize];
        src.read_at(base, &mut rec[..hdrlen])?;

        let hdr = GranuleHeader::from_bytes(&rec[..GRANULE_HDR_PREFIX])?;
        if hdr.magic != GRANULE_MAGIC
            || usize::from(hdr.nchunks) != nchunks
            || hdr.nrows != desc.nrows
        {
            return Err(corrupt("lazy granule header mismatch"));
        }
        if granule_crc32c(&rec[..hdrlen]) != desc.crc32c {
            return Err(corrupt("lazy granule header CRC32C mismatch"));
        }
        let chunks = parse_lazy_chunk_refs(&rec, hdrlen, nchunks)?;
        Ok(Self {
            desc,
            base,
            prefix_len: hdrlen,
            nchunks,
            rec,
            loaded: vec![false; nchunks],
            hdr,
            chunks,
            frame_table_loaded: vec![false; nchunks],
            loaded_frames: vec![[0u64; 4]; nchunks],
            min_framed_bytes: LAZY_FRAMED_MIN_BYTES,
        })
    }

    /// Overrides the minimum framed chunk byte size threshold (default 8192).
    pub fn with_min_framed_bytes(mut self, min_bytes: u32) -> Self {
        self.min_framed_bytes = min_bytes;
        self
    }

    #[inline]
    pub const fn desc(&self) -> GranuleDesc {
        self.desc
    }

    #[inline]
    pub const fn header(&self) -> GranuleHeader {
        self.hdr
    }

    #[inline]
    pub fn chunk_ref(&self, idx: usize) -> Option<ChunkRef> {
        self.chunks.get(idx).copied()
    }

    #[inline]
    pub fn is_chunk_loaded(&self, idx: usize) -> bool {
        self.loaded.get(idx).copied().unwrap_or(false)
    }

    /// Returns whether frame `f` of framed chunk `idx` has been loaded into `rec`.
    #[inline]
    pub fn is_frame_loaded(&self, idx: usize, frame: u32) -> bool {
        if self.is_chunk_loaded(idx) {
            return true;
        }
        let Some(mask) = self.loaded_frames.get(idx) else {
            return false;
        };
        let f = frame as usize;
        f < 256 && ((mask[f >> 6] >> (f & 63)) & 1) != 0
    }

    /// Loads full chunk bodies for `chunks` not yet loaded in one coalesced batch
    /// (`sift_lazy_granule_load`). Returns exact bytes read from `src`.
    pub fn load<S: ByteSource>(&mut self, src: &S, chunks: &[usize]) -> Result<u64, SiftError> {
        let mut ranges = Vec::with_capacity(chunks.len());
        for &c in chunks {
            if c >= self.nchunks {
                return Err(corrupt(format!("chunk {c} not in granule")));
            }
            if self.loaded[c] {
                continue;
            }
            self.loaded[c] = true;
            let r = self.chunks[c];
            let from = (r.off as usize).max(self.prefix_len);
            let end = (r.off as usize) + (r.len as usize);
            if from < end {
                ranges.push(ByteRange {
                    off: self.base + (from as u64),
                    len: end - from,
                    dst_off: from,
                });
            }
        }
        read_coalesced_ranges(src, &mut ranges, &mut self.rec)
    }

    /// Loads only the surviving 256-row frames for `rows` on framed chunks, falling
    /// back to full chunk load when unframed or when `>= 50%` of frames are touched
    /// (`sift_lazy_granule_load_framed`).
    ///
    /// Untouched frames are NEVER read from `src` or decoded. Returns
    /// `(bytes_read, sparse_decodes)`.
    pub fn load_framed<S: ByteSource>(
        &mut self,
        src: &S,
        chunks: &[usize],
        rows: &[u16],
    ) -> Result<(u64, u64), SiftError> {
        if rows.is_empty() || chunks.is_empty() {
            let b = self.load(src, chunks)?;
            return Ok((b, 0));
        }
        let mut ranges: Vec<ByteRange> = Vec::with_capacity(chunks.len() * 4);
        let mut bytes_read = 0u64;
        let mut sparse_decodes = 0u64;

        for &c in chunks {
            if c >= self.nchunks {
                return Err(corrupt(format!("chunk {c} not in granule")));
            }
            if self.loaded[c] {
                continue;
            }
            let r = self.chunks[c];
            let end = (r.off as usize) + (r.len as usize);
            let mut partial = false;

            if let Some((nframes, table)) =
                chunk_partial_frame_table(r.enc, r.flags, r.len, r.nnonnull, self.min_framed_bytes)
            {
                let mut need = [0u64; 4];
                let mut nf_need = 0u32;
                for &row in rows {
                    let f = u32::from(row) / (FRAME_ROWS as u32);
                    if f < nframes {
                        let w = (f >> 6) as usize;
                        let bit = 1u64 << (f & 63);
                        if (need[w] & bit) == 0 {
                            need[w] |= bit;
                            nf_need += 1;
                        }
                    }
                }
                if nf_need > 0 && nf_need * 2 < nframes {
                    let table_end = (r.off as usize) + table;
                    if !self.frame_table_loaded[c] && table_end > self.prefix_len {
                        let tfrom = (r.off as usize).max(self.prefix_len);
                        let mut tr = vec![ByteRange {
                            off: self.base + (tfrom as u64),
                            len: table_end - tfrom,
                            dst_off: tfrom,
                        }];
                        bytes_read += read_coalesced_ranges(src, &mut tr, &mut self.rec)?;
                        self.frame_table_loaded[c] = true;
                    }
                    let fhdr =
                        ChunkFrameHdr::from_bytes(&self.rec[r.off as usize..(r.off as usize) + 8])?;
                    if fhdr.frame_rows == FRAME_ROWS as u32 && fhdr.nframes == nframes {
                        let mut run_start = nframes;
                        let foff_base = (r.off as usize) + 8;
                        let max_payload = (r.len as usize) - table;
                        for f in 0..=nframes {
                            let want = f < nframes
                                && ((need[(f >> 6) as usize] >> (f & 63)) & 1) != 0
                                && ((self.loaded_frames[c][(f >> 6) as usize] >> (f & 63)) & 1)
                                    == 0;
                            if want {
                                if run_start == nframes {
                                    run_start = f;
                                }
                                self.loaded_frames[c][(f >> 6) as usize] |= 1u64 << (f & 63);
                            } else if run_start < nframes {
                                let lo =
                                    read_u32_le(&self.rec, foff_base + (run_start as usize) * 4)?
                                        as usize;
                                let hi =
                                    read_u32_le(&self.rec, foff_base + (f as usize) * 4)? as usize;
                                if lo <= hi && hi <= max_payload {
                                    let abs_lo = table_end + lo;
                                    let abs_hi = table_end + hi;
                                    let rfrom = abs_lo.max(self.prefix_len);
                                    if rfrom < abs_hi {
                                        ranges.push(ByteRange {
                                            off: self.base + (rfrom as u64),
                                            len: abs_hi - rfrom,
                                            dst_off: rfrom,
                                        });
                                    }
                                }
                                run_start = nframes;
                            }
                        }
                        partial = true;
                        sparse_decodes += 1;
                    }
                }
            }
            if !partial {
                self.loaded[c] = true;
                let from = (r.off as usize).max(self.prefix_len);
                if from < end {
                    ranges.push(ByteRange {
                        off: self.base + (from as u64),
                        len: end - from,
                        dst_off: from,
                    });
                }
            }
        }
        bytes_read += read_coalesced_ranges(src, &mut ranges, &mut self.rec)?;
        Ok((bytes_read, sparse_decodes))
    }

    /// Returns a [`GranuleView`] over the loaded record bytes.
    pub fn view<'a>(&'a self, dicts: Option<&'a PartDicts>) -> Result<GranuleView<'a>, SiftError> {
        GranuleView::open(&self.rec, Some(&self.desc), dicts)
    }

    #[inline]
    pub fn record_bytes(&self) -> &[u8] {
        &self.rec
    }
}

/// Exact 48-byte per-granule range-type zone map (`SiftRangeZone` in `part/range_zone.h`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RangeZone {
    pub granule: u32,
    pub col: u16,
    pub pad: u16,
    pub rtype: u32,
    pub nvalues: u32,
    pub min: [i64; 2],
    pub max: [i64; 2],
}

impl RangeZone {
    pub const WIRE_SIZE: usize = 48;

    pub fn to_bytes(self) -> [u8; Self::WIRE_SIZE] {
        let mut out = Vec::with_capacity(Self::WIRE_SIZE);
        put_u32_le(&mut out, self.granule);
        put_u16_le(&mut out, self.col);
        put_u16_le(&mut out, self.pad);
        put_u32_le(&mut out, self.rtype);
        put_u32_le(&mut out, self.nvalues);
        put_i64_le(&mut out, self.min[0]);
        put_i64_le(&mut out, self.min[1]);
        put_i64_le(&mut out, self.max[0]);
        put_i64_le(&mut out, self.max[1]);
        let mut arr = [0u8; Self::WIRE_SIZE];
        arr.copy_from_slice(&out);
        arr
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated SiftRangeZone"));
        }
        use sift_abi::bytes::{i64_at, u16_at, u32_at};
        Ok(Self {
            granule: u32_at(buf, 0),
            col: u16_at(buf, 4),
            pad: u16_at(buf, 6),
            rtype: u32_at(buf, 8),
            nvalues: u32_at(buf, 12),
            min: [i64_at(buf, 16), i64_at(buf, 24)],
            max: [i64_at(buf, 32), i64_at(buf, 40)],
        })
    }

    /// Returns `true` if a single-lane integer range `[lo, hi]` may overlap this zone.
    #[inline]
    pub const fn overlaps_i64(&self, lo: i64, hi: i64) -> bool {
        self.nvalues > 0 && !(self.max[0] < lo || self.min[0] > hi)
    }
}

/// Checks whether a framed chunk is eligible for partial frame loading, returning
/// `Some((nframes, frame_table_bytes))`.
pub fn chunk_partial_frame_table(
    enc: u16,
    flags: u16,
    len: u32,
    nnonnull: u32,
    min_framed_bytes: u32,
) -> Option<(u32, usize)> {
    const DISALLOWED_FLAGS: u16 =
        CHUNK_COMPRESSED | CHUNK_HAS_KINDS | CHUNK_HAS_OVERFLOW | CHUNK_ELEMS | CHUNK_ALL_NULL;
    if (enc & ENC_FRAMED) == 0
        || (flags & CHUNK_ALL_VALID) == 0
        || (flags & DISALLOWED_FLAGS) != 0
        || (enc & ENC_KEY_ANY) != 0
        || len <= min_framed_bytes
        || (nnonnull as usize) < FRAME_ROWS * 2
    {
        return None;
    }
    let nframes = (nnonnull as usize).div_ceil(FRAME_ROWS) as u32;
    let table = frame_table_len(nframes);
    if nframes <= 256 && (len as usize) > table {
        Some((nframes, table))
    } else {
        None
    }
}

fn parse_lazy_chunk_refs(
    rec: &[u8],
    hdrlen: usize,
    nchunks: usize,
) -> Result<Vec<ChunkRef>, SiftError> {
    let mut chunks = Vec::with_capacity(nchunks);
    for c in 0..nchunks {
        let off = GRANULE_HDR_PREFIX + c * 16;
        let cref = ChunkRef::from_bytes(&rec[off..off + 16])?;
        let end = (cref.off as usize)
            .checked_add(cref.len as usize)
            .ok_or_else(|| corrupt("chunk offset overflow"))?;
        if (cref.off & 7) != 0 || (cref.off as usize) < hdrlen || end > rec.len() {
            return Err(corrupt(format!(
                "chunk {c} of lazy granule lies outside it"
            )));
        }
        chunks.push(cref);
    }
    Ok(chunks)
}
