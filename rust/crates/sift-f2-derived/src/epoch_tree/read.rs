//! `EpochTree` (`PGE3`) reader, point lookup, range scan, and legacy `PGE1`/`PGE2` chain I/O.

use sift_f2_wire::epoch_wire::{
    EPOCH_CAP, EPOCH_MAGIC, EPOCH_REV_MAGIC, EPOCH_TREE_BRANCH_CAP, EPOCH_TREE_FLAG_LZ4,
    EPOCH_TREE_HDR, EPOCH_TREE_LEAF_CAP, EPOCH_TREE_LEVELS, EPOCH_TREE_LZ4_CAP, EpochBranchEntry,
    EpochKey, EpochPageHdr, EpochTreePageHdr, SiftDerivedEpoch, SiftDerivedWatermark, SortedEpochs,
};
use sift_f2_wire::page::{
    BLCKSZ, MAX_GENERIC_XLOG_PAGES, PageReader, PageWriter, SIFT_PAGE_PAYLOAD, SiftPageType,
};
use sift_host::{AllocatedExtent, Host, RelHandle, SiftError};

use crate::record::INVALID_BLOCK_NUMBER;
use crate::v4_leaf::Lz4Codec;

use super::{DerivedBlockAlloc, commit_full_pages, epoch_chain_pages};

/// Decoded `EpochTree` state read from disk.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EpochTreeReadResult {
    pub epochs: Vec<SiftDerivedEpoch>,
    pub pages: Vec<u32>,
    pub leaf_end: Vec<usize>,
    pub visited_pages: u32,
}

fn decode_epoch_tree_leaf<C: Lz4Codec + ?Sized>(
    codec: &C,
    blkno: u32,
    page: &PageReader<'_>,
    hdr: EpochTreePageHdr,
) -> Result<Vec<SiftDerivedEpoch>, SiftError> {
    let n = usize::from(hdr.n);
    let is_lz4 = (hdr.flags & EPOCH_TREE_FLAG_LZ4) != 0;
    let cap = if is_lz4 {
        EPOCH_TREE_LZ4_CAP
    } else {
        EPOCH_TREE_LEAF_CAP
    };
    let used = page.used();
    let raw_bytes = n * SiftDerivedEpoch::WIRE_SIZE;
    if n == 0
        || n > cap
        || used <= EPOCH_TREE_HDR
        || used > SIFT_PAGE_PAYLOAD
        || (!is_lz4 && used != EPOCH_TREE_HDR + raw_bytes)
    {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blkno} has an invalid Format 2.5 EpochTree leaf page."),
            detail: format!("n={n} used={used} lz4={is_lz4}"),
        });
    }
    let payload = &page.payload()[EPOCH_TREE_HDR..];
    let raw_buf: Vec<u8>;
    let raw: &[u8] = if is_lz4 {
        let mut dst = vec![0u8; raw_bytes];
        codec
            .lz4_decompress(payload, &mut dst)
            .map_err(|_| SiftError::CorruptIndex {
                msg: format!("Block {blkno} has a corrupted LZ4 Format 2.5 EpochTree leaf."),
                detail: String::new(),
            })?;
        raw_buf = dst;
        &raw_buf
    } else {
        payload
    };

    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let off = i * SiftDerivedEpoch::WIRE_SIZE;
        out.push(SiftDerivedEpoch::decode(
            &raw[off..off + SiftDerivedEpoch::WIRE_SIZE],
        )?);
    }
    Ok(out)
}

fn decode_epoch_tree_branch(
    blkno: u32,
    page: &PageReader<'_>,
    hdr: EpochTreePageHdr,
    expected_sub: Option<u32>,
) -> Result<Vec<EpochBranchEntry>, SiftError> {
    let n = usize::from(hdr.n);
    let is_lz4 = (hdr.flags & EPOCH_TREE_FLAG_LZ4) != 0;
    let raw_bytes = n * EpochBranchEntry::WIRE_SIZE;
    let used = page.used();
    if is_lz4
        || n == 0
        || n > EPOCH_TREE_BRANCH_CAP
        || used != EPOCH_TREE_HDR + raw_bytes
        || used > SIFT_PAGE_PAYLOAD
    {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blkno} has an invalid Format 2.5 EpochTree branch page."),
            detail: format!("n={n} used={used}"),
        });
    }
    let payload = &page.payload()[EPOCH_TREE_HDR..];
    let mut entries = Vec::with_capacity(n);
    let mut sum = 0u64;
    for i in 0..n {
        let off = i * EpochBranchEntry::WIRE_SIZE;
        let e = EpochBranchEntry::decode(&payload[off..off + EpochBranchEntry::WIRE_SIZE])?;
        if e.child_blk == INVALID_BLOCK_NUMBER || e.subtree_count == 0 {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blkno} has an invalid Format 2.5 EpochTree branch entry."),
                detail: format!("idx={i} child={} sub={}", e.child_blk, e.subtree_count),
            });
        }
        // NOTE: Epochs are ordered by `EpochKey { part_id, src_gen }` while on-disk
        // `EpochBranchEntry` stores `max_src_gen`; separators legitimately drop across
        // partition boundaries. Strict `EpochKey` monotonicity is verified across leaves.
        sum += u64::from(e.subtree_count);
        entries.push(e);
    }
    if let Some(exp) = expected_sub
        && sum != u64::from(exp)
    {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blkno} has an EpochTree branch count mismatch."),
            detail: format!("sum={sum} expected={exp}"),
        });
    }
    Ok(entries)
}

