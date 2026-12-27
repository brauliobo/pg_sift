//! Safe chunked scope-route section reader (16-slot LRU chunk cache, 128-entry
//! index cache, ZSTD decompression, byte-plane un-transpose, CRC32C verification)
//! and router/member-probe helpers replacing stateful C logic in
//! `src/col/f2/scope/route.c`.

use crate::chunk_planes::{ScopePlaneSpan, chunk_planes, spans_valid};

pub(crate) const ROUTE_SECTIONS_CAP: usize = 32;

pub const ROUTE_PACK_CHUNKED: u8 = 3;
pub(crate) const ROUTE_PACK_CHUNKED64: u8 = 4;
pub(crate) const ROUTE_CHUNK_PLANES: u32 = 1u32 << 31;
pub(crate) const ROUTE_CHUNK_BYTES: usize = 64 * 1024;
pub(crate) const ROUTE_CHUNK_SLOTS: usize = 16;
pub(crate) const ROUTE_INDEX_SLOTS: usize = 128;
pub(crate) const ROUTE_MAX_SHARE_PCT: u64 = 60;

/// One parsed chunk directory entry (32-bit or 64-bit offset widened to `u64`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RouteChunkDir {
    pub off: u64,
    pub len: u32,
    pub crc: u32,
}

/// Errors returned by `SafeRouteReader`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RouteReaderErr<E> {
    Corrupt(&'static str),
    Host(E),
}

/// Safe chunked reader for `SEC_SCOPE_HDR` chunked-v3/v4 scope route objects.
#[derive(Clone, Debug)]
pub struct SafeRouteReader {
    sec_len: u64,
    rawlen: u64,
    nchunks: u32,
    wide: bool,
    spans: Vec<ScopePlaneSpan>,
    index_first: u32,
    index: Vec<RouteChunkDir>,
    tick: u64,
    slots: Vec<Option<(u32, u64, Vec<u8>)>>,
    packed: Vec<u8>,
}

