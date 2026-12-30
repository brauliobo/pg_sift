#![forbid(unsafe_code)]

//! Safe CoW Contribution Tree hashing, section codec, child diff planning, and
//! fence-preserving level bucketing backing `src/col/f2/preagg/contrib_tree.c`.

use crate::freshness::{SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_SRC_PATCHED};
use crate::merge_plan::{
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_UNSETTLED_DV,
};
use crate::wire::{SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS};

pub const SIFT_CONTRIB_FANOUT: usize = 16;
pub(crate) const SIFT_CONTRIB_META_MAGIC: u32 = 0x5043_5431; // "PCT1"
pub(crate) const SIFT_CONTRIB_META_VER: u16 = 1;
pub const SIFT_PSTREAM_MERGE_ONLY: u32 = 1 << 2;

const SIFT_DERIVED_RETAINED: u32 = 1 << 10;

#[inline]
pub(crate) const fn mix_u64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Deterministic child-set hash matching `contrib_children_hash` in `contrib_tree.c`.
pub fn contrib_children_hash(pairs: &[(u64, u64)]) -> u64 {
    let mut h = 0x9e37_79b9_7f4a_7c15u64 ^ (pairs.len() as u64);
    for &(src_gen, derived_gen) in pairs {
        h = mix_u64(h ^ mix_u64(src_gen));
        h = mix_u64(h ^ mix_u64(derived_gen));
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

impl ContribKeyBound {
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.dim_null_mask.to_le_bytes());
        out.extend_from_slice(&self.ndims.to_le_bytes());
        for &k in &self.keys {
            out.extend_from_slice(&k.to_le_bytes());
        }
    }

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
        Some(Self {
            dim_null_mask,
            ndims,
            keys,
        })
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
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.logical_id.to_le_bytes());
        out.extend_from_slice(&self.derived_gen.to_le_bytes());
        out.extend_from_slice(&self.src_gen_lo.to_le_bytes());
        out.extend_from_slice(&self.src_gen_hi.to_le_bytes());
        out.extend_from_slice(&self.block_ref.to_le_bytes());
        out.extend_from_slice(&self.stream_caps.to_le_bytes());
        self.key_lo.encode_into(out);
        self.key_hi.encode_into(out);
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
pub struct SerializeContribSecArgs<'a0, 'a1, 'a2, 'a3> {
    pub level: u32,
    pub logical_id: u64,
    pub derived_gen: u64,
    pub block_ref: u32,
    pub nbytes: u32,
    pub ncubes: u32,
    pub nmeasures: u32,
    pub cube_mask: u32,
    pub stream_caps: u32,
    pub meas_caps: &'a0 [u32; SIFT_PREAGG_MAX_MEAS],
    pub key_lo: &'a1 ContribKeyBound,
    pub key_hi: &'a2 ContribKeyBound,
    pub children: &'a3 [ContribChild],
}
/// Serializes `SEC_PREAGG_CONTRIB` (`SiftPreaggContribSecHdr` + `children`).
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
    }: SerializeContribSecArgs<'_, '_, '_, '_>,
) -> Vec<u8> {
    let total = CONTRIB_HDR_WIRE_LEN + children.len() * CONTRIB_CHILD_WIRE_LEN;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&SIFT_CONTRIB_META_MAGIC.to_le_bytes());
    out.extend_from_slice(&SIFT_CONTRIB_META_VER.to_le_bytes());
    out.extend_from_slice(&(SIFT_CONTRIB_FANOUT as u16).to_le_bytes());
    out.extend_from_slice(&level.to_le_bytes());
    out.extend_from_slice(&(children.len() as u32).to_le_bytes());
    out.extend_from_slice(&ncubes.to_le_bytes());
    out.extend_from_slice(&nmeasures.to_le_bytes());
    out.extend_from_slice(&stream_caps.to_le_bytes());
    for &mc in meas_caps {
        out.extend_from_slice(&mc.to_le_bytes());
    }
    // 4-byte alignment padding before `self: SiftPreaggContribDesc` (offset 92 -> 96)!
    out.extend_from_slice(&0u32.to_le_bytes());
    let src_gen_lo = children.first().map_or(0, |c| c.src_gen_lo);
    let src_gen_hi = children.last().map_or(0, |c| c.src_gen_hi);
    out.extend_from_slice(&logical_id.to_le_bytes());
    out.extend_from_slice(&derived_gen.to_le_bytes());
    out.extend_from_slice(&src_gen_lo.to_le_bytes());
    out.extend_from_slice(&src_gen_hi.to_le_bytes());
    out.extend_from_slice(&cube_mask.to_le_bytes());
    out.extend_from_slice(&stream_caps.to_le_bytes());
    out.extend_from_slice(&(children.len() as u32).to_le_bytes());
    out.extend_from_slice(&level.to_le_bytes());
    out.extend_from_slice(&block_ref.to_le_bytes());
    out.extend_from_slice(&nbytes.to_le_bytes());
    key_lo.encode_into(&mut out);
    key_hi.encode_into(&mut out);
    debug_assert_eq!(out.len(), CONTRIB_HDR_WIRE_LEN);
    for ch in children {
        ch.encode_into(&mut out);
    }
    out
}

