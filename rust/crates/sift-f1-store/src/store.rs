#![forbid(unsafe_code)]

//! Format 1 page/extent store, `StreamWriter`/`StreamReader`, and atomic
//! directory orchestration (`dir_substrate`).
//!
//! Mirrors `src/core/f1/store/{store.h,store.c,dirmemo.c}`:
//! - Contiguous extent lists with logical-page-to-physical-block lookup.
//! - `StreamWriter` (SIMD-aligned `SIFT_PT_DATA` pages via `XlogGuard`).
//! - `StreamReader` (8-pin LRU cache, `SIFT_PT_DATA` type/generation validation).
//! - Atomic directory snapshots & P1–P6 crash-safe directory updates.
//! - Structural store verification (`verify_store`) and orphan detection.

use std::collections::HashSet;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{
    BlockNo, CommitProof, ExtentRange, Host, MAX_GENERIC_XLOG_PAGES, RelHandle, SIFT_PAGE_PAYLOAD,
    SiftError, SiftPageValidator, XlogGuard, init_sift_page, set_page_used,
};

use crate::dirchain::{
    Block1Directory, ChainBelowMode, ChainCaps, DirChain, DirPart, blocks_to_extents,
    dirchain_read, dirchain_write,
};
use crate::freelist::{verify_freelist_extents, walk_freelist};
use crate::wire::{
    SIFT_DIRECTORY_BLKNO, SIFT_FIRST_DATA_BLKNO, SIFT_FORMAT_MINOR_DIRCHAIN, SIFT_MAX_EXTENTS,
    SIFT_METAPAGE_BLKNO, SIFT_SIMD_ALIGN, SiftKeyRange, SiftMetaPage, SiftPageType, SiftSegEntry,
    SiftSegHeader, SiftSegKind, check_f1_page, corrupt_index, page_data_mut, page_payload,
};

/// Number of pages kept pinned in [`StreamReader`]'s LRU cache (`SIFT_SR_PINS`).
pub const SIFT_SR_PINS: usize = 8;

/// Logical extent list (`SiftExtentList`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ExtentList {
    extents: Vec<ExtentRange>,
    max_extents: usize,
}

impl ExtentList {
    pub fn new() -> Self {
        Self::with_max(SIFT_MAX_EXTENTS)
    }

    pub fn with_max(max_extents: usize) -> Self {
        Self {
            extents: Vec::new(),
            max_extents,
        }
    }

    pub fn push_block(&mut self, blk: BlockNo) -> Result<(), SiftError> {
        if let Some(last) = self.extents.last_mut()
            && last.end_raw() == blk.as_u32()
        {
            last.nblocks += 1;
            return Ok(());
        }
        if self.extents.len() >= self.max_extents {
            return Err(SiftError::limit(
                format!(
                    "sift segment stream needs more than {} extents",
                    self.max_extents
                ),
                "Run sift.merge() to rewrite the segment contiguously.",
            ));
        }
        self.extents.push(ExtentRange::single(blk)?);
        Ok(())
    }

    pub fn push_range(&mut self, range: ExtentRange) -> Result<(), SiftError> {
        if let Some(last) = self.extents.last_mut()
            && last.end_raw() == range.start.as_u32()
        {
            last.nblocks += range.nblocks;
            return Ok(());
        }
        if self.extents.len() >= self.max_extents {
            return Err(SiftError::limit(
                format!(
                    "sift segment stream needs more than {} extents",
                    self.max_extents
                ),
                "Run sift.merge() to rewrite the segment contiguously.",
            ));
        }
        self.extents.push(range);
        Ok(())
    }

    pub fn as_slice(&self) -> &[ExtentRange] {
        &self.extents
    }

    pub fn into_vec(self) -> Vec<ExtentRange> {
        self.extents
    }

    pub fn total_blocks(&self) -> u64 {
        self.extents.iter().map(|e| u64::from(e.nblocks)).sum()
    }
}