impl SafeRouteReader {
    /// Opens and validates the chunked header and plane spans from `sec_len` bytes.
    pub fn open<E>(
        sec_len: u64,
        mut read_sec: impl FnMut(u64, &mut [u8]) -> Result<(), E>,
    ) -> Result<Option<Self>, E> {
        if sec_len < 8 {
            return Ok(None);
        }
        let mut hdr = [0u8; 8];
        read_sec(0, &mut hdr)?;
        let alg = hdr[0];
        let nspans = hdr[1] as usize;
        let rawlen32 = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let wide = alg == ROUTE_PACK_CHUNKED64;
        if alg != ROUTE_PACK_CHUNKED && !wide {
            return Ok(None);
        }
        let rawlen = if wide {
            if nspans != 0 || sec_len < 16 {
                return Ok(None);
            }
            let mut rl = [0u8; 8];
            read_sec(8, &mut rl)?;
            u64::from_le_bytes(rl)
        } else {
            u64::from(rawlen32)
        };
        if rawlen == 0
            || rawlen / (ROUTE_CHUNK_BYTES as u64) >= u64::from(u32::MAX)
            || nspans > ROUTE_SECTIONS_CAP
        {
            return Ok(None);
        }
        let nchunks = rawlen.div_ceil(ROUTE_CHUNK_BYTES as u64) as u32;
        let index_off = if wide {
            16u64
        } else {
            8u64 + (nspans as u64) * 12u64
        };
        let entry_sz: u64 = if wide { 16 } else { 12 };
        if sec_len < index_off.saturating_add(u64::from(nchunks).saturating_mul(entry_sz)) {
            return Ok(None);
        }
        let mut spans = Vec::with_capacity(nspans);
        if nspans > 0 {
            let mut raw_spans = vec![0u8; nspans * 12];
            read_sec(8, &mut raw_spans)?;
            for chunk in raw_spans.chunks_exact(12) {
                spans.push(ScopePlaneSpan {
                    off: u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
                    nrec: u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]),
                    width: u32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]),
                });
            }
        }
        if !spans_valid(&spans, rawlen) {
            return Ok(None);
        }
        Ok(Some(Self {
            sec_len,
            rawlen,
            nchunks,
            wide,
            spans,
            index_first: 0,
            index: Vec::new(),
            tick: 0,
            slots: vec![None; ROUTE_CHUNK_SLOTS],
            packed: Vec::new(),
        }))
    }

    #[inline]
    pub const fn rawlen(&self) -> u64 {
        self.rawlen
    }

    #[inline]
    fn index_offset(&self) -> u64 {
        if self.wide {
            16
        } else {
            8 + (self.spans.len() as u64) * 12
        }
    }

    fn chunk_dir<E>(
        &mut self,
        number: u32,
        read_sec: &mut impl FnMut(u64, &mut [u8]) -> Result<(), E>,
    ) -> Result<RouteChunkDir, E> {
        let in_window = !self.index.is_empty()
            && number >= self.index_first
            && (number - self.index_first) < (self.index.len() as u32);
        if !in_window {
            let base = self.index_offset();
            let first = (number / (ROUTE_INDEX_SLOTS as u32)) * (ROUTE_INDEX_SLOTS as u32);
            let count = (ROUTE_INDEX_SLOTS as u32).min(self.nchunks - first) as usize;
            self.index_first = first;
            self.index.clear();
            self.index.reserve(count);
            if self.wide {
                let mut buf = vec![0u8; count * 16];
                read_sec(base + u64::from(first) * 16, &mut buf)?;
                for rec in buf.chunks_exact(16) {
                    self.index.push(RouteChunkDir {
                        off: u64::from_le_bytes(rec[0..8].try_into().unwrap_or([0; 8])),
                        len: u32::from_le_bytes([rec[8], rec[9], rec[10], rec[11]]),
                        crc: u32::from_le_bytes([rec[12], rec[13], rec[14], rec[15]]),
                    });
                }
            } else {
                let mut buf = vec![0u8; count * 12];
                read_sec(base + u64::from(first) * 12, &mut buf)?;
                for rec in buf.chunks_exact(12) {
                    self.index.push(RouteChunkDir {
                        off: u64::from(u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]])),
                        len: u32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]),
                        crc: u32::from_le_bytes([rec[8], rec[9], rec[10], rec[11]]),
                    });
                }
            }
        }
        Ok(self.index[(number - self.index_first) as usize])
    }

    fn get_chunk_slot<E>(
        &mut self,
        number: u32,
        read_sec: &mut impl FnMut(u64, &mut [u8]) -> Result<(), E>,
        zstd_decomp: &mut impl FnMut(&[u8], &mut [u8]) -> Result<bool, E>,
        crc32c: impl Fn(&[u8]) -> u32,
    ) -> Result<usize, RouteReaderErr<E>> {
        let mut victim = 0usize;
        let mut victim_used = u64::MAX;
        for (i, slot) in self.slots.iter_mut().enumerate() {
            match slot {
                Some((num, used, _)) if *num == number => {
                    self.tick += 1;
                    *used = self.tick;
                    return Ok(i);
                }
                Some((_, used, _)) => {
                    if *used < victim_used {
                        victim_used = *used;
                        victim = i;
                    }
                }
                None => {
                    if victim_used > 0 {
                        victim_used = 0;
                        victim = i;
                    }
                }
            }
        }

        let mut c = self
            .chunk_dir(number, read_sec)
            .map_err(RouteReaderErr::Host)?;
        let transposed = (c.len & ROUTE_CHUNK_PLANES) != 0;
        c.len &= !ROUTE_CHUNK_PLANES;
        let len = (ROUTE_CHUNK_BYTES as u64)
            .min(self.rawlen - u64::from(number) * (ROUTE_CHUNK_BYTES as u64))
            as usize;
        let entry_sz: u64 = if self.wide { 16 } else { 12 };
        let data_start = self.index_offset() + u64::from(self.nchunks) * entry_sz;
        if c.off < data_start
            || c.off > self.sec_len
            || c.len == 0
            || (c.len as usize) > len
            || u64::from(c.len) > self.sec_len - c.off
            || (transposed && ((c.len as usize) == len || self.wide))
        {
            return Err(RouteReaderErr::Corrupt(
                "Invalid scope chunk directory entry.",
            ));
        }

        let mut buf = self.slots[victim]
            .take()
            .map_or_else(|| vec![0u8; ROUTE_CHUNK_BYTES], |(_, _, b)| b);
        if buf.len() < len {
            buf.resize(ROUTE_CHUNK_BYTES, 0);
        }

        if (c.len as usize) == len {
            read_sec(c.off, &mut buf[..len]).map_err(RouteReaderErr::Host)?;
        } else {
            if self.packed.len() < ROUTE_CHUNK_BYTES {
                self.packed.resize(ROUTE_CHUNK_BYTES, 0);
            }
            let clen = c.len as usize;
            read_sec(c.off, &mut self.packed[..clen]).map_err(RouteReaderErr::Host)?;
            let decomp_ok =
                zstd_decomp(&self.packed[..clen], &mut buf[..len]).map_err(RouteReaderErr::Host)?;
            if !decomp_ok {
                return Err(RouteReaderErr::Corrupt("Invalid compressed scope chunk."));
            }
            if transposed {
                self.packed[..len].copy_from_slice(&buf[..len]);
                if !chunk_planes(
                    &mut buf[..len],
                    &self.packed[..len],
                    u64::from(number) * (ROUTE_CHUNK_BYTES as u64),
                    len as u32,
                    &self.spans,
                    false,
                ) {
                    return Err(RouteReaderErr::Corrupt("Invalid scope chunk plane layout."));
                }
            }
        }

        if c.crc != crc32c(&buf[..len]) {
            return Err(RouteReaderErr::Corrupt("Scope chunk checksum mismatch."));
        }
        self.tick += 1;
        self.slots[victim] = Some((number, self.tick, buf));
        Ok(victim)
    }

    /// Reads `dst.len()` logical bytes starting at `off`.
    pub fn read_range<E>(
        &mut self,
        mut off: u64,
        mut dst: &mut [u8],
        mut read_sec: impl FnMut(u64, &mut [u8]) -> Result<(), E>,
        mut zstd_decomp: impl FnMut(&[u8], &mut [u8]) -> Result<bool, E>,
        crc32c: impl Fn(&[u8]) -> u32,
    ) -> Result<(), RouteReaderErr<E>> {
        while !dst.is_empty() {
            let chunk_no = (off / (ROUTE_CHUNK_BYTES as u64)) as u32;
            let local = (off % (ROUTE_CHUNK_BYTES as u64)) as usize;
            let take = dst.len().min(ROUTE_CHUNK_BYTES - local);
            let slot_idx =
                self.get_chunk_slot(chunk_no, &mut read_sec, &mut zstd_decomp, &crc32c)?;
            if let Some((_, _, ref bytes)) = self.slots[slot_idx] {
                dst[..take].copy_from_slice(&bytes[local..local + take]);
            }
            off += take as u64;
            dst = &mut dst[take..];
        }
        Ok(())
    }
}

