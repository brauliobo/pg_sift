//! Page-backed stream I/O and bounded spill spools over `H: sift_host::Host`.
//!
//! Mirrors the on-disk page envelope from `src/core/page.h` and `src/core/stream.c`:
//! - 8192-byte pages (`SIFT_RS_BLCKSZ`)
//! - 24-byte `PageHeaderData` (`pd_lower` at `[12..14]`, `pd_upper` at `[14..16]`,
//!   `pd_special` at `[16..18]`, `pd_pagesize_version` at `[18..20]`)
//! - 16-byte `SiftPageOpaqueData` at `[8176..8192]` (`type`, `flags`, `part_id`, `seg_gen`)
//! - 8152-byte data payload (`SIFT_PAGE_PAYLOAD`) at `[24..8176]`

pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{Host, MemHost, RelHandle, SiftError, check_interrupts};

use crate::varint::align4;

/// Byte offset of page payload after the 24-byte `PageHeaderData`.
pub const SIFT_PAGE_DATA_OFFSET: usize = 24;
/// Byte size of `SiftPageOpaqueData` special space at the end of a page.
pub const SIFT_PAGE_OPAQUE_SIZE: usize = 16;
/// Usable byte payload per 8192-byte page (`8192 - 24 - 16 = 8152`).
/// Byte offset of `SiftPageOpaqueData` within an 8192-byte page.
pub const SIFT_PAGE_SPECIAL_OFFSET: usize = SIFT_RS_BLCKSZ - SIFT_PAGE_OPAQUE_SIZE;

/// On-disk page types mirroring `enum SiftPageType` in `src/core/page.h`.
#[repr(u16)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SiftPageType {
    Meta = 1,
    Directory = 2,
    SegHeader = 3,
    Data = 4,
    Live = 5,
    WbufHeader = 6,
    WbufData = 7,
    FreeList = 8,
    Free = 9,
}

impl SiftPageType {
    pub const fn from_u16(v: u16) -> Option<Self> {
        match v {
            1 => Some(Self::Meta),
            2 => Some(Self::Directory),
            3 => Some(Self::SegHeader),
            4 => Some(Self::Data),
            5 => Some(Self::Live),
            6 => Some(Self::WbufHeader),
            7 => Some(Self::WbufData),
            8 => Some(Self::FreeList),
            9 => Some(Self::Free),
            _ => None,
        }
    }
}

/// Contiguous run of physical blocks mirroring `SiftExtent` in `src/core/extent.h`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftExtent {
    pub start: u32,
    pub nblocks: u32,
}

impl SiftExtent {
    pub const WIRE_SIZE: usize = 8;

    #[inline]
    pub fn to_le_bytes(self) -> [u8; 8] {
        let mut out = [0u8; 8];
        out[0..4].copy_from_slice(&self.start.to_le_bytes());
        out[4..8].copy_from_slice(&self.nblocks.to_le_bytes());
        out
    }

    #[inline]
    pub fn from_le_bytes(src: [u8; 8]) -> Self {
        Self {
            start: u32::from_le_bytes([src[0], src[1], src[2], src[3]]),
            nblocks: u32::from_le_bytes([src[4], src[5], src[6], src[7]]),
        }
    }
}

/// Special-space metadata at the end of every Sift page (`SiftPageOpaqueData`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PageOpaque {
    pub page_type: u16,
    pub flags: u16,
    pub part_id: u32,
    pub seg_gen: u64,
}

impl PageOpaque {
    pub fn write_to(&self, page: &mut [u8; SIFT_RS_BLCKSZ]) {
        let o = &mut page[SIFT_PAGE_SPECIAL_OFFSET..SIFT_RS_BLCKSZ];
        o[0..2].copy_from_slice(&self.page_type.to_le_bytes());
        o[2..4].copy_from_slice(&self.flags.to_le_bytes());
        o[4..8].copy_from_slice(&self.part_id.to_le_bytes());
        o[8..16].copy_from_slice(&self.seg_gen.to_le_bytes());
    }

    pub fn read_from(page: &[u8; SIFT_RS_BLCKSZ]) -> Self {
        let o = &page[SIFT_PAGE_SPECIAL_OFFSET..SIFT_RS_BLCKSZ];
        Self {
            page_type: u16::from_le_bytes([o[0], o[1]]),
            flags: u16::from_le_bytes([o[2], o[3]]),
            part_id: u32::from_le_bytes([o[4], o[5], o[6], o[7]]),
            seg_gen: u64::from_le_bytes([o[8], o[9], o[10], o[11], o[12], o[13], o[14], o[15]]),
        }
    }
}