/// Builds logical page start table `pagestart[extents.len() + 1]` and returns total pages.
pub fn extents_pagestart(extents: &[ExtentRange]) -> (Vec<u32>, u32) {
    let mut pagestart = Vec::with_capacity(extents.len() + 1);
    let mut total = 0u32;
    for ext in extents {
        pagestart.push(total);
        total = total.saturating_add(ext.nblocks);
    }
    pagestart.push(total);
    (pagestart, total)
}

/// Maps a logical page index `lpage` to its physical [`BlockNo`] using a hint index.
pub fn extents_block(
    extents: &[ExtentRange],
    pagestart: &[u32],
    lpage: u32,
    hint: &mut usize,
) -> Result<BlockNo, SiftError> {
    if extents.is_empty() || lpage >= pagestart[extents.len()] {
        return Err(corrupt_index(format!(
            "logical page {lpage} lies past stream length {}",
            pagestart.last().copied().unwrap_or(0)
        )));
    }
    let mut lo = (*hint).min(extents.len() - 1);
    if lpage < pagestart[lo] || lpage >= pagestart[lo + 1] {
        lo = 0;
        let mut hi = extents.len() - 1;
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if pagestart[mid] <= lpage {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        *hint = lo;
    }
    Ok(BlockNo::new(
        extents[lo].start.as_u32() + (lpage - pagestart[lo]),
    ))
}

/// Sequential byte stream writer over `SIFT_PT_DATA` pages (`SiftStreamWriter`).
#[derive(Debug)]
pub struct StreamWriter<'a, H: Host, A> {
    host: &'a H,
    rel: RelHandle,
    generation: u64,
    alloc_block: A,
    extents: ExtentList,
    pending: Vec<(BlockNo, [u8; SIFT_RS_BLCKSZ])>,
    cur_page: [u8; SIFT_RS_BLCKSZ],
    cur_used: usize,
    written: u64,
}

impl<'a, H: Host, A> StreamWriter<'a, H, A>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    pub fn new(host: &'a H, rel: RelHandle, generation: u64, alloc_block: A) -> Self {
        let mut cur_page = [0u8; SIFT_RS_BLCKSZ];
        init_sift_page(&mut cur_page, SiftPageType::Data as u16, 0, 0, generation);
        Self {
            host,
            rel,
            generation,
            alloc_block,
            extents: ExtentList::new(),
            pending: Vec::with_capacity(MAX_GENERIC_XLOG_PAGES),
            cur_page,
            cur_used: 0,
            written: 0,
        }
    }

    #[inline]
    pub const fn tell(&self) -> u64 {
        self.written
    }

    fn flush_pending(&mut self) -> Result<(), SiftError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let mut tx = XlogGuard::start(self.host, self.rel)?;
        for (blk, page) in &self.pending {
            let _slot = tx.register_full_page(*blk, page)?;
        }
        let _proof = tx.commit(&SiftPageValidator)?;
        self.pending.clear();
        Ok(())
    }

    fn emit_current_page(&mut self) -> Result<(), SiftError> {
        set_page_used(&mut self.cur_page, self.cur_used as u16)?;
        let blk = (self.alloc_block)()?;
        self.extents.push_block(blk)?;
        self.pending.push((blk, self.cur_page));
        if self.pending.len() == MAX_GENERIC_XLOG_PAGES {
            self.flush_pending()?;
        }
        init_sift_page(
            &mut self.cur_page,
            SiftPageType::Data as u16,
            0,
            0,
            self.generation,
        );
        self.cur_used = 0;
        Ok(())
    }

    pub fn write(&mut self, mut data: &[u8]) -> Result<(), SiftError> {
        while !data.is_empty() {
            let room = SIFT_PAGE_PAYLOAD - self.cur_used;
            let take = data.len().min(room);
            page_data_mut(&mut self.cur_page)[self.cur_used..self.cur_used + take]
                .copy_from_slice(&data[..take]);
            self.cur_used += take;
            self.written += take as u64;
            data = &data[take..];
            if self.cur_used == SIFT_PAGE_PAYLOAD {
                self.emit_current_page()?;
            }
        }
        Ok(())
    }

    /// Zero-pads so the next byte's address inside its page buffer is a multiple of `align`
    /// (`sift_sw_align`, power of two `<= SIFT_SIMD_ALIGN`).
    pub fn align(&mut self, align: usize) -> Result<(), SiftError> {
        if align <= 1 || !align.is_power_of_two() || align > SIFT_SIMD_ALIGN {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid stream alignment {align}"),
            });
        }
        let page_off = (sift_host::SIFT_PAGE_DATA_OFFSET as usize) + self.cur_used;
        let rem = page_off & (align - 1);
        if rem != 0 {
            let pad = align - rem;
            let zeros = [0u8; SIFT_SIMD_ALIGN];
            self.write(&zeros[..pad])?;
        }
        Ok(())
    }

    /// Zero-pads the logical byte stream offset to an 8-byte boundary (`segw_sw_pad8`).
    pub fn pad8(&mut self) -> Result<(), SiftError> {
        let rem = (self.written & 7) as usize;
        if rem != 0 {
            let zeros = [0u8; 8];
            self.write(&zeros[..8 - rem])?;
        }
        Ok(())
    }

    /// Flushes any remaining bytes and returns the ordered extent list.
    pub fn finish(mut self) -> Result<Vec<ExtentRange>, SiftError> {
        if self.cur_used > 0 {
            self.emit_current_page()?;
        }
        self.flush_pending()?;
        Ok(self.extents.into_vec())
    }
}