/// Decodes and validates a `SEC_PREAGG_CONTRIB` payload into its children.
pub fn decode_contrib_children(raw: &[u8]) -> Option<Vec<ContribChild>> {
    if raw.len() < CONTRIB_HDR_WIRE_LEN {
        return None;
    }
    let magic = u32::from_le_bytes(raw[0..4].try_into().ok()?);
    let version = u16::from_le_bytes(raw[4..6].try_into().ok()?);
    let nchildren = u32::from_le_bytes(raw[12..16].try_into().ok()?) as usize;
    if magic != SIFT_CONTRIB_META_MAGIC
        || version != SIFT_CONTRIB_META_VER
        || nchildren > SIFT_CONTRIB_FANOUT
        || raw.len() != CONTRIB_HDR_WIRE_LEN + nchildren * CONTRIB_CHILD_WIRE_LEN
    {
        return None;
    }
    let mut out = Vec::with_capacity(nchildren);
    for i in 0..nchildren {
        let off = CONTRIB_HDR_WIRE_LEN + i * CONTRIB_CHILD_WIRE_LEN;
        out.push(ContribChild::decode(
            &raw[off..off + CONTRIB_CHILD_WIRE_LEN],
        )?);
    }
    Some(out)
}

/// Planned strategy for building one contrib tree node from prior children + current children.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContribNodeStrategy {
    /// Merge prior node + newly added children (`nret == 0 && nadd > 0 && 1 + nadd < nchildren`).
    AppendMerge { added_indices: Vec<usize> },
    /// Retract retired + add added via `sift_preagg_contrib_patch_parts`.
    RetractPatch {
        retired_prior_indices: Vec<usize>,
        added_indices: Vec<usize>,
    },
    /// Rebuild node from all current children.
    FullRebuild,
}

/// Diffs `prior` child `(logical_id, derived_gen)` pairs against `cur` and chooses build strategy.
pub fn plan_contrib_node_diff(
    prior: &[(u64, u64)],
    cur: &[(u64, u64)],
    stream_caps: u32,
) -> ContribNodeStrategy {
    if prior.is_empty() || cur.is_empty() {
        return ContribNodeStrategy::FullRebuild;
    }
    let mut retired = Vec::new();
    for (i, &(pid, pgen)) in prior.iter().enumerate() {
        if !cur.iter().any(|&(cid, cgen)| cid == pid && cgen == pgen) {
            if retired.len() >= SIFT_CONTRIB_FANOUT {
                return ContribNodeStrategy::FullRebuild;
            }
            retired.push(i);
        }
    }
    let mut added = Vec::new();
    for (j, &(cid, cgen)) in cur.iter().enumerate() {
        if !prior.iter().any(|&(pid, pgen)| pid == cid && pgen == cgen) {
            if added.len() >= SIFT_CONTRIB_FANOUT {
                return ContribNodeStrategy::FullRebuild;
            }
            added.push(j);
        }
    }
    if retired.is_empty() && !added.is_empty() && 1 + added.len() < cur.len() {
        ContribNodeStrategy::AppendMerge {
            added_indices: added,
        }
    } else if (stream_caps & SIFT_PSTREAM_MERGE_ONLY) == 0
        && (!retired.is_empty() || !added.is_empty())
        && retired.len() + added.len() < cur.len()
    {
        ContribNodeStrategy::RetractPatch {
            retired_prior_indices: retired,
            added_indices: added,
        }
    } else {
        ContribNodeStrategy::FullRebuild
    }
}

