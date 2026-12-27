#![forbid(unsafe_code)]

//! Safe callback-driven EpochChain (`PGE1`/`PGE2`) and CoW EpochTree (`PGE3`)
//! reader/writer backing `src/col/f2/derived/ledger_epochs.c`.

use sift_f2_wire::epoch_wire::{
    EPOCH_CAP, EPOCH_MAGIC, EPOCH_REV_MAGIC, EPOCH_TREE_BRANCH_CAP, EPOCH_TREE_FLAG_LZ4,
    EPOCH_TREE_HDR, EPOCH_TREE_LEAF_CAP, EPOCH_TREE_LEVELS, EPOCH_TREE_LZ4_CAP, EPOCH_TREE_MAGIC,
    EPOCH_TREE_PAYLOAD, SiftDerivedEpoch, SiftDerivedWatermark,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_PAYLOAD};
use sift_host::SiftError;

use crate::dir_codec::compute_tree_shape_levels;
use crate::ledger_ops::{
    count_reusable_epoch_pages, decode_epoch_leaf_payload, encode_epoch_leaf_payload,
    plan_epoch_tree_layout,
};
use crate::record::INVALID_BLOCK_NUMBER;
use crate::v4_leaf::Lz4Codec;

use super::{DerivedPageHost, corrupt_blk, flush_batch, open_derived_page, seal_derived_page};

const EPOCH_BYTES: usize = SiftDerivedEpoch::WIRE_SIZE; // 32 bytes
const EPOCH_BRANCH_BYTES: usize = 16;

#[derive(Copy, Clone, Debug, Default)]
struct EpochBranch {
    max_src_gen: u64,
    child_blk: u32,
    subtree_count: u32,
}

impl EpochBranch {
    fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.max_src_gen.to_le_bytes());
        out.extend_from_slice(&self.child_blk.to_le_bytes());
        out.extend_from_slice(&self.subtree_count.to_le_bytes());
    }

    fn decode(raw: &[u8]) -> Option<Self> {
        if raw.len() < EPOCH_BRANCH_BYTES {
            return None;
        }
        Some(Self {
            max_src_gen: u64::from_le_bytes(raw[0..8].try_into().ok()?),
            child_blk: u32::from_le_bytes(raw[8..12].try_into().ok()?),
            subtree_count: u32::from_le_bytes(raw[12..16].try_into().ok()?),
        })
    }
}

fn decode_epoch_slice(raw: &[u8], count: usize) -> Option<Vec<SiftDerivedEpoch>> {
    if raw.len() != count * EPOCH_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        out.push(SiftDerivedEpoch::decode(&raw[i * EPOCH_BYTES..(i + 1) * EPOCH_BYTES]).ok()?);
    }
    Some(out)
}

fn encode_epoch_slice(items: &[SiftDerivedEpoch], out: &mut Vec<u8>) {
    for e in items {
        let mut buf = [0u8; EPOCH_BYTES];
        let _ = e.encode(&mut buf);
        out.extend_from_slice(&buf);
    }
}

/// Result of reading a `PGE1`/`PGE2` epoch chain (`sift_derived_read_epochs`).
#[derive(Clone, Debug)]
pub struct EpochChainReadOut {
    pub epochs: Vec<SiftDerivedEpoch>,
    pub blocks: Vec<u32>,
    pub is_rev: bool,
    pub same: bool,
    pub pages_read: u64,
}