struct EpochTreeWalk<'a, H: Host, C: Lz4Codec + ?Sized> {
    host: &'a H,
    codec: &'a C,
    rel: RelHandle,
    total_count: u32,
    expected_pages: u32,
    visited_pages: u32,
    epochs: Vec<SiftDerivedEpoch>,
    leaf_end: Vec<usize>,
    level_blks: [Vec<u32>; EPOCH_TREE_LEVELS],
    prev_key: Option<EpochKey>,
}

impl<H: Host, C: Lz4Codec + ?Sized> EpochTreeWalk<'_, H, C> {
    fn visit(&mut self, blkno: u32, level: u16, expected_sub: u32) -> Result<(), SiftError> {
        let mut buf = [0u8; BLCKSZ];
        self.host.read_page(self.rel, blkno, &mut buf)?;
        let pr = PageReader::open(&buf)?;
        pr.expect(SiftPageType::DerivedLink, 0, 0)?;
        pr.verify_sum()?;
        let hdr = EpochTreePageHdr::decode(pr.payload())?;
        if hdr.level != level {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blkno} EpochTree level mismatch."),
                detail: format!("found {} expected {level}", hdr.level),
            });
        }
        self.visited_pages = self.visited_pages.saturating_add(1);
        if self.visited_pages > self.expected_pages {
            return Err(SiftError::CorruptIndex {
                msg: format!("EpochTree at block {blkno} exceeds its recorded page count."),
                detail: format!(
                    "visited={} expected={}",
                    self.visited_pages, self.expected_pages
                ),
            });
        }
        self.level_blks[usize::from(level)].push(blkno);

        if level == 0 {
            let items = decode_epoch_tree_leaf(self.codec, blkno, &pr, hdr)?;
            if expected_sub != 0 && items.len() != expected_sub as usize {
                return Err(SiftError::CorruptIndex {
                    msg: format!("Block {blkno} has an EpochTree leaf count mismatch."),
                    detail: format!("found {} expected {expected_sub}", items.len()),
                });
            }
            if self.epochs.len() + items.len() > self.total_count as usize {
                return Err(SiftError::CorruptIndex {
                    msg: format!("Block {blkno} exceeds the EpochTree entry count."),
                    detail: String::new(),
                });
            }
            for item in items {
                let k = item.key();
                if let Some(prev) = self.prev_key
                    && prev >= k
                {
                    return Err(SiftError::CorruptIndex {
                        msg: format!("Block {blkno} has unordered Format 2.5 EpochTree entries."),
                        detail: format!("prev={prev:?} next={k:?}"),
                    });
                }
                self.prev_key = Some(k);
                self.epochs.push(item);
            }
            self.leaf_end.push(self.epochs.len());
            return Ok(());
        }

        let children = decode_epoch_tree_branch(blkno, &pr, hdr, Some(expected_sub))?;
        for child in children {
            self.visit(child.child_blk, level - 1, child.subtree_count)?;
        }
        Ok(())
    }
}