/// Initializes an 8192-byte Sift page with PostgreSQL-compatible header and opaque space.
pub fn page_init(page: &mut [u8; SIFT_RS_BLCKSZ], page_type: SiftPageType, seg_gen: u64) {
    page.fill(0);
    let lower = SIFT_PAGE_DATA_OFFSET as u16;
    let special = SIFT_PAGE_SPECIAL_OFFSET as u16;
    page[12..14].copy_from_slice(&lower.to_le_bytes());
    page[14..16].copy_from_slice(&special.to_le_bytes());
    page[16..18].copy_from_slice(&special.to_le_bytes());
    // PostgreSQL page size (8192) | layout version 4
    let pv = (SIFT_RS_BLCKSZ as u16) | 4;
    page[18..20].copy_from_slice(&pv.to_le_bytes());
    PageOpaque {
        page_type: page_type as u16,
        flags: 0,
        part_id: 0,
        seg_gen,
    }
    .write_to(page);
}

/// Sets the payload byte count on a Sift page (`SiftPageSetUsed`).
#[inline]
pub fn page_set_used(page: &mut [u8; SIFT_RS_BLCKSZ], used: usize) {
    let lower = (SIFT_PAGE_DATA_OFFSET + used) as u16;
    page[12..14].copy_from_slice(&lower.to_le_bytes());
}

/// Reads the payload byte count on a Sift page (`SiftPageGetUsed`).
#[inline]
pub fn page_get_used(page: &[u8; SIFT_RS_BLCKSZ]) -> Result<usize, SiftError> {
    let lower = usize::from(u16::from_le_bytes([page[12], page[13]]));
    let upper = usize::from(u16::from_le_bytes([page[14], page[15]]));
    let special = usize::from(u16::from_le_bytes([page[16], page[17]]));
    if special != SIFT_PAGE_SPECIAL_OFFSET
        || lower < SIFT_PAGE_DATA_OFFSET
        || lower > upper
        || upper > special
    {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "invalid Sift page header (lower={lower}, upper={upper}, special={special})"
            ),
            detail: String::new(),
        });
    }
    Ok(lower - SIFT_PAGE_DATA_OFFSET)
}

/// Validates page layout, page type, and segment generation.
pub fn page_check(
    page: &[u8; SIFT_RS_BLCKSZ],
    expected_type: SiftPageType,
    expected_gen: u64,
) -> Result<usize, SiftError> {
    let used = page_get_used(page)?;
    let opaque = PageOpaque::read_from(page);
    if opaque.page_type != expected_type as u16 || opaque.seg_gen != expected_gen {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "unexpected Sift page opaque (type={}, seg_gen={}, expected type={}, seg_gen={})",
                opaque.page_type, opaque.seg_gen, expected_type as u16, expected_gen
            ),
            detail: String::new(),
        });
    }
    Ok(used)
}

/// Number of `SIFT_PAGE_PAYLOAD`-byte pages required to store `n` payload bytes.
#[inline]
pub const fn payload_pages(n: u64) -> u32 {
    if n == 0 {
        0
    } else {
        n.div_ceil(SIFT_PAGE_PAYLOAD as u64) as u32
    }
}

/// Logical byte capacity of `npages` data/live pages.
#[inline]
pub const fn payload_bytes(npages: u32) -> u64 {
    (npages as u64) * (SIFT_PAGE_PAYLOAD as u64)
}

/// Page index within a contiguous payload run for logical byte `b`.
#[inline]
pub const fn payload_page(b: u64) -> u32 {
    (b / (SIFT_PAGE_PAYLOAD as u64)) as u32
}

/// Intra-page payload offset for logical byte `b`.
#[inline]
pub const fn payload_off(b: u64) -> usize {
    (b % (SIFT_PAGE_PAYLOAD as u64)) as usize
}

/// Sink for allocating and writing 8192-byte Sift pages (implemented by `MemPageStore`
/// and host write-target adapters).
pub trait PageSink {
    /// Reserves a contiguous run of `nblocks` physical blocks and returns the first block number.
    fn reserve(&mut self, nblocks: u32) -> Result<u32, SiftError>;
    /// Writes a completed page at physical block `blkno`.
    fn put_page(&mut self, blkno: u32, page: [u8; SIFT_RS_BLCKSZ]) -> Result<(), SiftError>;
    /// Convenience: reserves one block and writes `page`, returning its block number.
    fn write_page(&mut self, page: [u8; SIFT_RS_BLCKSZ]) -> Result<u32, SiftError> {
        let blk = self.reserve(1)?;
        self.put_page(blk, page)?;
        Ok(blk)
    }
}