/// Reads and validates a `PGE1`/`PGE2` epoch chain via `host`.
pub fn read_epoch_chain_io<H: DerivedPageHost>(
    host: &mut H,
    mark: &SiftDerivedWatermark,
    check: Option<&[SiftDerivedEpoch]>,
    collect: bool,
) -> Result<EpochChainReadOut, SiftError> {
    host.note_read_epochs();
    let count = mark.count as usize;
    let npages = if count == 0 {
        0
    } else {
        count.div_ceil(EPOCH_CAP)
    };
    let mut epochs = if collect {
        vec![SiftDerivedEpoch::default(); count]
    } else {
        Vec::new()
    };
    let mut blocks = if collect {
        vec![INVALID_BLOCK_NUMBER; npages]
    } else {
        Vec::new()
    };
    let mut blk = mark.head;
    let mut same = true;
    let mut rev = false;
    let mut pages_read = 0u64;
    let mut raw = [0u8; BLCKSZ];

    for step in 0..npages {
        host.read_page(blk, &mut raw)?;
        pages_read += 1;
        let payload = open_derived_page(&raw, blk, 0, "derived validation page")?;
        if payload.len() < 16 {
            return Err(corrupt_blk(blk, "derived validation page"));
        }
        let magic = u32::from_le_bytes(payload[0..4].try_into().unwrap_or([0; 4]));
        let n = u32::from_le_bytes(payload[4..8].try_into().unwrap_or([0; 4])) as usize;
        let next = u32::from_le_bytes(payload[12..16].try_into().unwrap_or([0; 4]));
        if step == 0 {
            if magic == EPOCH_REV_MAGIC {
                rev = true;
            } else if magic != EPOCH_MAGIC {
                return Err(corrupt_blk(blk, "derived validation page"));
            }
        }
        let p = if rev { npages - 1 - step } else { step };
        let at = p * EPOCH_CAP;
        let expected_n = (count - at).min(EPOCH_CAP);
        let expected_magic = if rev { EPOCH_REV_MAGIC } else { EPOCH_MAGIC };
        let has_next = next != INVALID_BLOCK_NUMBER;
        if magic != expected_magic
            || n != expected_n
            || payload.len() != 16 + n * EPOCH_BYTES
            || has_next != (step + 1 < npages)
        {
            return Err(corrupt_blk(blk, "derived validation page"));
        }
        let Some(decoded) = decode_epoch_slice(&payload[16..], n) else {
            return Err(corrupt_blk(blk, "derived validation page"));
        };
        if collect {
            blocks[p] = blk;
            epochs[at..at + n].copy_from_slice(&decoded);
        }
        if let Some(chk) = check
            && chk.get(at..at + n) != Some(decoded.as_slice())
        {
            same = false;
        }
        blk = next;
    }

    Ok(EpochChainReadOut {
        epochs,
        blocks,
        is_rev: rev,
        same,
        pages_read,
    })
}

/// Result of reading a Format 2.5 `PGE3` EpochTree (`sift_derived_read_epoch_tree`).
#[derive(Clone, Debug)]
pub struct EpochTreeReadOut {
    pub epochs: Vec<SiftDerivedEpoch>,
    pub blocks: Vec<u32>,
    pub leaf_ends: Vec<i32>,
    pub same: bool,
    pub pages_read: u64,
}

struct TreeReadCtx<'a, H: DerivedPageHost, C: Lz4Codec> {
    host: &'a mut H,
    lz4: &'a C,
    check: Option<&'a [SiftDerivedEpoch]>,
    collect: bool,
    total_count: usize,
    read_count: usize,
    expected_pages: u32,
    visited_pages: u32,
    epochs: Vec<SiftDerivedEpoch>,
    leaf_ends: Vec<i32>,
    level_blks: [Vec<u32>; EPOCH_TREE_LEVELS],
    prev_epoch: Option<SiftDerivedEpoch>,
    same: bool,
    pages_read: u64,
}

