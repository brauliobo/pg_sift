//! Packed inline part ownership CoW radix tree (`PackOwners`, `SIFT_PT_PACK_OWNERS = 51`,
//! magic `"POWN"`, height 4, 32 packed-block leaves × 16 slots / 256 interior fanout).
//!
//! Mirrors `src/core/f2/manifest/owners.{h,c}`.

use core::mem::{offset_of, size_of};
use std::collections::{BTreeMap, HashSet};

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, FsmHorizons};
use sift_f2_wire::page::{BLCKSZ, PageReader, PageWriter, SIFT_PAGE_CRC_OFF, SiftPageType};
use sift_host::{BlockNo, BlockOwnerKind, Host, RelHandle, SiftError, check_interrupts};

use crate::io::{ChainWriter, read_checked_page};
use crate::le;
use crate::wire::{SIFT_OWNER_HEIGHT, SIFT_OWNER_LAYOUT, SIFT_PACKED_MAX_SLOTS, SiftOwnerRoot};

/// `"POWN"` page magic on `SIFT_PT_PACK_OWNERS` nodes.
pub const OWNER_MAGIC: u32 = 0x504F_574E;
/// Number of consecutive packed blocks covered by one leaf node (`2^5`).
pub const OWNER_LEAVES: usize = 32;
/// Interior radix fanout (`2^8`).
pub const OWNER_FANOUT: usize = 256;
/// Top-level root (level 4) child count (`2^3 = 8` covers full `u32` block space: 3+8+8+8+5 = 32 bits).
pub const OWNER_ROOT_FANOUT: usize = 8;
/// Header size of `OwnerNode` before `child[]` / `slots[][]`.
pub const OWNER_NODE_HDR_SIZE: usize = 16;
/// Size of one `OwnerRef` (16 bytes).
pub const OWNER_REF_SIZE: usize = 16;
/// Full `OwnerNode` size (`16 + 256 * 16 == 16 + 32 * 16 * 8 == 4112` bytes).
pub const OWNER_NODE_SIZE: usize = OWNER_NODE_HDR_SIZE + OWNER_FANOUT * OWNER_REF_SIZE;
/// Root (level 4) node size (`16 + 8 * 16 == 144` bytes).
pub const OWNER_ROOT_NODE_SIZE: usize = OWNER_NODE_HDR_SIZE + OWNER_ROOT_FANOUT * OWNER_REF_SIZE;

/// 16-byte child reference in an interior `OwnerNode`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct OwnerRef {
    pub blk: u32,
    pub reserved: u32,
    pub generation: u64,
}

impl Default for OwnerRef {
    fn default() -> Self {
        Self::empty()
    }
}

impl OwnerRef {
    #[inline]
    pub const fn empty() -> Self {
        Self {
            blk: BlockNo::INVALID.as_u32(),
            reserved: 0,
            generation: 0,
        }
    }

    #[inline]
    pub const fn is_present(&self) -> bool {
        self.blk != 0 && self.blk != BlockNo::INVALID.as_u32()
    }
}

le::impl_wire_codec!(OwnerRef, OWNER_REF_SIZE, {
    blk,
    reserved,
    generation,
});

const _: () = assert!(size_of::<OwnerRef>() == OWNER_REF_SIZE);
const _: () = assert!(offset_of!(OwnerRef, generation) == 8);
const _: () = assert!(OWNER_NODE_SIZE == 4112);
const _: () = assert!(OWNER_NODE_HDR_SIZE == 16);
const _: () = assert!(SIFT_PAGE_CRC_OFF == 8);

/// Decoded `POWN` node (leaf at level 0 or interior at levels `1..=4`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OwnerNode {
    Leaf {
        prefix: u32,
        slots: Box<[[u64; SIFT_PACKED_MAX_SLOTS]; OWNER_LEAVES]>,
    },
    Interior {
        level: u8,
        prefix: u32,
        children: Vec<OwnerRef>,
    },
}

/// Ownership edit for a single packed slot (`OwnerEdit`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct OwnerEdit {
    pub blk: BlockNo,
    pub slot: u16,
    pub add: bool,
    pub generation: u64,
}

/// Result of a CoW `PackOwners` update.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OwnerUpdateResult {
    pub new_root: SiftOwnerRoot,
    pub new_blocks: Vec<BlockNo>,
    pub retired_blocks: Vec<BlockNo>,
}

/// Computes the canonical block prefix covered by a node at `level` (`prefix_of`).
#[inline]
pub const fn owner_prefix_of(blk: u32, level: u8) -> u32 {
    if level >= SIFT_OWNER_HEIGHT {
        0
    } else {
        let shift = 5 + 8 * (level as u32);
        blk & (u32::MAX << shift)
    }
}