/// In-memory page allocator backed directly by a [`MemHost`], enabling end-to-end
/// pure-Rust segment write, read, delete, `BND2` refresh, and merge tests.
#[derive(Debug)]
pub struct MemPageStore<'a> {
    host: &'a MemHost,
    next_blk: u32,
}

impl<'a> MemPageStore<'a> {
    /// Creates a new page store allocating blocks starting at `first_blk` (typically `>= 2`).
    pub const fn new(host: &'a MemHost, first_blk: u32) -> Self {
        Self {
            host,
            next_blk: first_blk,
        }
    }

    pub const fn next_blk(&self) -> u32 {
        self.next_blk
    }
}

impl PageSink for MemPageStore<'_> {
    fn reserve(&mut self, nblocks: u32) -> Result<u32, SiftError> {
        let start = self.next_blk;
        self.next_blk = self
            .next_blk
            .checked_add(nblocks)
            .ok_or_else(|| SiftError::limit("block number overflow", "Reduce index size."))?;
        Ok(start)
    }

    fn put_page(&mut self, blkno: u32, page: [u8; SIFT_RS_BLCKSZ]) -> Result<(), SiftError> {
        self.host.put_page(blkno, page);
        Ok(())
    }
}

/// Streaming byte writer that packs bytes into `SIFT_PT_DATA` pages and tracks extents.
#[derive(Debug)]
pub struct StreamWriter<'a, S: PageSink> {
    sink: &'a mut S,
    seg_gen: u64,
    page: [u8; SIFT_RS_BLCKSZ],
    used: usize,
    written: u64,
    extents: Vec<SiftExtent>,
}

impl<'a, S: PageSink> StreamWriter<'a, S> {
    pub fn new(sink: &'a mut S, seg_gen: u64) -> Self {
        let mut page = [0u8; SIFT_RS_BLCKSZ];
        page_init(&mut page, SiftPageType::Data, seg_gen);
        Self {
            sink,
            seg_gen,
            page,
            used: 0,
            written: 0,
            extents: Vec::new(),
        }
    }

    #[inline]
    pub const fn tell(&self) -> u64 {
        self.written
    }

    fn flush_page(&mut self) -> Result<(), SiftError> {
        page_set_used(&mut self.page, self.used);
        let blk = self.sink.write_page(self.page)?;
        if let Some(last) = self.extents.last_mut()
            && last.start.checked_add(last.nblocks) == Some(blk)
        {
            last.nblocks += 1;
        } else {
            self.extents.push(SiftExtent {
                start: blk,
                nblocks: 1,
            });
        }
        page_init(&mut self.page, SiftPageType::Data, self.seg_gen);
        self.used = 0;
        Ok(())
    }

    pub fn write(&mut self, mut data: &[u8]) -> Result<(), SiftError> {
        while !data.is_empty() {
            let room = SIFT_PAGE_PAYLOAD - self.used;
            let take = data.len().min(room);
            let dst = SIFT_PAGE_DATA_OFFSET + self.used;
            self.page[dst..dst + take].copy_from_slice(&data[..take]);
            self.used += take;
            self.written += take as u64;
            data = &data[take..];
            if self.used == SIFT_PAGE_PAYLOAD {
                self.flush_page()?;
            }
        }
        Ok(())
    }

    pub fn write_zeros(&mut self, mut len: u64) -> Result<(), SiftError> {
        const ZEROS: [u8; 256] = [0u8; 256];
        while len > 0 {
            let take = (len as usize).min(ZEROS.len());
            self.write(&ZEROS[..take])?;
            len -= take as u64;
        }
        Ok(())
    }

    /// Pads the logical stream position to a 4-byte boundary.
    pub fn pad4(&mut self) -> Result<(), SiftError> {
        let pad = align4(self.written) - self.written;
        if pad > 0 {
            self.write_zeros(pad)?;
        }
        Ok(())
    }

    /// Copies all bytes from a [`Spool`] into this stream.
    pub fn write_spool(&mut self, spool: &mut Spool) -> Result<(), SiftError> {
        spool.rewind()?;
        let mut buf = [0u8; 8192];
        loop {
            let n = spool.read(&mut buf)?;
            if n == 0 {
                break;
            }
            self.write(&buf[..n])?;
        }
        Ok(())
    }

