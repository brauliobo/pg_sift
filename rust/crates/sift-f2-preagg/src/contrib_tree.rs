#![forbid(unsafe_code)]

//! Contribution tree: hashing of child sets, section codec, child diff planning and fence-preserving level bucketing.

use crate::freshness::{SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_SRC_PATCHED};
use crate::merge_plan::{SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_UNSETTLED_DV};
use crate::wire::{SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS};

pub const SIFT_CONTRIB_FANOUT: usize = 16;
pub(crate) const SIFT_CONTRIB_META_MAGIC: u32 = 0x5043_5431; // "PCT1"
pub(crate) const SIFT_CONTRIB_META_VER: u16 = 1;
pub const SIFT_PSTREAM_MERGE_ONLY: u32 = 1 << 2;

const SIFT_DERIVED_RETAINED: u32 = 1 << 10;

pub(crate) use sift_abi::hash::splitmix64_mix as mix_u64;

/// Deterministic hash of the identities of a child set.
pub fn contrib_children_hash(children: &[ContribChild]) -> u64 {
    let mut h = 0x9e37_79b9_7f4a_7c15u64 ^ (children.len() as u64);
    for ch in children {
        h = mix_u64(h ^ mix_u64(ch.logical_id));
        h = mix_u64(h ^ mix_u64(ch.derived_gen));
    }
    h
}

/// Returns true iff a derived record is eligible for global/contrib-tree merging.
#[inline]
pub const fn record_mergeable(derived_gen: u64, flags: u32) -> bool {
    const BAD: u32 = SIFT_DERIVED_HAS_WHERE_EXC
        | SIFT_DERIVED_BASE_DICT_REF
        | SIFT_DERIVED_SRC_PATCHED
        | SIFT_DERIVED_UNSETTLED_DV
        | SIFT_DERIVED_RETAINED
        | SIFT_DERIVED_BATCH_CD;
    derived_gen != 0 && (flags & BAD) == 0
}

/// Key bound mirroring `SiftPreaggKeyBound` (136 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ContribKeyBound {
    pub dim_null_mask: u32,
    pub ndims: u32,
    pub keys: [i64; SIFT_PREAGG_MAX_DIMS],
}

/// Writes fixed-size little-endian fields one after another.
struct Fields<'a>(&'a mut [u8]);

impl Fields<'_> {
    fn put<const N: usize>(&mut self, bytes: [u8; N]) {
        let (head, rest) = core::mem::take(&mut self.0).split_at_mut(N);
        head.copy_from_slice(&bytes);
        self.0 = rest;
    }
    fn u32(&mut self, v: u32) {
        self.put(v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.put(v.to_le_bytes());
    }
    fn key(&mut self, key: &ContribKeyBound) {
        self.u32(key.dim_null_mask);
        self.u32(key.ndims);
        for k in key.keys {
            self.put(k.to_le_bytes());
        }
    }
    fn child(&mut self, ch: &ContribChild) {
        for v in [ch.logical_id, ch.derived_gen, ch.src_gen_lo, ch.src_gen_hi] {
            self.u64(v);
        }
        for v in [ch.block_ref, ch.stream_caps] {
            self.u32(v);
        }
        self.key(&ch.key_lo);
        self.key(&ch.key_hi);
    }
}

impl ContribKeyBound {
    pub fn decode(raw: &[u8]) -> Option<Self> {
        if raw.len() < 136 {
            return None;
        }
        let dim_null_mask = u32::from_le_bytes(raw[0..4].try_into().ok()?);
        let ndims = u32::from_le_bytes(raw[4..8].try_into().ok()?);
        let mut keys = [0i64; SIFT_PREAGG_MAX_DIMS];
        for (i, slot) in keys.iter_mut().enumerate() {
            let off = 8 + i * 8;
            *slot = i64::from_le_bytes(raw[off..off + 8].try_into().ok()?);
        }
        Some(Self { dim_null_mask, ndims, keys })
    }
}

/// One child descriptor mirroring `SiftPreaggContribChild` (312 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ContribChild {
    pub logical_id: u64,
    pub derived_gen: u64,
    pub src_gen_lo: u64,
    pub src_gen_hi: u64,
    pub block_ref: u32,
    pub stream_caps: u32,
    pub key_lo: ContribKeyBound,
    pub key_hi: ContribKeyBound,
}

pub(crate) const CONTRIB_CHILD_WIRE_LEN: usize = 312;
pub(crate) const CONTRIB_HDR_WIRE_LEN: usize = 424;

impl ContribChild {
    const fn same_node(&self, other: &Self) -> bool {
        self.logical_id == other.logical_id && self.derived_gen == other.derived_gen
    }