/// One fence-aligned bucket produced by [`plan_contrib_level_buckets`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ContribBucket {
    pub start: usize,
    pub len: usize,
    /// Index into `prev_lvl`, or `-1` for none, or `-2` for `prev_root`.
    pub prev_idx: i32,
}

/// Partitions `cur` ranges `(src_gen_lo, src_gen_hi)` into fence-aligned buckets of up to
/// `SIFT_CONTRIB_FANOUT` children (`sift_preagg_contrib_tree_build` level loop).
pub fn plan_contrib_level_buckets(
    cur_bounds: &[(u64, u64)],
    prev_hi: &[u64],
    has_prev_root_at_lvl: bool,
) -> Vec<ContribBucket> {
    let ncur = cur_bounds.len();
    if ncur == 0 {
        return Vec::new();
    }
    if ncur <= SIFT_CONTRIB_FANOUT {
        return vec![ContribBucket {
            start: 0,
            len: ncur,
            prev_idx: if has_prev_root_at_lvl { -2 } else { -1 },
        }];
    }
    let mut out = Vec::new();
    let mut ci = 0usize;
    let mut pi = 0usize;
    while ci != ncur {
        let mut pm: i32 = -1;
        let mut len = 0usize;
        pi += prev_hi[pi..]
            .iter()
            .take_while(|&&v| v < cur_bounds[ci].0)
            .count();
        if pi < prev_hi.len() && cur_bounds[ci].0 <= prev_hi[pi] {
            let fence_hi = prev_hi[pi];
            let is_last_prev = pi + 1 == prev_hi.len();
            while ci + len < ncur
                && len < SIFT_CONTRIB_FANOUT
                && (is_last_prev || cur_bounds[ci + len].1 <= fence_hi)
            {
                len += 1;
            }
            if len > 0 {
                pm = pi as i32;
                pi += 1;
            } else {
                len = SIFT_CONTRIB_FANOUT.min(ncur - ci);
                pi += 1;
            }
        } else {
            len = SIFT_CONTRIB_FANOUT.min(ncur - ci);
        }
        out.push(ContribBucket {
            start: ci,
            len,
            prev_idx: pm,
        });
        ci += len;
    }
    if out.len() == 1 && has_prev_root_at_lvl {
        out[0].prev_idx = -2;
    }
    out
}

/// Checks whether a previous contrib node matches a bucket's exact children & bounds.
pub fn prev_node_matches_bucket(
    prev_nchildren: u32,
    prev_lo: u64,
    prev_hi: u64,
    prev_chash: u64,
    cur_pairs: &[(u64, u64)],
    cur_lo: u64,
    cur_hi: u64,
) -> bool {
    prev_nchildren as usize == cur_pairs.len()
        && prev_lo == cur_lo
        && prev_hi == cur_hi
        && prev_chash == contrib_children_hash(cur_pairs)
}

/// Checks memory budget for rebuilding a contrib node from `child_nbytes` children.
pub fn contrib_node_within_budget(
    budget: u64,
    nchildren: usize,
    child_nbytes: &[u64],
    fixed_per_child: u64,
    blcksz: u64,
) -> bool {
    if budget == 0 {
        return true;
    }
    let limit = budget / 8;
    let largest = child_nbytes.iter().copied().max().unwrap_or(0);
    let per = fixed_per_child.saturating_add(largest.max(2 * blcksz));
    (nchildren as u64).saturating_mul(per) <= limit
}