/// Computes the child slot index for `blk` inside a node at `level` (`0..=4`).
#[inline]
pub const fn owner_child_index(blk: u32, level: u8) -> usize {
    if level == 0 {
        (blk & 0x1F) as usize
    } else {
        let shift = 5 + 8 * ((level - 1) as u32);
        if level >= SIFT_OWNER_HEIGHT {
            ((blk >> shift) & 0x07) as usize
        } else {
            ((blk >> shift) & 0xFF) as usize
        }
    }
}

/// Expected payload size in bytes for a node at `level`.
#[inline]
pub const fn owner_node_size(level: u8) -> usize {
    if level >= SIFT_OWNER_HEIGHT {
        OWNER_ROOT_NODE_SIZE
    } else {
        OWNER_NODE_SIZE
    }
}

/// Encodes and seals an [`OwnerNode`] into an 8 KiB `SIFT_PT_PACK_OWNERS` page image.
pub fn format_owner_node(
    img: &mut [u8; BLCKSZ],
    generation: u64,
    node: &OwnerNode,
) -> Result<(), SiftError> {
    let (level, prefix, used) = match node {
        OwnerNode::Leaf { prefix, .. } => (0u8, *prefix, OWNER_NODE_SIZE),
        OwnerNode::Interior { level, prefix, .. } => (*level, *prefix, owner_node_size(*level)),
    };
    let mut pw = PageWriter::init(img, SiftPageType::PackOwners, generation, 0);
    pw.set_used(used)?;
    {
        let area = pw.payload_area_mut();
        le::put_u32_at(area, 0, OWNER_MAGIC);
        le::put_u16_at(area, 4, SIFT_OWNER_LAYOUT);
        area[6] = level;
        area[7] = 0;
        le::put_u32_at(area, 8, 0); // CRC filled by seal()
        le::put_u32_at(area, 12, prefix);
        match node {
            OwnerNode::Leaf { slots, .. } => {
                let mut off = OWNER_NODE_HDR_SIZE;
                for blk_slots in slots.iter() {
                    for &slot_gen in blk_slots {
                        le::put_u64_at(area, off, slot_gen);
                        off += 8;
                    }
                }
            }
            OwnerNode::Interior { children, .. } => {
                let expect = if level >= SIFT_OWNER_HEIGHT {
                    OWNER_ROOT_FANOUT
                } else {
                    OWNER_FANOUT
                };
                if children.len() != expect {
                    return Err(SiftError::InvalidParam {
                        msg: format!(
                            "OwnerNode level {level} expects {expect} children, got {}",
                            children.len()
                        ),
                    });
                }
                for (i, c) in children.iter().enumerate() {
                    let off = OWNER_NODE_HDR_SIZE + i * OWNER_REF_SIZE;
                    c.encode(&mut area[off..off + OWNER_REF_SIZE])?;
                }
            }
        }
    }
    pw.seal()?;
    Ok(())
}