impl<H: DerivedPageHost, C: Lz4Codec> TreeReadCtx<'_, H, C> {
    fn visit(&mut self, blk: u32, level: usize, expected_sub: u32) -> Result<(), SiftError> {
        let mut raw = [0u8; BLCKSZ];
        self.host.read_page(blk, &mut raw)?;
        self.pages_read += 1;
        let payload = open_derived_page(&raw, blk, 0, "Format 2.5 EpochTree page")?;
        if payload.len() <= EPOCH_TREE_HDR || payload.len() > SIFT_PAGE_PAYLOAD {
            return Err(corrupt_blk(blk, "Format 2.5 EpochTree page"));
        }
        let magic = u32::from_le_bytes(payload[0..4].try_into().unwrap_or([0; 4]));
        let pg_level = u16::from_le_bytes(payload[4..6].try_into().unwrap_or([0; 2])) as usize;
        let n = u16::from_le_bytes(payload[6..8].try_into().unwrap_or([0; 2])) as usize;
        let flags = u16::from_le_bytes(payload[12..14].try_into().unwrap_or([0; 2]));
        let reserved = u16::from_le_bytes(payload[14..16].try_into().unwrap_or([0; 2]));
        let is_lz4 = (flags & EPOCH_TREE_FLAG_LZ4) != 0;
        let esz = if level == 0 {
            EPOCH_BYTES
        } else {
            EPOCH_BRANCH_BYTES
        };
        let cap = if level == 0 {
            if is_lz4 {
                EPOCH_TREE_LZ4_CAP
            } else {
                EPOCH_TREE_LEAF_CAP
            }
        } else {
            EPOCH_TREE_BRANCH_CAP
        };
        if magic != EPOCH_TREE_MAGIC
            || pg_level != level
            || (flags & !EPOCH_TREE_FLAG_LZ4) != 0
            || reserved != 0
            || n == 0
            || n > cap
            || (is_lz4 && level != 0)
            || (!is_lz4 && payload.len() != EPOCH_TREE_HDR + n * esz)
        {
            return Err(corrupt_blk(blk, "Format 2.5 EpochTree page"));
        }
        self.visited_pages += 1;
        if self.visited_pages > self.expected_pages {
            return Err(SiftError::CorruptIndex {
                msg: format!("EpochTree at block {blk} exceeds its recorded page count."),
                detail: String::new(),
            });
        }
        if self.collect {
            self.level_blks[level].push(blk);
        }
        if level == 0 {
            if expected_sub != 0 && n as u32 != expected_sub {
                return Err(SiftError::CorruptIndex {
                    msg: format!("Block {blk} has an EpochTree leaf count mismatch."),
                    detail: String::new(),
                });
            }
            if self.read_count + n > self.total_count {
                return Err(SiftError::CorruptIndex {
                    msg: format!("Block {blk} exceeds the EpochTree entry count."),
                    detail: String::new(),
                });
            }
            let (raw_dec, last_ep) = decode_epoch_leaf_payload(
                self.lz4,
                &payload[EPOCH_TREE_HDR..],
                n,
                is_lz4,
                self.prev_epoch,
            )?;
            let Some(decoded) = decode_epoch_slice(&raw_dec, n) else {
                return Err(corrupt_blk(blk, "Format 2.5 EpochTree page"));
            };
            self.prev_epoch = Some(last_ep);
            if self.collect {
                self.epochs[self.read_count..self.read_count + n].copy_from_slice(&decoded);
                self.leaf_ends.push((self.read_count + n) as i32);
            }
            if let Some(chk) = self.check
                && chk.get(self.read_count..self.read_count + n) != Some(decoded.as_slice())
            {
                self.same = false;
            }
            self.read_count += n;
            return Ok(());
        }
        let mut branches = Vec::with_capacity(n);
        let mut sum = 0u64;
        for i in 0..n {
            let off = EPOCH_TREE_HDR + i * EPOCH_BRANCH_BYTES;
            let Some(b) = EpochBranch::decode(&payload[off..off + EPOCH_BRANCH_BYTES]) else {
                return Err(corrupt_blk(blk, "Format 2.5 EpochTree branch entry"));
            };
            if b.child_blk == INVALID_BLOCK_NUMBER || b.subtree_count == 0 {
                return Err(corrupt_blk(blk, "Format 2.5 EpochTree branch entry"));
            }
            sum += u64::from(b.subtree_count);
            branches.push(b);
        }
        if expected_sub != 0 && sum != u64::from(expected_sub) {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blk} has an EpochTree branch count mismatch."),
                detail: String::new(),
            });
        }
        for b in branches {
            self.visit(b.child_blk, level - 1, b.subtree_count)?;
        }
        Ok(())
    }
}