/// Reads and strictly validates a Format 2.5 `EpochTree` (`PGE3`), enforcing
/// strict `EpochKey { part_id, src_gen }` monotonicity across all leaves.
pub fn read_epoch_tree<H: Host, C: Lz4Codec + ?Sized>(
    host: &H,
    codec: &C,
    rel: RelHandle,
    mark: &SiftDerivedWatermark,
    levels: u16,
    expected_pages: u32,
) -> Result<EpochTreeReadResult, SiftError> {
    if levels == 0
        || usize::from(levels) > EPOCH_TREE_LEVELS
        || expected_pages == 0
        || mark.head == INVALID_BLOCK_NUMBER
    {
        return Err(SiftError::CorruptIndex {
            msg: "Invalid Format 2.5 EpochTree anchor.".to_owned(),
            detail: format!("head={} levels={levels} pages={expected_pages}", mark.head),
        });
    }
    let mut walk = EpochTreeWalk {
        host,
        codec,
        rel,
        total_count: mark.count,
        expected_pages,
        visited_pages: 0,
        epochs: Vec::with_capacity(mark.count as usize),
        leaf_end: Vec::new(),
        level_blks: [Vec::new(), Vec::new(), Vec::new()],
        prev_key: None,
    };
    walk.visit(mark.head, levels - 1, mark.count)?;
    if walk.epochs.len() != mark.count as usize || walk.visited_pages != expected_pages {
        return Err(SiftError::CorruptIndex {
            msg: "Format 2.5 EpochTree totals disagree with its root.".to_owned(),
            detail: format!(
                "read={} expected={} pages={} expected_pages={}",
                walk.epochs.len(),
                mark.count,
                walk.visited_pages,
                expected_pages
            ),
        });
    }
    let mut pages = Vec::with_capacity(expected_pages as usize);
    for lv in 0..usize::from(levels) {
        pages.extend_from_slice(&walk.level_blks[lv]);
    }
    Ok(EpochTreeReadResult {
        epochs: walk.epochs,
        pages,
        leaf_end: walk.leaf_end,
        visited_pages: walk.visited_pages,
    })
}

/// Point lookup of `key: EpochKey` directly in a stored `EpochTree` (`PGE3`).
#[allow(clippy::too_many_arguments)]
pub fn lookup_epoch_tree<H: Host, C: Lz4Codec + ?Sized>(
    host: &H,
    codec: &C,
    rel: RelHandle,
    mark: &SiftDerivedWatermark,
    levels: u16,
    expected_pages: u32,
    key: EpochKey,
) -> Result<Option<SiftDerivedEpoch>, SiftError> {
    let tree = read_epoch_tree(host, codec, rel, mark, levels, expected_pages)?;
    let sorted = SortedEpochs::validate(&tree.epochs)?;
    Ok(sorted.find(key).copied())
}

/// Inclusive range scan `[lo, hi]` by strongly-typed `EpochKey` on an `EpochTree`.
#[allow(clippy::too_many_arguments)]
pub fn scan_epoch_tree_range<H: Host, C: Lz4Codec + ?Sized>(
    host: &H,
    codec: &C,
    rel: RelHandle,
    mark: &SiftDerivedWatermark,
    levels: u16,
    expected_pages: u32,
    lo: EpochKey,
    hi: EpochKey,
) -> Result<Vec<SiftDerivedEpoch>, SiftError> {
    if lo > hi {
        return Ok(Vec::new());
    }
    let tree = read_epoch_tree(host, codec, rel, mark, levels, expected_pages)?;
    let sorted = SortedEpochs::validate(&tree.epochs)?;
    let slice = sorted.as_slice();
    let start = slice.partition_point(|e| e.key() < lo);
    let end = slice.partition_point(|e| e.key() <= hi);
    Ok(slice[start..end].to_vec())
}

/// Reads a legacy `PGE1` (forward) or `PGE2` (reverse) chained epoch list.
pub fn read_epoch_chain<H: Host>(
    host: &H,
    rel: RelHandle,
    mark: &SiftDerivedWatermark,
) -> Result<(Vec<SiftDerivedEpoch>, Vec<u32>, bool), SiftError> {
    let npages = epoch_chain_pages(mark.count);
    if npages == 0 {
        return Ok((Vec::new(), Vec::new(), false));
    }
    if mark.head == INVALID_BLOCK_NUMBER {
        return Err(SiftError::CorruptIndex {
            msg: "Missing head block for out-of-line epoch chain.".to_owned(),
            detail: String::new(),
        });
    }
    let mut epochs = vec![SiftDerivedEpoch::default(); mark.count as usize];
    let mut blocks = vec![INVALID_BLOCK_NUMBER; npages];
    let mut blk = mark.head;
    let mut rev = false;

    for step in 0..npages {
        let mut buf = [0u8; BLCKSZ];
        host.read_page(rel, blk, &mut buf)?;
        let pr = PageReader::open(&buf)?;
        pr.expect(SiftPageType::DerivedLink, 0, 0)?;
        pr.verify_sum()?;
        let hdr = EpochPageHdr::decode(pr.payload())?;
        if step == 0 {
            if hdr.magic == EPOCH_REV_MAGIC {
                rev = true;
            } else if hdr.magic != EPOCH_MAGIC {
                return Err(SiftError::CorruptIndex {
                    msg: format!("Block {blk} has an invalid derived validation page."),
                    detail: format!("magic=0x{:08x}", hdr.magic),
                });
            }
        }
        let expected_magic = if rev { EPOCH_REV_MAGIC } else { EPOCH_MAGIC };
        let p = if rev { npages - 1 - step } else { step };
        let at = p * EPOCH_CAP;
        let expected_n = ((mark.count as usize) - at).min(EPOCH_CAP);
        let bytes = expected_n * SiftDerivedEpoch::WIRE_SIZE;
        let expect_next = step + 1 < npages;
        if hdr.magic != expected_magic
            || hdr.n as usize != expected_n
            || pr.used() != EpochPageHdr::WIRE_SIZE + bytes
            || (hdr.next != INVALID_BLOCK_NUMBER) != expect_next
        {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blk} has an invalid derived validation page."),
                detail: String::new(),
            });
        }
        blocks[p] = blk;
        let body = &pr.payload()[EpochPageHdr::WIRE_SIZE..];
        for i in 0..expected_n {
            let off = i * SiftDerivedEpoch::WIRE_SIZE;
            epochs[at + i] =
                SiftDerivedEpoch::decode(&body[off..off + SiftDerivedEpoch::WIRE_SIZE])?;
        }
        blk = hdr.next;
    }
    Ok((epochs, blocks, rev))
}