/// 8-pin LRU stream reader over a segment's `SIFT_PT_DATA` extents (`SiftStreamReader`).
#[derive(Debug)]
pub struct StreamReader<'a, H: Host> {
    host: &'a H,
    rel: RelHandle,
    extents: Vec<ExtentRange>,
    pagestart: Vec<u32>,
    npages: u32,
    generation: u64,
    hint: usize,
    /// MRU-first pin cache `(blkno, used_bytes, page_image)`.
    pins: Vec<(BlockNo, usize, [u8; SIFT_RS_BLCKSZ])>,
}

impl<'a, H: Host> StreamReader<'a, H> {
    pub fn new(host: &'a H, rel: RelHandle, extents: Vec<ExtentRange>, generation: u64) -> Self {
        let (pagestart, npages) = extents_pagestart(&extents);
        Self {
            host,
            rel,
            extents,
            pagestart,
            npages,
            generation,
            hint: 0,
            pins: Vec::with_capacity(SIFT_SR_PINS),
        }
    }

    #[inline]
    pub const fn npages(&self) -> u32 {
        self.npages
    }

    #[inline]
    pub const fn max_bytes(&self) -> u64 {
        (self.npages as u64) * (SIFT_PAGE_PAYLOAD as u64)
    }

    fn fetch_page(&mut self, lpage: u32) -> Result<usize, SiftError> {
        let blk = extents_block(&self.extents, &self.pagestart, lpage, &mut self.hint)?;
        if let Some(pos) = self.pins.iter().position(|(b, _, _)| *b == blk) {
            if pos != 0 {
                let item = self.pins.remove(pos);
                self.pins.insert(0, item);
            }
            return Ok(0);
        }
        let mut raw = [0u8; SIFT_RS_BLCKSZ];
        self.host.read_page(self.rel, blk.as_u32(), &mut raw)?;
        let used = check_f1_page(blk, &raw, SiftPageType::Data, self.generation)?;
        if self.pins.len() == SIFT_SR_PINS {
            self.pins.pop();
        }
        self.pins.insert(0, (blk, used, raw));
        Ok(0)
    }