/// Reads and validates one `SIFT_PT_PACK_OWNERS` page (`read_owner_node`).
/// Accepts both full-width and trailing-zero-trimmed node pages written by C.
pub fn read_owner_node<H: Host>(
    host: &H,
    rel: RelHandle,
    blk: BlockNo,
    expected_gen: u64,
    expected_level: u8,
    expected_prefix: u32,
) -> Result<OwnerNode, SiftError> {
    let max_size = owner_node_size(expected_level);
    let entry_step = if expected_level == 0 {
        SIFT_PACKED_MAX_SLOTS * 8
    } else {
        OWNER_REF_SIZE
    };
    let page = read_checked_page(
        host,
        rel,
        blk,
        SiftPageType::PackOwners,
        OWNER_MAGIC,
        expected_gen,
        0,
    )?;
    let reader = PageReader::open(&page)?;
    let payload = reader.payload();
    if payload.len() <= OWNER_NODE_HDR_SIZE
        || payload.len() > max_size
        || !(payload.len() - OWNER_NODE_HDR_SIZE).is_multiple_of(entry_step)
    {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {}: owner node size {} invalid for level {expected_level} (max {max_size}).",
                blk.as_u32(),
                payload.len()
            ),
            detail: String::new(),
        });
    }
    let layout = le::u16_at(payload, 4);
    let level = payload[6];
    let reserved = payload[7];
    let prefix = le::u32_at(payload, 12);
    if layout != SIFT_OWNER_LAYOUT
        || level != expected_level
        || reserved != 0
        || prefix != expected_prefix
    {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {}: owner node header invalid (layout={layout} level={level} prefix={prefix}).",
                blk.as_u32()
            ),
            detail: String::new(),
        });
    }

    if expected_level == 0 {
        let mut slots = Box::new([[0u64; SIFT_PACKED_MAX_SLOTS]; OWNER_LEAVES]);
        let present = (payload.len() - OWNER_NODE_HDR_SIZE) / entry_step;
        let mut off = OWNER_NODE_HDR_SIZE;
        for blk_slots in slots.iter_mut().take(present) {
            for slot_gen in blk_slots.iter_mut() {
                *slot_gen = le::u64_at(payload, off);
                off += 8;
            }
        }
        Ok(OwnerNode::Leaf { prefix, slots })
    } else {
        let fanout = if expected_level >= SIFT_OWNER_HEIGHT {
            OWNER_ROOT_FANOUT
        } else {
            OWNER_FANOUT
        };
        let present = (payload.len() - OWNER_NODE_HDR_SIZE) / OWNER_REF_SIZE;
        let mut children = Vec::with_capacity(fanout);
        for i in 0..fanout {
            let r = if i < present {
                let off = OWNER_NODE_HDR_SIZE + i * OWNER_REF_SIZE;
                OwnerRef::decode(&payload[off..off + OWNER_REF_SIZE])?
            } else {
                OwnerRef::empty()
            };
            if r.reserved != 0
                || (r.is_present() && r.generation == 0)
                || (!r.is_present() && r.generation != 0)
            {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Block {}: owner node child {i} reference is invalid.",
                        blk.as_u32()
                    ),
                    detail: String::new(),
                });
            }
            children.push(r);
        }
        Ok(OwnerNode::Interior {
            level,
            prefix,
            children,
        })
    }
}

/// Map of packed block number to its 16 slot part generations.
pub type PackedSlotMap = BTreeMap<BlockNo, [u64; SIFT_PACKED_MAX_SLOTS]>;

/// Walks every live packed block leaf in ascending block order, collecting all
/// tree page blocks and every non-zero packed-block slot map.
pub fn walk_owner_tree<H: Host>(
    host: &H,
    rel: RelHandle,
    root: &SiftOwnerRoot,
) -> Result<(Vec<BlockNo>, PackedSlotMap), SiftError> {
    let root_blk = BlockNo::new(root.blk);
    if root.blk == 0 || !root_blk.is_valid() {
        return Ok((Vec::new(), BTreeMap::new()));
    }
    let mut visited = HashSet::new();
    let mut tree_blocks = Vec::new();
    let mut live_slots = BTreeMap::new();
    walk_owner_rec(
        host,
        rel,
        root_blk,
        root.generation,
        root.height,
        0,
        &mut visited,
        &mut tree_blocks,
        &mut live_slots,
    )?;
    Ok((tree_blocks, live_slots))
}