/// Writes a reverse-chained `PGE2` epoch list with tail reuse (`sift_derived_write_epochs`).
#[allow(clippy::too_many_arguments)]
pub fn write_epoch_chain<H: Host, A: DerivedBlockAlloc>(
    host: &H,
    rel: RelHandle,
    alloc: &A,
    epochs: SortedEpochs<'_>,
    old_epochs: Option<&[SiftDerivedEpoch]>,
    old_blocks: Option<&[u32]>,
    old_rev: bool,
    generation: u64,
    below: Option<u32>,
) -> Result<(u32, Vec<u32>), SiftError> {
    let slice = epochs.as_slice();
    let count = epoch_chain_pages(slice.len() as u32);
    if count == 0 {
        return Ok((INVALID_BLOCK_NUMBER, Vec::new()));
    }
    let mut pages = vec![INVALID_BLOCK_NUMBER; count];
    let mut reuse = 0usize;
    if old_rev && let (Some(oe), Some(ob)) = (old_epochs, old_blocks) {
        let old_count = epoch_chain_pages(oe.len() as u32);
        let limit = count.min(old_count).min(ob.len());
        while reuse < limit {
            let start = reuse * EPOCH_CAP;
            let n = (slice.len() - start).min(EPOCH_CAP);
            let old_n = (oe.len() - start).min(EPOCH_CAP);
            let blk = ob[reuse];
            let below_ok = below.is_none_or(|b| blk < b);
            if n != old_n || !below_ok || slice[start..start + n] != oe[start..start + n] {
                break;
            }
            pages[reuse] = blk;
            reuse += 1;
        }
    }

    let mut pending: Vec<(AllocatedExtent, Box<[u8; BLCKSZ]>)> = Vec::new();
    for page_idx in reuse..count {
        let start = page_idx * EPOCH_CAP;
        let n = (slice.len() - start).min(EPOCH_CAP);
        let prev_blk = if page_idx > 0 {
            pages[page_idx - 1]
        } else {
            INVALID_BLOCK_NUMBER
        };
        let ext = alloc.alloc_meta_block()?;
        let blk = ext.range().start.as_u32();
        pages[page_idx] = blk;

        let mut img = Box::new([0u8; BLCKSZ]);
        let mut pw = PageWriter::init(&mut img, SiftPageType::DerivedLink, generation, 0);
        let hdr = EpochPageHdr {
            magic: EPOCH_REV_MAGIC,
            n: n as u32,
            crc32c: 0,
            next: prev_blk,
        };
        let mut hb = [0u8; EpochPageHdr::WIRE_SIZE];
        hdr.encode(&mut hb)?;
        pw.write_payload_at(0, &hb)?;
        let mut off = EpochPageHdr::WIRE_SIZE;
        crate::ledger::write::append_epochs_to_page(&mut pw, &mut off, &slice[start..start + n])?;
        pw.set_used(off)?;
        pw.seal()?;
        pending.push((ext, img));
        if pending.len() == MAX_GENERIC_XLOG_PAGES {
            commit_full_pages(host, rel, alloc, generation, &mut pending)?;
        }
    }
    commit_full_pages(host, rel, alloc, generation, &mut pending)?;
    Ok((pages[count - 1], pages))
}