    /// Reads `len` bytes at logical stream offset `off` into `dst`.
    pub fn read_exact(&mut self, mut off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let mut dst_pos = 0usize;
        let mut remaining = dst.len();
        while remaining > 0 {
            let lpage = (off / SIFT_PAGE_PAYLOAD as u64) as u32;
            let page_off = (off % SIFT_PAGE_PAYLOAD as u64) as usize;
            let slot_idx = self.fetch_page(lpage)?;
            let (blk, used, page) = &self.pins[slot_idx];
            let take = remaining.min(SIFT_PAGE_PAYLOAD - page_off);
            if page_off + take > *used {
                return Err(corrupt_index(format!(
                    "stream read at off={off} len={take} exceeds written bytes ({used}) of block {}",
                    blk.as_u32()
                )));
            }
            let data_start = sift_host::SIFT_PAGE_DATA_OFFSET as usize + page_off;
            dst[dst_pos..dst_pos + take].copy_from_slice(&page[data_start..data_start + take]);
            off += take as u64;
            dst_pos += take;
            remaining -= take;
        }
        Ok(())
    }

    /// Allocates and reads `len` bytes from logical offset `off`.
    pub fn read_vec(&mut self, off: u64, len: usize) -> Result<Vec<u8>, SiftError> {
        let mut buf = vec![0u8; len];
        self.read_exact(off, &mut buf)?;
        Ok(buf)
    }

    /// Releases all pinned pages.
    pub fn release(&mut self) {
        self.pins.clear();
    }
}

/// Consistent snapshot of metapage + directory (`SiftDirSnapshot`).
#[derive(Clone, Debug, PartialEq)]
pub struct DirSnapshot {
    pub meta: SiftMetaPage,
    pub version: u32,
    pub segs: Vec<SiftSegEntry>,
    pub partial: bool,
    pub chain: Option<DirChain>,
}

/// Initializes Block 0 (metapage) and Block 1 (empty flat directory) atomically via `XlogGuard`.
pub fn init_store<H: Host>(
    host: &H,
    rel: RelHandle,
    meta: &SiftMetaPage,
) -> Result<CommitProof, SiftError> {
    let mut tx = XlogGuard::start(host, rel)?;
    let s0 = tx.register_full(BlockNo::new(SIFT_METAPAGE_BLKNO))?;
    write_meta_page(tx.page_mut(s0), meta)?;
    let s1 = tx.register_full(BlockNo::new(SIFT_DIRECTORY_BLKNO))?;
    Block1Directory::Flat {
        version: 1,
        segs: Vec::new(),
    }
    .write_to_page(tx.page_mut(s1))?;
    tx.commit(&SiftPageValidator)
}

/// Writes `meta` into an initialized `SIFT_PT_META` page.
pub fn write_meta_page(
    page: &mut [u8; SIFT_RS_BLCKSZ],
    meta: &SiftMetaPage,
) -> Result<(), SiftError> {
    let encoded = meta.encode();
    init_sift_page(page, SiftPageType::Meta as u16, 0, 0, 0);
    page_data_mut(page)[..encoded.len()].copy_from_slice(&encoded);
    set_page_used(page, encoded.len() as u16)
}

/// Reads and validates Block 0 (`SiftMetaPage`).
pub fn read_meta<H: Host>(host: &H, rel: RelHandle) -> Result<SiftMetaPage, SiftError> {
    let mut raw = [0u8; SIFT_RS_BLCKSZ];
    host.read_page(rel, SIFT_METAPAGE_BLKNO, &mut raw)?;
    let _ = check_f1_page(
        BlockNo::new(SIFT_METAPAGE_BLKNO),
        &raw,
        SiftPageType::Meta,
        0,
    )?;
    SiftMetaPage::decode(page_payload(&raw)?)
}

/// Reads and validates Block 1 directory header.
pub fn read_block1_dir<H: Host>(host: &H, rel: RelHandle) -> Result<Block1Directory, SiftError> {
    let mut raw = [0u8; SIFT_RS_BLCKSZ];
    host.read_page(rel, SIFT_DIRECTORY_BLKNO, &mut raw)?;
    let _ = check_f1_page(
        BlockNo::new(SIFT_DIRECTORY_BLKNO),
        &raw,
        SiftPageType::Directory,
        0,
    )?;
    Block1Directory::decode(page_payload(&raw)?)
}

