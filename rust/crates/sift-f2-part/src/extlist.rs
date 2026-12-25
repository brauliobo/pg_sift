//! Indirect extent lists (`SIFT_PT_EXTLIST`, `EXT2`), block allocation traits,
//! `ShadowDisk` adapter, and preferred extent placement (`preferred.c`).

use std::collections::VecDeque;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_f2_wire::page::{BLCKSZ, PageReader, PageWriter, SIFT_PAGE_PAYLOAD, SiftPageType};
use sift_host::{
    AllocatedExtent, BlockOwnerKind, CommitProof, ExtentReleaser, RelHandle, ShadowDisk, SiftError,
};

use crate::{INVALID_BLOCK_NUMBER, PartHost, corrupt, invalid, le, write_pages_xlog};

/// Magic word for `SIFT_PT_EXTLIST` pages (`"EXT2"`).
pub const SIFT_EXTLIST_MAGIC: u32 = 0x4558_5432;

/// Maximum extents stored per `SIFT_PT_EXTLIST` page (`(8152 - 24) / 8 == 1016`).
pub const SIFT_EXTLIST_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SiftExtentListPageData::HDR_SIZE) / SiftExtent::WIRE_SIZE;

/// 8-byte contiguous extent descriptor (`SiftExtent`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftExtent {
    pub start: u32,
    pub nblocks: u32,
}

const _: () = assert!(core::mem::size_of::<SiftExtent>() == 8);

impl SiftExtent {
    pub const WIRE_SIZE: usize = 8;

    #[inline]
    pub const fn new(start: u32, nblocks: u32) -> Self {
        Self { start, nblocks }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("SiftExtent truncated"));
        }
        Ok(Self {
            start: le::u32_at(bytes, 0),
            nblocks: le::u32_at(bytes, 4),
        })
    }

    pub fn encode(self, dst: &mut [u8]) -> Result<(), SiftError> {
        if dst.len() < Self::WIRE_SIZE {
            return Err(invalid("SiftExtent output buffer too short"));
        }
        le::put_u32_at(dst, 0, self.start);
        le::put_u32_at(dst, 4, self.nblocks);
        Ok(())
    }
}

/// 24-byte `SIFT_PT_EXTLIST` page header (`SiftExtentListPageData`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftExtentListPageData {
    pub magic: u32,
    pub nentries: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub next_blk: u32,
    pub part_gen: u64,
}

const _: () = assert!(core::mem::size_of::<SiftExtentListPageData>() == 24);

impl SiftExtentListPageData {
    pub const HDR_SIZE: usize = 24;

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::HDR_SIZE {
            return Err(corrupt("SiftExtentListPageData truncated"));
        }
        Ok(Self {
            magic: le::u32_at(bytes, 0),
            nentries: le::u16_at(bytes, 4),
            flags: le::u16_at(bytes, 6),
            crc32c: le::u32_at(bytes, 8),
            next_blk: le::u32_at(bytes, 12),
            part_gen: le::u64_at(bytes, 16),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) -> Result<(), SiftError> {
        if dst.len() < Self::HDR_SIZE {
            return Err(invalid("SiftExtentListPageData output buffer too short"));
        }
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.nentries);
        le::put_u16_at(dst, 6, self.flags);
        le::put_u32_at(dst, 8, self.crc32c);
        le::put_u32_at(dst, 12, self.next_blk);
        le::put_u64_at(dst, 16, self.part_gen);
        Ok(())
    }
}

/// Block allocator abstraction for writing immutable parts and extent lists.
pub trait PageAlloc {
    /// Allocates a contiguous run of `nblocks` blocks (`nblocks >= 1`).
    fn alloc_extent(&mut self, nblocks: u32) -> Result<SiftExtent, SiftError>;

    /// Allocates a single metadata page (header, extlist, or packed page).
    fn alloc_meta_page(&mut self) -> Result<u32, SiftError> {
        Ok(self.alloc_extent(1)?.start)
    }
}