    pub fn decode(raw: &[u8]) -> Option<Self> {
        if raw.len() < CONTRIB_CHILD_WIRE_LEN {
            return None;
        }
        Some(Self {
            logical_id: u64::from_le_bytes(raw[0..8].try_into().ok()?),
            derived_gen: u64::from_le_bytes(raw[8..16].try_into().ok()?),
            src_gen_lo: u64::from_le_bytes(raw[16..24].try_into().ok()?),
            src_gen_hi: u64::from_le_bytes(raw[24..32].try_into().ok()?),
            block_ref: u32::from_le_bytes(raw[32..36].try_into().ok()?),
            stream_caps: u32::from_le_bytes(raw[36..40].try_into().ok()?),
            key_lo: ContribKeyBound::decode(&raw[40..176])?,
            key_hi: ContribKeyBound::decode(&raw[176..312])?,
        })
    }
}

#[derive(Debug)]
pub struct SerializeContribSecArgs<'a> {
    pub level: u32,
    pub logical_id: u64,
    pub derived_gen: u64,
    pub block_ref: u32,
    pub nbytes: u32,
    pub ncubes: u32,
    pub nmeasures: u32,
    pub cube_mask: u32,
    pub stream_caps: u32,
    pub meas_caps: &'a [u32; SIFT_PREAGG_MAX_MEAS],
    pub key_lo: &'a ContribKeyBound,
    pub key_hi: &'a ContribKeyBound,
    pub children: &'a [ContribChild],
}
/// Size of a contribution section with `nchildren` children.
pub const fn contrib_sec_len(nchildren: usize) -> usize {
    CONTRIB_HDR_WIRE_LEN + nchildren * CONTRIB_CHILD_WIRE_LEN
}

/// Serializes `SEC_PREAGG_CONTRIB` into `out`, which has [`contrib_sec_len`] bytes.
pub fn serialize_contrib_sec(
    SerializeContribSecArgs {
        level,
        logical_id,
        derived_gen,
        block_ref,
        nbytes,
        ncubes,
        nmeasures,
        cube_mask,
        stream_caps,
        meas_caps,
        key_lo,
        key_hi,
        children,
    }: SerializeContribSecArgs<'_>,
    out: &mut [u8],
) {
    let nchildren = children.len() as u32;
    let mut out = Fields(out);
    out.u32(SIFT_CONTRIB_META_MAGIC);
    out.put(SIFT_CONTRIB_META_VER.to_le_bytes());
    out.put((SIFT_CONTRIB_FANOUT as u16).to_le_bytes());
    for v in [level, nchildren, ncubes, nmeasures, stream_caps] {
        out.u32(v);
    }
    for &caps in meas_caps {
        out.u32(caps);
    }
    let alignment = 0;
    out.u32(alignment);
    let src_gen_lo = children.first().map_or(0, |c| c.src_gen_lo);
    let src_gen_hi = children.last().map_or(0, |c| c.src_gen_hi);
    for v in [logical_id, derived_gen, src_gen_lo, src_gen_hi] {
        out.u64(v);
    }
    for v in [cube_mask, stream_caps, nchildren, level, block_ref, nbytes] {
        out.u32(v);
    }
    out.key(key_lo);
    out.key(key_hi);
    for ch in children {
        out.child(ch);
    }
}

/// Decodes and validates a `SEC_PREAGG_CONTRIB` payload; returns its children, padded to the fan-out, and their number.
pub fn decode_contrib_children(raw: &[u8]) -> Option<([ContribChild; SIFT_CONTRIB_FANOUT], usize)> {
    if raw.len() < CONTRIB_HDR_WIRE_LEN {
        return None;
    }
    let magic = u32::from_le_bytes(raw[0..4].try_into().ok()?);
    let version = u16::from_le_bytes(raw[4..6].try_into().ok()?);
    let nchildren = u32::from_le_bytes(raw[12..16].try_into().ok()?) as usize;
    if magic != SIFT_CONTRIB_META_MAGIC
        || version != SIFT_CONTRIB_META_VER
        || nchildren > SIFT_CONTRIB_FANOUT
        || raw.len() != contrib_sec_len(nchildren)
    {
        return None;
    }
    let mut children = [ContribChild::default(); SIFT_CONTRIB_FANOUT];
    for (slot, child) in children.iter_mut().zip(raw[CONTRIB_HDR_WIRE_LEN..].chunks_exact(CONTRIB_CHILD_WIRE_LEN)) {
        *slot = ContribChild::decode(child)?;
    }
    Some((children, nchildren))
}

/// Positions of children within one node.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ChildSet(u16);

const _: () = assert!(SIFT_CONTRIB_FANOUT == u16::BITS as usize);

impl ChildSet {
    /// Positions in `children` of the nodes that `other` lacks.
    fn missing_from(children: &[ContribChild], other: &[ContribChild]) -> Self {
        let missing = children.iter().enumerate().filter(|(_, ch)| !other.iter().any(|o| o.same_node(ch)));
        Self(missing.fold(0, |set, (i, _)| set | 1 << i))
    }
    pub const fn len(self) -> usize {
        self.0.count_ones() as usize
    }
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
    pub fn iter(self) -> impl Iterator<Item = usize> {
        (0..SIFT_CONTRIB_FANOUT).filter(move |i| self.0 >> i & 1 != 0)
    }
}