#[allow(clippy::too_many_arguments)]
fn walk_owner_rec<H: Host>(
    host: &H,
    rel: RelHandle,
    blk: BlockNo,
    generation: u64,
    level: u8,
    prefix: u32,
    visited: &mut HashSet<BlockNo>,
    tree_blocks: &mut Vec<BlockNo>,
    live_slots: &mut BTreeMap<BlockNo, [u64; SIFT_PACKED_MAX_SLOTS]>,
) -> Result<(), SiftError> {
    check_interrupts(host)?;
    if !visited.insert(blk) {
        return Err(SiftError::CorruptIndex {
            msg: format!("Cycle detected in PackOwners at block {}.", blk.as_u32()),
            detail: String::new(),
        });
    }
    tree_blocks.push(blk);
    let node = read_owner_node(host, rel, blk, generation, level, prefix)?;
    match node {
        OwnerNode::Leaf { slots, .. } => {
            for (i, s) in slots.iter().enumerate() {
                if s.iter().any(|&g| g != 0) {
                    live_slots.insert(BlockNo::new(prefix + i as u32), *s);
                }
            }
        }
        OwnerNode::Interior { children, .. } => {
            let child_level = level - 1;
            let stride = 1u32 << (5 + 8 * u32::from(child_level));
            for (i, c) in children.iter().enumerate() {
                if c.is_present() {
                    let child_prefix = prefix + (i as u32) * stride;
                    walk_owner_rec(
                        host,
                        rel,
                        BlockNo::new(c.blk),
                        c.generation,
                        child_level,
                        child_prefix,
                        visited,
                        tree_blocks,
                        live_slots,
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// Applies a batch of [`OwnerEdit`]s CoW to the 4-level `PackOwners` radix tree,
/// pruning empty subtrees and sharing untouched branches.
#[allow(clippy::too_many_arguments)]
pub fn apply_owner_edits<H: Host, L: BlockLifecycleHooks>(
    host: &H,
    rel: RelHandle,
    fsm: &FsmEngine<'_, H, L>,
    lifecycle: &L,
    horizons: &FsmHorizons,
    old_root: &SiftOwnerRoot,
    edits: &[OwnerEdit],
    new_gen: u64,
) -> Result<OwnerUpdateResult, SiftError> {
    if edits.is_empty() {
        return Ok(OwnerUpdateResult {
            new_root: *old_root,
            new_blocks: Vec::new(),
            retired_blocks: Vec::new(),
        });
    }

    // Group edits by target block and apply them cleanly on top of current live map.
    let (old_blocks, mut live_slots) = walk_owner_tree(host, rel, old_root)?;
    for e in edits {
        let slot_idx = usize::from(e.slot);
        if slot_idx >= SIFT_PACKED_MAX_SLOTS {
            return Err(SiftError::InvalidParam {
                msg: format!("packed slot {} out of bounds", e.slot),
            });
        }
        if e.add {
            let entry = live_slots
                .entry(e.blk)
                .or_insert([0u64; SIFT_PACKED_MAX_SLOTS]);
            if entry[slot_idx] != 0 && entry[slot_idx] != e.generation {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Packed block {} slot {} already owned by gen {}.",
                        e.blk.as_u32(),
                        e.slot,
                        entry[slot_idx]
                    ),
                    detail: String::new(),
                });
            }
            entry[slot_idx] = e.generation;
        } else if let Some(entry) = live_slots.get_mut(&e.blk) {
            if entry[slot_idx] != e.generation {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Packed block {} slot {} owned by {}, expected {}.",
                        e.blk.as_u32(),
                        e.slot,
                        entry[slot_idx],
                        e.generation
                    ),
                    detail: String::new(),
                });
            }
            entry[slot_idx] = 0;
            if entry.iter().all(|&g| g == 0) {
                live_slots.remove(&e.blk);
            }
        } else {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Cannot remove packed ownership for absent block {} slot {}.",
                    e.blk.as_u32(),
                    e.slot
                ),
                detail: String::new(),
            });
        }
    }

    if live_slots.is_empty() {
        return Ok(OwnerUpdateResult {
            new_root: SiftOwnerRoot::empty(),
            new_blocks: Vec::new(),
            retired_blocks: old_blocks,
        });
    }

    // Build minimal CoW 4-level radix tree for non-empty prefixes.
    let writer = ChainWriter::new(host, rel);
    let mut new_blocks = Vec::new();

    // Level 0 leaves grouped by 32-block prefix.
    let mut leaves_by_prefix: BTreeMap<u32, Box<[[u64; SIFT_PACKED_MAX_SLOTS]; OWNER_LEAVES]>> =
        BTreeMap::new();
    for (blk, slots) in live_slots {
        let pfx = owner_prefix_of(blk.as_u32(), 0);
        let idx = owner_child_index(blk.as_u32(), 0);
        let leaf = leaves_by_prefix
            .entry(pfx)
            .or_insert_with(|| Box::new([[0u64; SIFT_PACKED_MAX_SLOTS]; OWNER_LEAVES]));
        leaf[idx] = slots;
    }

    let mut cur_refs = write_owner_nodes(
        &writer,
        fsm,
        lifecycle,
        horizons,
        new_gen,
        leaves_by_prefix
            .into_iter()
            .map(|(prefix, slots)| (prefix, OwnerNode::Leaf { prefix, slots })),
        &mut new_blocks,
    )?;

    // Interior levels 1..=SIFT_OWNER_HEIGHT (4).
    for level in 1..=SIFT_OWNER_HEIGHT {
        let fanout = if level >= SIFT_OWNER_HEIGHT {
            OWNER_ROOT_FANOUT
        } else {
            OWNER_FANOUT
        };
        let mut nodes_by_prefix: BTreeMap<u32, Vec<OwnerRef>> = BTreeMap::new();
        for (child_pfx, cref) in cur_refs {
            let parent_pfx = owner_prefix_of(child_pfx, level);
            let idx = owner_child_index(child_pfx, level);
            let children = nodes_by_prefix
                .entry(parent_pfx)
                .or_insert_with(|| vec![OwnerRef::empty(); fanout]);
            children[idx] = cref;
        }
        cur_refs = write_owner_nodes(
            &writer,
            fsm,
            lifecycle,
            horizons,
            new_gen,
            nodes_by_prefix.into_iter().map(|(prefix, children)| {
                (
                    prefix,
                    OwnerNode::Interior {
                        level,
                        prefix,
                        children,
                    },
                )
            }),
            &mut new_blocks,
        )?;
    }

    let root_ref = cur_refs
        .get(&0)
        .copied()
        .ok_or_else(|| SiftError::Invariant {
            msg: "PackOwners root node missing after tree build".to_owned(),
        })?;
    Ok(OwnerUpdateResult {
        new_root: SiftOwnerRoot {
            blk: root_ref.blk,
            layout: SIFT_OWNER_LAYOUT,
            height: SIFT_OWNER_HEIGHT,
            reserved: 0,
            generation: new_gen,
        },
        new_blocks,
        retired_blocks: old_blocks,
    })
}