impl<A: PageAlloc + ?Sized> PageAlloc for &mut A {
    fn alloc_extent(&mut self, nblocks: u32) -> Result<SiftExtent, SiftError> {
        (**self).alloc_extent(nblocks)
    }

    fn alloc_meta_page(&mut self) -> Result<u32, SiftError> {
        (**self).alloc_meta_page()
    }
}

/// Simple sequential block allocator suitable for `MemHost` tests.
#[derive(Copy, Clone, Debug)]
pub struct BumpAlloc {
    next_blk: u32,
}

impl BumpAlloc {
    #[inline]
    pub const fn new(start_blk: u32) -> Self {
        Self {
            next_blk: start_blk,
        }
    }

    #[inline]
    pub const fn next_blk(&self) -> u32 {
        self.next_blk
    }
}

impl PageAlloc for BumpAlloc {
    fn alloc_extent(&mut self, nblocks: u32) -> Result<SiftExtent, SiftError> {
        if nblocks == 0 {
            return Err(invalid("cannot allocate 0-block extent"));
        }
        let start = self.next_blk;
        self.next_blk = start
            .checked_add(nblocks)
            .ok_or_else(|| invalid("BumpAlloc block number overflow"))?;
        Ok(SiftExtent { start, nblocks })
    }
}

/// `ShadowDisk`-backed allocator tracking uncommitted `AllocatedExtent`s until
/// promoted to `Live` after WAL commit (or safely released on drop).
#[derive(Debug)]
pub struct ShadowAlloc<'a> {
    disk: &'a ShadowDisk,
    pending: Vec<AllocatedExtent>,
}

impl<'a> ShadowAlloc<'a> {
    pub fn new(disk: &'a ShadowDisk) -> Self {
        Self {
            disk,
            pending: Vec::new(),
        }
    }

    /// Promotes every pending allocated extent to `BlockState::Live` using a
    /// verified [`CommitProof`] returned by a WAL commit.
    pub fn promote_all(mut self, proof: &CommitProof, owner_kind: BlockOwnerKind, generation: u64) {
        for ext in self.pending.drain(..) {
            self.disk
                .promote_to_live(ext, proof, owner_kind, generation);
        }
    }

    /// Explicitly releases all uncommitted extents back to `ShadowDisk`.
    pub fn rollback(mut self) {
        for ext in self.pending.drain(..) {
            self.disk.release_uncommitted_extent(ext);
        }
    }
}

impl Drop for ShadowAlloc<'_> {
    fn drop(&mut self) {
        for ext in self.pending.drain(..) {
            self.disk.release_uncommitted_extent(ext);
        }
    }
}

impl PageAlloc for ShadowAlloc<'_> {
    fn alloc_extent(&mut self, nblocks: u32) -> Result<SiftExtent, SiftError> {
        let ext = self.disk.alloc_extent(nblocks)?;
        let r = ext.range();
        self.pending.push(ext);
        Ok(SiftExtent {
            start: r.start.as_u32(),
            nblocks: r.nblocks,
        })
    }
}

/// Preferred-extent allocator wrapper matching `src/col/f2/part/preferred.c`.
///
/// Serves blocks from the caller's preferred extents first (e.g. lower blocks
/// reserved during tail relocation) before falling back to `inner`.
#[derive(Debug)]
pub struct PreferredExtents<A> {
    inner: A,
    preferred: VecDeque<SiftExtent>,
    taken_blocks: u64,
}

impl<A> PreferredExtents<A> {
    pub fn new(inner: A, extents: &[SiftExtent]) -> Self {
        let preferred = extents.iter().copied().filter(|e| e.nblocks > 0).collect();
        Self {
            inner,
            preferred,
            taken_blocks: 0,
        }
    }

    #[inline]
    pub fn has_preferred(&self) -> bool {
        !self.preferred.is_empty()
    }

    #[inline]
    pub fn taken_blocks(&self) -> u64 {
        self.taken_blocks
    }