/// Returns whether a router mask covers <= `ROUTE_MAX_SHARE_PCT` (60%) of granules.
#[inline]
pub const fn route_mask_worth(kept: u64, n: u32) -> bool {
    kept.saturating_mul(100) <= (n as u64).saturating_mul(ROUTE_MAX_SHARE_PCT)
}

/// Checks whether scaled manifest time bounds stay within `i64::MIN..=i64::MAX`.
pub fn route_time_bounds_safe(unit: i64, has_time: &[bool], mins: &[i64], maxs: &[i64]) -> bool {
    if unit == 1 {
        return true;
    }
    if unit <= 0 {
        return false;
    }
    let lo_lim = i64::MIN / unit;
    let hi_lim = i64::MAX / unit;
    for i in 0..has_time.len() {
        if has_time[i] && (mins[i] < lo_lim || maxs[i] > hi_lim) {
            return false;
        }
    }
    true
}

/// Binary-searches sorted `arr` for `val`.
#[inline]
pub fn i64_in_sorted(arr: &[i64], val: i64) -> bool {
    arr.binary_search(&val).is_ok()
}

/// Sorts `(part_gen, phys_first)` route-part entries in place.
pub fn sort_route_parts<T>(parts: &mut [T], key: impl Fn(&T) -> (u64, u32)) {
    sift_host::sort::sort_unstable_by_key(&mut parts[..], key);
}