/// Reads a complete directory snapshot (flat or chained), optionally pruned by `keys`.
pub fn read_dir<H: Host>(
    host: &H,
    rel: RelHandle,
    keys: Option<&SiftKeyRange>,
) -> Result<DirSnapshot, SiftError> {
    let meta = read_meta(host, rel)?;
    let dir1 = read_block1_dir(host, rel)?;
    match dir1 {
        Block1Directory::Flat { version, segs } => Ok(DirSnapshot {
            meta,
            version,
            segs,
            partial: false,
            chain: None,
        }),
        Block1Directory::Chained { version, root } => {
            let (segs, chain) = dirchain_read(host, rel, root, u64::from(version), keys)?;
            let partial = keys.is_some() && segs.len() < chain.nall as usize;
            Ok(DirSnapshot {
                meta,
                version,
                segs,
                partial,
                chain: Some(chain),
            })
        }
    }
}

/// Reserves a fresh segment generation on Block 0 (P6: logged before any page carries `generation`).
pub fn reserve_gen<H: Host>(host: &H, rel: RelHandle) -> Result<u64, SiftError> {
    let mut meta = read_meta(host, rel)?;
    let generation = meta.next_gen;
    meta.next_gen = meta
        .next_gen
        .checked_add(1)
        .ok_or_else(|| corrupt_index("metapage next_gen overflow"))?;
    let mut tx = XlogGuard::start(host, rel)?;
    let s0 = tx.register_delta(BlockNo::new(SIFT_METAPAGE_BLKNO))?;
    write_meta_page(tx.page_mut(s0), &meta)?;
    let _proof = tx.commit(&SiftPageValidator)?;
    Ok(generation)
}

/// Writes an immutable segment header (`SIFT_PT_SEGHEADER`) to `hdr_blk` via `XlogGuard`.
pub fn write_seghdr<H: Host>(
    host: &H,
    rel: RelHandle,
    hdr_blk: BlockNo,
    hdr: &SiftSegHeader,
) -> Result<CommitProof, SiftError> {
    let bytes = hdr.encode()?;
    let mut tx = XlogGuard::start(host, rel)?;
    let slot = tx.register_full(hdr_blk)?;
    let page = tx.page_mut(slot);
    init_sift_page(page, SiftPageType::SegHeader as u16, 0, 0, hdr.generation);
    page_data_mut(page)[..bytes.len()].copy_from_slice(&bytes);
    set_page_used(page, bytes.len() as u16)?;
    tx.commit(&SiftPageValidator)
}

/// Reads and validates an immutable segment header (`SIFT_PT_SEGHEADER`).
pub fn read_seghdr<H: Host>(
    host: &H,
    rel: RelHandle,
    entry: &SiftSegEntry,
) -> Result<SiftSegHeader, SiftError> {
    let blk = BlockNo::new(entry.header_blk);
    let mut raw = [0u8; SIFT_RS_BLCKSZ];
    host.read_page(rel, blk.as_u32(), &mut raw)?;
    let _ = check_f1_page(blk, &raw, SiftPageType::SegHeader, entry.generation)?;
    let hdr = SiftSegHeader::decode(page_payload(&raw)?)?;
    if hdr.generation != entry.generation {
        return Err(corrupt_index(format!(
            "segment header block {} generation {} != entry generation {}",
            entry.header_blk, hdr.generation, entry.generation
        )));
    }
    Ok(hdr)
}

/// Result of an atomic directory switch ([`publish_dir`]).
#[derive(Debug, Eq, PartialEq)]
pub struct DirPublishResult {
    pub version: u32,
    pub proof: Option<CommitProof>,
    pub new_chain_blocks: Vec<BlockNo>,
    pub retired_chain_extents: Vec<ExtentRange>,
    pub deferred: bool,
}