/// How to build one node from its prior version and its current children.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ContribNodeStrategy {
    /// Merge the prior node with the added children.
    AppendMerge { added: ChildSet },
    /// Subtract the retired prior children and add the added ones.
    RetractPatch { retired: ChildSet, added: ChildSet },
    /// Merge all current children.
    FullRebuild,
}

/// Compares the children of the prior node with the current ones and chooses the cheapest build.
pub fn plan_contrib_node_diff(prior: &[ContribChild], cur: &[ContribChild], stream_caps: u32) -> ContribNodeStrategy {
    if prior.is_empty() || cur.is_empty() || prior.len().max(cur.len()) > SIFT_CONTRIB_FANOUT {
        return ContribNodeStrategy::FullRebuild;
    }
    let retired = ChildSet::missing_from(prior, cur);
    let added = ChildSet::missing_from(cur, prior);
    let changed = retired.len() + added.len();
    if retired.is_empty() && !added.is_empty() && 1 + changed < cur.len() {
        ContribNodeStrategy::AppendMerge { added }
    } else if (stream_caps & SIFT_PSTREAM_MERGE_ONLY) == 0 && changed > 0 && changed < cur.len() {
        ContribNodeStrategy::RetractPatch { retired, added }
    } else {
        ContribNodeStrategy::FullRebuild
    }
}

/// The prior node that a bucket continues.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PriorNode {
    None,
    Root,
    /// Position among the prior nodes of the level.
    At(usize),
}

/// Consecutive children that form one node.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ContribBucket {
    pub start: usize,
    pub len: usize,
    pub prior: PriorNode,
}

/// Partitions the source ranges of a level into nodes that keep the upper fences of the prior nodes.
/// A level that fits in one node has a single bucket.
#[derive(Clone, Debug)]
pub struct ContribLevelBuckets<'a> {
    bounds: &'a [(u64, u64)],
    prior_hi: &'a [u64],
    has_prior_root: bool,
    start: usize,
    next_prior: usize,
}

impl<'a> ContribLevelBuckets<'a> {
    pub const fn new(bounds: &'a [(u64, u64)], prior_hi: &'a [u64], has_prior_root: bool) -> Self {
        Self { bounds, prior_hi, has_prior_root, start: 0, next_prior: 0 }
    }

    /// Length of the bucket at the start of `rest`, whose lowest source is `lo`, and the prior node it continues.
    fn next_node(&mut self, lo: u64, rest: &[(u64, u64)]) -> (usize, PriorNode) {
        self.next_prior += self.prior_hi[self.next_prior..].iter().take_while(|&&hi| hi < lo).count();
        let Some(&fence) = self.prior_hi.get(self.next_prior) else {
            return (rest.len(), PriorNode::None);
        };
        let at = self.next_prior;
        self.next_prior += 1;
        let is_last = self.next_prior == self.prior_hi.len();
        match rest.iter().take_while(|b| is_last || b.1 <= fence).count() {
            0 => (rest.len(), PriorNode::None),
            len => (len, PriorNode::At(at)),
        }
    }
}

impl Iterator for ContribLevelBuckets<'_> {
    type Item = ContribBucket;

    fn next(&mut self) -> Option<ContribBucket> {
        let (start, bounds) = (self.start, self.bounds);
        let &(lo, _) = bounds.get(start)?;
        let rest = &bounds[start..bounds.len().min(start + SIFT_CONTRIB_FANOUT)];
        let (len, prior) = if bounds.len() <= SIFT_CONTRIB_FANOUT {
            (rest.len(), if self.has_prior_root { PriorNode::Root } else { PriorNode::None })
        } else {
            self.next_node(lo, rest)
        };
        self.start += len;
        Some(ContribBucket { start, len, prior })
    }
}

/// Checks whether a prior node was built from exactly these children.
pub fn prev_node_matches_bucket(
    prev_nchildren: u32,
    prev_lo: u64,
    prev_hi: u64,
    prev_chash: u64,
    children: &[ContribChild],
) -> bool {
    prev_nchildren as usize == children.len()
        && children.first().is_some_and(|c| c.src_gen_lo == prev_lo)
        && children.last().is_some_and(|c| c.src_gen_hi == prev_hi)
        && prev_chash == contrib_children_hash(children)
}

/// Checks memory budget for rebuilding a contrib node from children of `child_nbytes` bytes.
pub fn contrib_node_within_budget(budget: u64, child_nbytes: &[u64], fixed_per_child: u64, blcksz: u64) -> bool {
    if budget == 0 {
        return true;
    }
    let limit = budget / 8;
    let largest = child_nbytes.iter().copied().max().unwrap_or(0);
    let per = fixed_per_child.saturating_add(largest.max(2 * blcksz));
    (child_nbytes.len() as u64).saturating_mul(per) <= limit
}