#[allow(clippy::too_many_arguments)]
fn write_owner_nodes<H, L, I>(
    writer: &ChainWriter<'_, H>,
    fsm: &FsmEngine<'_, H, L>,
    lifecycle: &L,
    horizons: &FsmHorizons,
    new_gen: u64,
    nodes: I,
    new_blocks: &mut Vec<BlockNo>,
) -> Result<BTreeMap<u32, OwnerRef>, SiftError>
where
    H: Host,
    L: BlockLifecycleHooks,
    I: IntoIterator<Item = (u32, OwnerNode)>,
{
    let mut refs = BTreeMap::new();
    let mut pairs = Vec::new();
    for (pfx, node) in nodes {
        let ext = fsm.alloc_meta_page(horizons)?;
        let blk = ext.start();
        let mut img = [0u8; BLCKSZ];
        format_owner_node(&mut img, new_gen, &node)?;
        refs.insert(
            pfx,
            OwnerRef {
                blk: blk.as_u32(),
                reserved: 0,
                generation: new_gen,
            },
        );
        pairs.push((ext, img));
    }
    new_blocks.extend(writer.write_and_promote_pages(
        lifecycle,
        pairs,
        BlockOwnerKind::Manifest,
        new_gen,
    )?);
    Ok(refs)
}

/// Entry byte stride inside an `OwnerNode` (`owners.c:entry_size`).
#[inline]
pub const fn owner_entry_size(level: u8) -> usize {
    if level > 0 {
        OWNER_REF_SIZE
    } else {
        SIFT_PACKED_MAX_SLOTS * 8
    }
}

/// Validates an already-checksummed `SIFT_PT_PACK_OWNERS` page buffer and returns
/// its used byte length (`owners.c:read_node`).
pub fn validate_owner_node_buf(
    page: &[u8; BLCKSZ],
    blk: BlockNo,
    generation: u64,
    reserved: u32,
    level: u8,
    prefix: u32,
) -> Result<usize, SiftError> {
    let reader = PageReader::open(page)?;
    let payload = reader.payload();
    let used = payload.len();
    let max_size = owner_node_size(level);
    let step = owner_entry_size(level);
    if generation == 0
        || reserved != 0
        || used <= OWNER_NODE_HDR_SIZE
        || used > max_size
        || !(used - OWNER_NODE_HDR_SIZE).is_multiple_of(step)
    {
        return Err(SiftError::CorruptIndex {
            msg: format!("Invalid packed owner reference at block {}.", blk.as_u32()),
            detail: String::new(),
        });
    }
    let layout = le::u16_at(payload, 4);
    let node_level = payload[6];
    let node_reserved = payload[7];
    let node_prefix = le::u32_at(payload, 12);
    if layout != SIFT_OWNER_LAYOUT
        || node_reserved != 0
        || node_level != level
        || node_prefix != prefix
    {
        return Err(SiftError::CorruptIndex {
            msg: format!("Invalid packed owner node at block {}.", blk.as_u32()),
            detail: String::new(),
        });
    }
    Ok(used)
}

/// Trims trailing zero entries from a serialized `OwnerNode` buffer (`owners.c:rewrite_node`).
/// Returns the trimmed byte length (equal to `OWNER_NODE_HDR_SIZE` if all entries are empty).
pub fn trimmed_owner_node_used(node_bytes: &[u8], level: u8) -> usize {
    let step = owner_entry_size(level);
    let mut used = owner_node_size(level).min(node_bytes.len());
    while used >= OWNER_NODE_HDR_SIZE + step
        && node_bytes[used - step..used].iter().all(|&b| b == 0)
    {
        used -= step;
    }
    used
}