/// Reads and validates a Format 2.5 `PGE3` EpochTree via `host`.
pub fn read_epoch_tree_io<H: DerivedPageHost, C: Lz4Codec>(
    host: &mut H,
    lz4: &C,
    mark: &SiftDerivedWatermark,
    levels: u16,
    expected_pages: u32,
    check: Option<&[SiftDerivedEpoch]>,
    collect: bool,
) -> Result<EpochTreeReadOut, SiftError> {
    let lv = usize::from(levels);
    if lv == 0 || lv > EPOCH_TREE_LEVELS || expected_pages == 0 || mark.head == INVALID_BLOCK_NUMBER
    {
        return Err(SiftError::CorruptIndex {
            msg: "Invalid Format 2.5 EpochTree anchor.".to_owned(),
            detail: String::new(),
        });
    }
    let total = mark.count as usize;
    let mut ctx = TreeReadCtx {
        host,
        lz4,
        check,
        collect,
        total_count: total,
        read_count: 0,
        expected_pages,
        visited_pages: 0,
        epochs: if collect {
            vec![SiftDerivedEpoch::default(); total]
        } else {
            Vec::new()
        },
        leaf_ends: Vec::new(),
        level_blks: [Vec::new(), Vec::new(), Vec::new()],
        prev_epoch: None,
        same: true,
        pages_read: 0,
    };
    ctx.visit(mark.head, lv - 1, mark.count)?;
    if ctx.read_count != total || ctx.visited_pages != expected_pages {
        return Err(SiftError::CorruptIndex {
            msg: "Format 2.5 EpochTree totals disagree with its root.".to_owned(),
            detail: String::new(),
        });
    }
    let mut blocks = Vec::new();
    if collect {
        for blks in ctx.level_blks.iter().take(lv) {
            blocks.extend_from_slice(blks);
        }
    }
    Ok(EpochTreeReadOut {
        epochs: ctx.epochs,
        blocks,
        leaf_ends: ctx.leaf_ends,
        same: ctx.same,
        pages_read: ctx.pages_read,
    })
}

/// Writes a `PGE2` reversed epoch chain with CoW prefix reuse (`sift_derived_write_epochs`).
/// Returns `(head_blk, pages)`.
#[allow(clippy::too_many_arguments)]
pub fn write_epoch_chain_io<H: DerivedPageHost>(
    host: &mut H,
    epochs: &[SiftDerivedEpoch],
    old_epochs: Option<&[SiftDerivedEpoch]>,
    old_blocks: Option<&[u32]>,
    can_reuse_old: bool,
    generation: u64,
    below: u32,
) -> Result<(u32, Vec<u32>), SiftError> {
    host.note_write_epochs();
    let count = if epochs.is_empty() {
        0
    } else {
        epochs.len().div_ceil(EPOCH_CAP)
    };
    if count == 0 {
        return Ok((INVALID_BLOCK_NUMBER, Vec::new()));
    }
    let mut pages = vec![INVALID_BLOCK_NUMBER; count];
    let mut reuse = 0usize;
    if can_reuse_old && let (Some(oe), Some(ob)) = (old_epochs, old_blocks) {
        let old_count = oe.len().div_ceil(EPOCH_CAP);
        reuse = count_reusable_epoch_pages(epochs, oe, ob, EPOCH_CAP, below);
        let base = ob.len().saturating_sub(old_count);
        pages[..reuse].copy_from_slice(&ob[base..base + reuse]);
    }
    if reuse < count {
        let rewrite = count - reuse;
        let mut blks = Vec::with_capacity(rewrite);
        for slot in &mut pages[reuse..count] {
            let b = host.alloc_meta()?;
            *slot = b;
            blks.push(b);
        }
        let mut imgs = Vec::with_capacity(rewrite);
        let prev_head = if reuse > 0 {
            pages[reuse - 1]
        } else {
            INVALID_BLOCK_NUMBER
        };
        for p in 0..rewrite {
            let page_idx = reuse + p;
            let start = page_idx * EPOCH_CAP;
            let n = EPOCH_CAP.min(epochs.len() - start);
            let next = if p > 0 { blks[p - 1] } else { prev_head };
            let mut payload = Vec::with_capacity(16 + n * EPOCH_BYTES);
            payload.extend_from_slice(&EPOCH_REV_MAGIC.to_le_bytes());
            payload.extend_from_slice(&(n as u32).to_le_bytes());
            payload.extend_from_slice(&0u32.to_le_bytes());
            payload.extend_from_slice(&next.to_le_bytes());
            encode_epoch_slice(&epochs[start..start + n], &mut payload);
            imgs.push(seal_derived_page(generation, &payload)?);
        }
        host.write_pages(&blks, &imgs)?;
    }
    Ok((pages[count - 1], pages))
}

/// Optional prior EpochTree state passed into [`write_epoch_tree_io`] for CoW reuse.
#[derive(Copy, Clone, Debug)]
pub struct OldEpochTree<'a> {
    pub epochs: &'a [SiftDerivedEpoch],
    pub leaf_ends: &'a [i32],
    pub blocks: &'a [u32],
    pub levels: usize,
}