    /// Takes up to `want` blocks in extents of at most `chunk` blocks from
    /// preferred extents, returning the taken extents and remaining deficit.
    pub fn take_preferred(&mut self, mut want: u64, chunk: u64) -> (Vec<SiftExtent>, u64) {
        let mut out: Vec<SiftExtent> = Vec::new();
        let max_chunk = chunk.max(1);
        while want > 0 {
            let Some(front) = self.preferred.front_mut() else {
                break;
            };
            let take = u64::from(front.nblocks).min(want).min(max_chunk) as u32;
            out.push(SiftExtent::new(front.start, take));
            front.start += take;
            front.nblocks -= take;
            want -= u64::from(take);
            self.taken_blocks += u64::from(take);
            if front.nblocks == 0 {
                self.preferred.pop_front();
            }
        }
        (out, want)
    }

    /// Takes a single preferred block if any remains.
    pub fn take_preferred_page(&mut self) -> Option<u32> {
        let (ext, _) = self.take_preferred(1, 1);
        ext.first().map(|e| e.start)
    }

    /// Releases and returns all unused preferred extents.
    pub fn release_unused(&mut self) -> Vec<SiftExtent> {
        self.preferred.drain(..).collect()
    }

    pub fn into_inner(self) -> A {
        self.inner
    }
}

impl<A: PageAlloc> PageAlloc for PreferredExtents<A> {
    fn alloc_extent(&mut self, nblocks: u32) -> Result<SiftExtent, SiftError> {
        if nblocks == 0 {
            return Err(invalid("cannot allocate 0-block extent"));
        }
        if let Some(front) = self.preferred.front_mut()
            && front.nblocks >= nblocks
        {
            let start = front.start;
            front.start += nblocks;
            front.nblocks -= nblocks;
            self.taken_blocks += u64::from(nblocks);
            if front.nblocks == 0 {
                self.preferred.pop_front();
            }
            return Ok(SiftExtent::new(start, nblocks));
        }
        self.inner.alloc_extent(nblocks)
    }

    fn alloc_meta_page(&mut self) -> Result<u32, SiftError> {
        if let Some(blk) = self.take_preferred_page() {
            Ok(blk)
        } else {
            self.inner.alloc_meta_page()
        }
    }
}

/// Allocates `npages` stream blocks in chunks of at most `max_chunk`, preferring
/// `preferred` extents when wrapped.
pub fn alloc_stream_extents<A: PageAlloc>(
    alloc: &mut A,
    mut npages: u64,
    max_chunk: u32,
) -> Result<Vec<SiftExtent>, SiftError> {
    let chunk = max_chunk.max(1);
    let mut out: Vec<SiftExtent> = Vec::new();
    while npages > 0 {
        let want = npages.min(u64::from(chunk)) as u32;
        let ext = alloc.alloc_extent(want)?;
        if ext.nblocks == 0 {
            return Err(invalid("allocator returned 0-block extent"));
        }
        npages = npages.saturating_sub(u64::from(ext.nblocks));
        if let Some(last) = out.last_mut()
            && last.start.checked_add(last.nblocks) == Some(ext.start)
            && u64::from(last.nblocks) + u64::from(ext.nblocks) <= u64::from(chunk)
        {
            last.nblocks += ext.nblocks;
        } else {
            out.push(ext);
        }
    }
    Ok(out)
}