/// Atomically publishes an updated segment list (`new_segs`), automatically
/// promoting Block 1 to a chained directory once `new_segs.len() > caps.flat_max`
/// (or once already chained) and bumping `format_minor >= SIFT_FORMAT_MINOR_DIRCHAIN`.
#[allow(clippy::too_many_arguments)]
pub fn publish_dir<H: Host, F>(
    host: &H,
    rel: RelHandle,
    new_meta: &mut SiftMetaPage,
    new_segs: &[SiftSegEntry],
    parts: &[DirPart],
    caps: ChainCaps,
    chain_below: u32,
    below_mode: ChainBelowMode,
    alloc_block: F,
) -> Result<DirPublishResult, SiftError>
where
    F: FnMut(Option<u32>) -> Result<Option<BlockNo>, SiftError>,
{
    let cur = read_dir(host, rel, None)?;
    let next_version = cur.version.wrapping_add(1).max(1);
    let stay_flat = cur.chain.is_none() && new_segs.len() <= caps.flat_max && parts.is_empty();

    if stay_flat {
        let mut tx = XlogGuard::start(host, rel)?;
        let s0 = tx.register_delta(BlockNo::new(SIFT_METAPAGE_BLKNO))?;
        write_meta_page(tx.page_mut(s0), new_meta)?;
        let s1 = tx.register_delta(BlockNo::new(SIFT_DIRECTORY_BLKNO))?;
        Block1Directory::Flat {
            version: next_version,
            segs: new_segs.to_vec(),
        }
        .write_to_page(tx.page_mut(s1))?;
        let proof = tx.commit(&SiftPageValidator)?;
        return Ok(DirPublishResult {
            version: next_version,
            proof: Some(proof),
            new_chain_blocks: Vec::new(),
            retired_chain_extents: Vec::new(),
            deferred: false,
        });
    }

    let old_ref = cur.chain.as_ref().map(|c| (c, cur.segs.as_slice()));
    let write_res = dirchain_write(
        host,
        rel,
        u64::from(next_version),
        old_ref,
        new_segs,
        parts,
        caps,
        chain_below,
        below_mode,
        alloc_block,
    )?;
    if write_res.deferred {
        return Ok(DirPublishResult {
            version: cur.version,
            proof: None,
            new_chain_blocks: write_res.new_blocks,
            retired_chain_extents: Vec::new(),
            deferred: true,
        });
    }

    if new_meta.format_minor < SIFT_FORMAT_MINOR_DIRCHAIN {
        new_meta.format_minor = SIFT_FORMAT_MINOR_DIRCHAIN;
    }
    let mut tx = XlogGuard::start(host, rel)?;
    let s0 = tx.register_delta(BlockNo::new(SIFT_METAPAGE_BLKNO))?;
    write_meta_page(tx.page_mut(s0), new_meta)?;
    let s1 = tx.register_delta(BlockNo::new(SIFT_DIRECTORY_BLKNO))?;
    Block1Directory::Chained {
        version: next_version,
        root: write_res.root,
    }
    .write_to_page(tx.page_mut(s1))?;
    let proof = tx.commit(&SiftPageValidator)?;
    let retired_chain_extents = blocks_to_extents(&write_res.retired_blocks)?;

    Ok(DirPublishResult {
        version: next_version,
        proof: Some(proof),
        new_chain_blocks: write_res.new_blocks,
        retired_chain_extents,
        deferred: false,
    })
}