/// Result of writing a Format 2.5 `PGE3` EpochTree (`sift_derived_write_epoch_tree`).
#[derive(Clone, Debug)]
pub struct EpochTreeWriteOut {
    pub root_blk: u32,
    pub pages: Vec<u32>,
    pub levels: u16,
    pub npages: u32,
}

/// Writes a CoW Format 2.5 `PGE3` EpochTree via `host` (`sift_derived_write_epoch_tree`).
#[allow(clippy::too_many_arguments)]
pub fn write_epoch_tree_io<H: DerivedPageHost, C: Lz4Codec>(
    host: &mut H,
    lz4: &C,
    epochs: &[SiftDerivedEpoch],
    old: Option<OldEpochTree<'_>>,
    generation: u64,
    below: u32,
    allow_lz4: bool,
) -> Result<EpochTreeWriteOut, SiftError> {
    if epochs.is_empty() {
        return Ok(EpochTreeWriteOut {
            root_blk: INVALID_BLOCK_NUMBER,
            pages: Vec::new(),
            levels: 0,
            npages: 0,
        });
    }
    let old_shape = if let Some(o) = old {
        let (oc, oo, ol, _on) = compute_tree_shape_levels(
            EPOCH_TREE_BRANCH_CAP as i32,
            EPOCH_TREE_LEVELS,
            o.leaf_ends.len() as i32,
        )?;
        Some((o, oc, oo, ol as usize))
    } else {
        None
    };

    let mut epochs_raw = Vec::with_capacity(epochs.len() * EPOCH_BYTES);
    encode_epoch_slice(epochs, &mut epochs_raw);
    let old_ends_usize: Vec<usize> = old
        .map(|o| o.leaf_ends.iter().map(|&e| e as usize).collect())
        .unwrap_or_default();
    let old_ep_opt = old.map(|o| o.epochs);
    let old_levels_i = old_shape.as_ref().map_or(0i32, |s| s.3 as i32);
    let (end_usize, prior) = plan_epoch_tree_layout(
        lz4,
        epochs,
        &epochs_raw,
        old_ep_opt,
        &old_ends_usize,
        old_levels_i,
        allow_lz4,
    );
    let end: Vec<i32> = end_usize.iter().map(|&e| e as i32).collect();
    let leaves = end.len();
    let (count, offset, levels_i, npages_i) = compute_tree_shape_levels(
        EPOCH_TREE_BRANCH_CAP as i32,
        EPOCH_TREE_LEVELS,
        leaves as i32,
    )?;
    let levels = levels_i as usize;
    let npages = npages_i as usize;
    let mut pages = vec![INVALID_BLOCK_NUMBER; npages];
    let mut seps = vec![EpochBranch::default(); npages];

    let leaf_start =
        |ends: &[i32], at: usize| -> usize { if at == 0 { 0 } else { ends[at - 1] as usize } };
    let leaf_count = |ends: &[i32], at: usize| -> usize {
        ends[at] as usize - if at == 0 { 0 } else { ends[at - 1] as usize }
    };

    for level in 0..levels {
        let mut pending_blks = Vec::with_capacity(64);
        let mut pending_imgs = Vec::with_capacity(64);
        let lvl_cnt = count[level] as usize;
        let lvl_off = offset[level] as usize;

        for at in 0..lvl_cnt {
            if level == 0 {
                let start = leaf_start(&end, at);
                let n = leaf_count(&end, at);
                let was = prior[at];
                if let Some((o, ref oc, ref oo, _)) = old_shape
                    && was >= 0
                    && (was as usize) < oc[0] as usize
                    && n == leaf_count(o.leaf_ends, was as usize)
                {
                    let ob = o.blocks[oo[0] as usize + was as usize];
                    let ostart = leaf_start(o.leaf_ends, was as usize);
                    if (below == INVALID_BLOCK_NUMBER || ob < below)
                        && epochs[start..start + n] == o.epochs[ostart..ostart + n]
                    {
                        pages[lvl_off + at] = ob;
                        seps[lvl_off + at] = EpochBranch {
                            max_src_gen: epochs[start + n - 1].src_gen,
                            child_blk: ob,
                            subtree_count: n as u32,
                        };
                        continue;
                    }
                }
                let blk = host.alloc_meta()?;
                pages[lvl_off + at] = blk;
                seps[lvl_off + at] = EpochBranch {
                    max_src_gen: epochs[start + n - 1].src_gen,
                    child_blk: blk,
                    subtree_count: n as u32,
                };
                let mut leaf_buf = vec![0u8; EPOCH_TREE_PAYLOAD];
                let (written, flags) = encode_epoch_leaf_payload(
                    lz4,
                    &epochs_raw[start * EPOCH_BYTES..(start + n) * EPOCH_BYTES],
                    n,
                    allow_lz4,
                    &mut leaf_buf,
                )?;
                let mut payload = Vec::with_capacity(EPOCH_TREE_HDR + written);
                payload.extend_from_slice(&EPOCH_TREE_MAGIC.to_le_bytes());
                payload.extend_from_slice(&0u16.to_le_bytes());
                payload.extend_from_slice(&(n as u16).to_le_bytes());
                payload.extend_from_slice(&0u32.to_le_bytes());
                payload.extend_from_slice(&flags.to_le_bytes());
                payload.extend_from_slice(&0u16.to_le_bytes());
                payload.extend_from_slice(&leaf_buf[..written]);
                debug_assert!(payload.len() <= EPOCH_TREE_HDR + EPOCH_TREE_PAYLOAD);
                pending_blks.push(blk);
                pending_imgs.push(seal_derived_page(generation, &payload)?);
            } else {
                let child_base = offset[level - 1] as usize + at * EPOCH_TREE_BRANCH_CAP;
                let n = EPOCH_TREE_BRANCH_CAP
                    .min(count[level - 1] as usize - at * EPOCH_TREE_BRANCH_CAP);
                let total: u32 = seps[child_base..child_base + n]
                    .iter()
                    .map(|c| c.subtree_count)
                    .sum();
                let max_sg = seps[child_base + n - 1].max_src_gen;
                if let Some((o, ref oc, ref oo, ol)) = old_shape
                    && level < ol
                    && at < oc[level] as usize
                {
                    let old_n = EPOCH_TREE_BRANCH_CAP
                        .min(oc[level - 1] as usize - at * EPOCH_TREE_BRANCH_CAP);
                    if n == old_n {
                        let ob = o.blocks[oo[level] as usize + at];
                        let old_cb = oo[level - 1] as usize + at * EPOCH_TREE_BRANCH_CAP;
                        if (below == INVALID_BLOCK_NUMBER || ob < below)
                            && pages[child_base..child_base + n] == o.blocks[old_cb..old_cb + n]
                        {
                            pages[lvl_off + at] = ob;
                            seps[lvl_off + at] = EpochBranch {
                                max_src_gen: max_sg,
                                child_blk: ob,
                                subtree_count: total,
                            };
                            continue;
                        }
                    }
                }
                let blk = host.alloc_meta()?;
                pages[lvl_off + at] = blk;
                seps[lvl_off + at] = EpochBranch {
                    max_src_gen: max_sg,
                    child_blk: blk,
                    subtree_count: total,
                };
                let mut payload = Vec::with_capacity(EPOCH_TREE_HDR + n * EPOCH_BRANCH_BYTES);
                payload.extend_from_slice(&EPOCH_TREE_MAGIC.to_le_bytes());
                payload.extend_from_slice(&(level as u16).to_le_bytes());
                payload.extend_from_slice(&(n as u16).to_le_bytes());
                payload.extend_from_slice(&0u32.to_le_bytes());
                payload.extend_from_slice(&0u16.to_le_bytes());
                payload.extend_from_slice(&0u16.to_le_bytes());
                for ch in &seps[child_base..child_base + n] {
                    ch.encode_into(&mut payload);
                }
                pending_blks.push(blk);
                pending_imgs.push(seal_derived_page(generation, &payload)?);
            }
            if pending_blks.len() == 64 {
                flush_batch(host, &mut pending_blks, &mut pending_imgs)?;
            }
        }
        flush_batch(host, &mut pending_blks, &mut pending_imgs)?;
    }

    Ok(EpochTreeWriteOut {
        root_blk: pages[npages - 1],
        pages,
        levels: levels as u16,
        npages: npages as u32,
    })
}