/// Writes an indirect extent list chain (`SIFT_PT_EXTLIST`, `EXT2`) for `extents`
/// and returns `(head_blk, chain_page_blks)`.
pub fn write_extlist<H: PartHost, A: PageAlloc>(
    host: &H,
    rel: RelHandle,
    alloc: &mut A,
    part_gen: u64,
    part_id: u32,
    extents: &[SiftExtent],
) -> Result<(u32, Vec<u32>), SiftError> {
    if extents.is_empty() {
        return Ok((INVALID_BLOCK_NUMBER, Vec::new()));
    }
    let npages = extents.len().div_ceil(SIFT_EXTLIST_CAP);
    let mut blks = Vec::with_capacity(npages);
    for _ in 0..npages {
        blks.push(alloc.alloc_meta_page()?);
    }
    let mut staged: Vec<(u32, [u8; SIFT_RS_BLCKSZ])> = Vec::with_capacity(npages);
    for (p, chunk) in extents.chunks(SIFT_EXTLIST_CAP).enumerate() {
        let mut page = [0u8; BLCKSZ];
        let mut pw = PageWriter::init(&mut page, SiftPageType::ExtList, part_gen, part_id);
        let next_blk = if p + 1 < npages {
            blks[p + 1]
        } else {
            INVALID_BLOCK_NUMBER
        };
        let hdr = SiftExtentListPageData {
            magic: SIFT_EXTLIST_MAGIC,
            nentries: chunk.len() as u16,
            flags: 0,
            crc32c: 0,
            next_blk,
            part_gen,
        };
        let used = SiftExtentListPageData::HDR_SIZE + chunk.len() * SiftExtent::WIRE_SIZE;
        {
            let area = pw.payload_area_mut();
            hdr.encode(&mut area[..SiftExtentListPageData::HDR_SIZE])?;
            for (i, ext) in chunk.iter().enumerate() {
                let off = SiftExtentListPageData::HDR_SIZE + i * SiftExtent::WIRE_SIZE;
                ext.encode(&mut area[off..off + SiftExtent::WIRE_SIZE])?;
            }
        }
        pw.set_used(used)?;
        pw.seal()?;
        staged.push((blks[p], page));
    }
    write_pages_xlog(host, rel, &staged)?;
    Ok((blks[0], blks))
}

/// Reads and validates an indirect extent list chain (`SIFT_PT_EXTLIST`, `EXT2`),
/// returning `(extents, chain_page_blks)`.
pub fn read_extlist<H: PartHost>(
    host: &H,
    rel: RelHandle,
    head_blk: u32,
    part_gen: u64,
    part_id: u32,
    expected_count: usize,
) -> Result<(Vec<SiftExtent>, Vec<u32>), SiftError> {
    if expected_count == 0 {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut out = Vec::with_capacity(expected_count);
    let mut pages = Vec::new();
    let mut blk = head_blk;
    let mut raw = [0u8; BLCKSZ];
    let max_hops = expected_count.div_ceil(SIFT_EXTLIST_CAP).saturating_add(16);

    while blk != INVALID_BLOCK_NUMBER {
        if pages.len() >= max_hops {
            return Err(corrupt(
                "extent list chain exceeds expected length (cycle?)",
            ));
        }
        host.read_page(rel, blk, &mut raw)?;
        let pr = PageReader::open(&raw)?;
        pr.expect(SiftPageType::ExtList, part_gen, part_id)?;
        pr.verify_sum()?;
        let payload = pr.payload();
        let hdr = SiftExtentListPageData::decode(payload)?;
        if hdr.magic != SIFT_EXTLIST_MAGIC
            || hdr.flags != 0
            || hdr.part_gen != part_gen
            || hdr.nentries == 0
            || usize::from(hdr.nentries) > SIFT_EXTLIST_CAP
        {
            return Err(corrupt(format!(
                "block {blk}: extent list header is invalid for part {part_gen}"
            )));
        }
        let n = usize::from(hdr.nentries);
        let need = SiftExtentListPageData::HDR_SIZE + n * SiftExtent::WIRE_SIZE;
        if payload.len() < need || out.len() + n > expected_count {
            return Err(corrupt(format!(
                "block {blk}: extent list entry count overflows part {part_gen}"
            )));
        }
        for i in 0..n {
            let off = SiftExtentListPageData::HDR_SIZE + i * SiftExtent::WIRE_SIZE;
            out.push(SiftExtent::decode(
                &payload[off..off + SiftExtent::WIRE_SIZE],
            )?);
        }
        pages.push(blk);
        blk = hdr.next_blk;
    }

    if out.len() != expected_count {
        return Err(corrupt(format!(
            "extent list of part {part_gen} holds {} extents, header says {expected_count}",
            out.len()
        )));
    }
    Ok((out, pages))
}