    /// Finishes the stream, flushing any trailing partial page and returning extents.
    pub fn finish(self) -> Result<Vec<SiftExtent>, SiftError> {
        let (_, extents) = self.finish_with_sink()?;
        Ok(extents)
    }

    /// Finishes the stream, returning the underlying [`PageSink`] alongside the extents.
    pub fn finish_with_sink(mut self) -> Result<(&'a mut S, Vec<SiftExtent>), SiftError> {
        if self.used > 0 || self.extents.is_empty() {
            self.flush_page()?;
        }
        Ok((self.sink, self.extents))
    }
}

/// Random-access reader over an extent-backed logical byte stream via `H: sift_host::Host`.
#[derive(Debug)]
pub struct StreamReader<'a, H: Host> {
    host: &'a H,
    rel: RelHandle,
    seg_gen: u64,
    extents: Vec<SiftExtent>,
    npages: u32,
    cached_logical: Option<u32>,
    cached_page: [u8; SIFT_RS_BLCKSZ],
    cached_used: usize,
}

impl<'a, H: Host> StreamReader<'a, H> {
    pub fn new(host: &'a H, rel: RelHandle, seg_gen: u64, extents: Vec<SiftExtent>) -> Self {
        let npages = extents
            .iter()
            .fold(0u32, |acc, e| acc.saturating_add(e.nblocks));
        Self {
            host,
            rel,
            seg_gen,
            extents,
            npages,
            cached_logical: None,
            cached_page: [0u8; SIFT_RS_BLCKSZ],
            cached_used: 0,
        }
    }