/// Collects every block referenced by metapage, directory, chain pages, segments,
/// and freelist, rejecting any duplicate ownership or out-of-bounds block (`sift_store_verify`).
pub fn verify_store<H: Host>(host: &H, rel: RelHandle) -> Result<HashSet<u32>, SiftError> {
    let snap = read_dir(host, rel, None)?;
    let hwm = snap.meta.high_water;
    if hwm < SIFT_FIRST_DATA_BLKNO {
        return Err(corrupt_index(format!(
            "metapage high_water {hwm} < {SIFT_FIRST_DATA_BLKNO}"
        )));
    }
    let mut referenced = HashSet::new();
    let mut mark = |blk: u32, what: &str| -> Result<(), SiftError> {
        if blk >= hwm {
            return Err(corrupt_index(format!(
                "{what} block {blk} >= high_water {hwm}"
            )));
        }
        if !referenced.insert(blk) {
            return Err(corrupt_index(format!(
                "block {blk} referenced twice (second owner: {what})"
            )));
        }
        Ok(())
    };
    mark(SIFT_METAPAGE_BLKNO, "metapage")?;
    mark(SIFT_DIRECTORY_BLKNO, "directory")?;

    if let Some(chain) = &snap.chain {
        for &b in &chain.blocks {
            mark(b.as_u32(), "dirchain")?;
        }
    }

    for seg in &snap.segs {
        match seg.seg_kind() {
            Some(SiftSegKind::Immutable) => {
                mark(seg.header_blk, "segment header")?;
                let hdr = read_seghdr(host, rel, seg)?;
                for ext in &hdr.extents {
                    for b in ext.blocks() {
                        mark(b.as_u32(), "segment extent")?;
                    }
                }
                if hdr.live_npages > 0 {
                    for i in 0..hdr.live_npages {
                        mark(hdr.live_first + i, "liveness page")?;
                    }
                }
            }
            Some(SiftSegKind::WbufOpen | SiftSegKind::WbufSealed | SiftSegKind::Tomb) => {
                mark(seg.header_blk, "lane header")?;
                walk_wbuf_lane_blocks(host, rel, seg, |blk| mark(blk, "lane data page"))?;
            }
            Some(SiftSegKind::ValRun) => {
                mark(seg.header_blk, "valrun header")?;
            }
            None => {
                return Err(corrupt_index(format!(
                    "segment generation {} has unknown kind {}",
                    seg.generation, seg.kind
                )));
            }
        }
    }

    let (fl_pages, fl_records) = walk_freelist(host, rel, &snap.meta)?;
    verify_freelist_extents(&fl_records, hwm)?;
    for b in fl_pages {
        mark(b.as_u32(), "freelist page")?;
    }
    for ext in fl_records {
        for blk in ext.start..ext.end() {
            mark(blk, "free extent")?;
        }
    }
    Ok(referenced)
}

/// Finds orphan blocks in `[2, high_water)` not referenced by the directory or freelist.
pub fn find_orphans<H: Host>(host: &H, rel: RelHandle) -> Result<Vec<BlockNo>, SiftError> {
    let meta = read_meta(host, rel)?;
    let referenced = verify_store(host, rel)?;
    let mut orphans = Vec::new();
    for blk in SIFT_FIRST_DATA_BLKNO..meta.high_water {
        if !referenced.contains(&blk) {
            orphans.push(BlockNo::new(blk));
        }
    }
    Ok(orphans)
}

pub(crate) fn walk_wbuf_lane_blocks<H: Host>(
    host: &H,
    rel: RelHandle,
    seg: &SiftSegEntry,
    mut on_data_blk: impl FnMut(u32) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let mut raw = [0u8; SIFT_RS_BLCKSZ];
    host.read_page(rel, seg.header_blk, &mut raw)?;
    let _ = check_f1_page(
        BlockNo::new(seg.header_blk),
        &raw,
        SiftPageType::WbufHeader,
        seg.generation,
    )?;
    let wh = crate::wire::SiftWbufHeader::decode(page_payload(&raw)?)?;
    for lane in &wh.lanes {
        let mut blk = lane.head;
        while blk != BlockNo::INVALID.as_u32() {
            on_data_blk(blk)?;
            host.read_page(rel, blk, &mut raw)?;
            let _ = check_f1_page(
                BlockNo::new(blk),
                &raw,
                SiftPageType::WbufData,
                seg.generation,
            )?;
            let head = crate::wire::SiftLanePageHead::decode(page_payload(&raw)?)?;
            blk = head.next;
        }
    }
    Ok(())
}