    #[inline]
    pub const fn host(&self) -> &'a H {
        self.host
    }

    #[inline]
    pub const fn rel(&self) -> RelHandle {
        self.rel
    }

    #[inline]
    pub const fn npages(&self) -> u32 {
        self.npages
    }

    #[inline]
    pub const fn stream_capacity(&self) -> u64 {
        payload_bytes(self.npages)
    }

    fn resolve_blk(&self, mut logical_page: u32) -> Result<u32, SiftError> {
        for ext in &self.extents {
            if logical_page < ext.nblocks {
                return ext.start.checked_add(logical_page).ok_or_else(|| {
                    SiftError::CorruptIndex {
                        msg: "extent block number overflow".to_owned(),
                        detail: String::new(),
                    }
                });
            }
            logical_page -= ext.nblocks;
        }
        Err(SiftError::CorruptIndex {
            msg: format!("logical stream page out of bounds (npages={})", self.npages),
            detail: String::new(),
        })
    }

    fn load_page(&mut self, logical_page: u32) -> Result<(), SiftError> {
        if self.cached_logical == Some(logical_page) {
            return Ok(());
        }
        check_interrupts(self.host)?;
        let blk = self.resolve_blk(logical_page)?;
        self.host.read_page(self.rel, blk, &mut self.cached_page)?;
        self.cached_used = page_check(&self.cached_page, SiftPageType::Data, self.seg_gen)?;
        self.cached_logical = Some(logical_page);
        Ok(())
    }

    /// Reads `dst.len()` bytes starting at logical byte offset `off`.
    pub fn read_exact(&mut self, mut off: u64, mut dst: &mut [u8]) -> Result<(), SiftError> {
        while !dst.is_empty() {
            let lpage = payload_page(off);
            let poff = payload_off(off);
            self.load_page(lpage)?;
            let avail = self.cached_used.saturating_sub(poff);
            if avail == 0 {
                return Err(SiftError::CorruptIndex {
                    msg: format!("stream read past end at logical offset {off}"),
                    detail: String::new(),
                });
            }
            let take = dst.len().min(avail);
            let src_start = SIFT_PAGE_DATA_OFFSET + poff;
            dst[..take].copy_from_slice(&self.cached_page[src_start..src_start + take]);
            off += take as u64;
            dst = &mut dst[take..];
        }
        Ok(())
    }

    /// Reads `len` bytes starting at `off` into a fresh `Vec<u8>`.
    pub fn read_vec(&mut self, off: u64, len: usize) -> Result<Vec<u8>, SiftError> {
        let mut out = vec![0u8; len];
        self.read_exact(off, &mut out)?;
        Ok(out)
    }

    /// Reads a little-endian `u32` at logical offset `off`.
    pub fn read_u32(&mut self, off: u64) -> Result<u32, SiftError> {
        let mut b = [0u8; 4];
        self.read_exact(off, &mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    /// Reads a little-endian `u64` at logical offset `off`.
    pub fn read_u64(&mut self, off: u64) -> Result<u64, SiftError> {
        let mut b = [0u8; 8];
        self.read_exact(off, &mut b)?;
        Ok(u64::from_le_bytes(b))
    }
}

/// Bounded-memory spool buffer that stays resident in RAM up to `budget` bytes
/// and spills transparently to a temporary OS file (`BufFile` equivalent) past it.
#[derive(Debug)]
pub struct Spool {
    budget: usize,
    mem: Vec<u8>,
    file: Option<File>,
    len: u64,
    read_pos: u64,
}

impl Spool {
    /// Creates an in-memory spool with a spill threshold of `budget` bytes.
    pub fn with_budget(budget: usize) -> Self {
        Self {
            budget,
            mem: Vec::new(),
            file: None,
            len: 0,
            read_pos: 0,
        }
    }

    /// Creates a spool with a 256 KiB resident budget.
    pub fn new() -> Self {
        Self::with_budget(256 * 1024)
    }

    #[inline]
    pub const fn len(&self) -> u64 {
        self.len
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub const fn is_spilled(&self) -> bool {
        self.file.is_some()
    }

    fn spill_to_temp(&mut self) -> Result<(), SiftError> {
        let path = temp_spool_path();
        let mut f = File::options()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| SiftError::HostPropagate {
                msg: format!("failed to create spill file: {e}"),
                detail: String::new(),
                hint: String::new(),
            })?;
        // Unlink immediately on Unix so the file is automatically cleaned up on drop/crash.
        let _ = std::fs::remove_file(&path);
        if !self.mem.is_empty() {
            f.write_all(&self.mem)
                .map_err(|e| SiftError::HostPropagate {
                    msg: format!("failed to spill spool buffer: {e}"),
                    detail: String::new(),
                    hint: String::new(),
                })?;
            self.mem.clear();
            self.mem.shrink_to_fit();
        }
        self.file = Some(f);
        Ok(())
    }

    pub fn write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        if data.is_empty() {
            return Ok(());
        }
        if self.file.is_none() && self.mem.len().saturating_add(data.len()) > self.budget {
            self.spill_to_temp()?;
        }
        if let Some(f) = &mut self.file {
            f.write_all(data).map_err(|e| SiftError::HostPropagate {
                msg: format!("spool write error: {e}"),
                detail: String::new(),
                hint: String::new(),
            })?;
        } else {
            self.mem.extend_from_slice(data);
        }
        self.len += data.len() as u64;
        Ok(())
    }

    pub fn rewind(&mut self) -> Result<(), SiftError> {
        self.read_pos = 0;
        if let Some(f) = &mut self.file {
            f.seek(SeekFrom::Start(0))
                .map_err(|e| SiftError::HostPropagate {
                    msg: format!("spool rewind error: {e}"),
                    detail: String::new(),
                    hint: String::new(),
                })?;
        }
        Ok(())
    }

    pub fn read(&mut self, dst: &mut [u8]) -> Result<usize, SiftError> {
        if let Some(f) = &mut self.file {
            let n = f.read(dst).map_err(|e| SiftError::HostPropagate {
                msg: format!("spool read error: {e}"),
                detail: String::new(),
                hint: String::new(),
            })?;
            self.read_pos += n as u64;
            Ok(n)
        } else {
            let pos = self.read_pos as usize;
            if pos >= self.mem.len() {
                return Ok(0);
            }
            let take = dst.len().min(self.mem.len() - pos);
            dst[..take].copy_from_slice(&self.mem[pos..pos + take]);
            self.read_pos += take as u64;
            Ok(take)
        }
    }

    pub fn read_exact(&mut self, mut dst: &mut [u8]) -> Result<(), SiftError> {
        while !dst.is_empty() {
            let n = self.read(dst)?;
            if n == 0 {
                return Err(SiftError::CorruptData {
                    msg: "unexpected EOF in spool".to_owned(),
                    detail: String::new(),
                });
            }
            dst = &mut dst[n..];
        }
        Ok(())
    }

    pub fn read_all(&mut self) -> Result<Vec<u8>, SiftError> {
        self.rewind()?;
        let mut out = vec![0u8; self.len as usize];
        self.read_exact(&mut out)?;
        Ok(out)
    }
}

impl Default for Spool {
    fn default() -> Self {
        Self::new()
    }
}

fn temp_spool_path() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    std::env::temp_dir().join(format!("sift-bm25-spool-{pid}-{seq}.tmp"))
}
