#![forbid(unsafe_code)]

//! Leaf-packing and CoW layout planner for Format 2.5 V4 derived directories.

use sift_f2_wire::epoch_wire::{
    V4_LEAF_LZ4_CAP, V4_LEAF_PAYLOAD, V4_ROOT_LEAF_PAYLOAD, V4LeafContentHasher,
    v4_leaf_content_hash,
};
use sift_host::SiftError;

use crate::ledger_ops::compare_ledger_records;
use crate::record::INVALID_BLOCK_NUMBER;
use crate::v4::{Lz4Codec, V4LeafPack, V4PackScratch};

use super::super::{DerivedRecReader, rec_key_fields, rec_max_subkey};

pub(super) fn pack_raw_records_scratch<C: Lz4Codec>(
    scratch: &mut V4PackScratch,
    raws: &[[u8; 384]],
    max_payload: usize,
    allow_lz4: bool,
    lz4: &C,
) -> Result<(usize, Vec<u8>), SiftError> {
    let count = V4LeafPack::pack_raw_slice(scratch, lz4, raws, max_payload, allow_lz4, false)?;
    let mut dst = vec![0u8; 8 + scratch.pack.disk_bytes()];
    let emitted = scratch.emit(&mut dst)?;
    dst.truncate(emitted);
    Ok((count, dst))
}

fn try_pack_raw_exact<C: Lz4Codec>(
    scratch: &mut V4PackScratch,
    raws: &[[u8; 384]],
    max_payload: usize,
    allow_lz4: bool,
    lz4: &C,
) -> Result<Option<Vec<u8>>, SiftError> {
    let count = V4LeafPack::pack_raw_slice(scratch, lz4, raws, max_payload, allow_lz4, true)?;
    if count != raws.len() {
        return Ok(None);
    }
    let mut dst = vec![0u8; 8 + scratch.pack.disk_bytes()];
    let emitted = scratch.emit(&mut dst)?;
    dst.truncate(emitted);
    Ok(Some(dst))
}

#[inline]
fn rec_key_tuple(raw: &[u8; 384]) -> (u64, u64, u32) {
    let (sg, dg, g, _) = rec_key_fields(raw);
    (sg, dg, g)
}

#[inline]
fn cmp_key_tuple(link_mode: u8, a: (u64, u64, u32), b: (u64, u64, u32)) -> i32 {
    compare_ledger_records(link_mode, a.0, a.1, a.2, b.0, b.1, b.2)
}

pub(super) struct OldLayoutCtx<'a, P> {
    pub(super) pr: &'a mut P,
    pub(super) leaf_ends: &'a [i32],
    pub(super) blocks: &'a [u32],
    pub(super) leaf_hashes: Option<&'a [u64]>,
    pub(super) leaf_seps: Option<&'a [(u64, u64)]>,
    pub(super) leaf_off: usize,
    pub(super) leaf_cnt: usize,
    pub(super) levels: usize,
    pub(super) below: u32,
}

struct OldFenceCache<'a, P> {
    ctx: OldLayoutCtx<'a, P>,
    keys: Vec<Option<(u64, u64, u32)>>,
}

impl<'a, P: DerivedRecReader> OldFenceCache<'a, P> {
    fn new(ctx: OldLayoutCtx<'a, P>) -> Self {
        let len = ctx.leaf_ends.len();
        Self {
            ctx,
            keys: vec![None; len],
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.ctx.leaf_ends.len()
    }

    #[inline]
    fn leaf_range(&self, idx: usize) -> (usize, usize) {
        let ostart = if idx == 0 {
            0
        } else {
            self.ctx.leaf_ends[idx - 1] as usize
        };
        let oend = self.ctx.leaf_ends[idx] as usize;
        (ostart, oend)
    }

    #[inline]
    fn can_cow_leaf(&self, idx: usize) -> bool {
        if self.ctx.levels <= 1 || idx >= self.ctx.leaf_cnt {
            return false;
        }
        let ob = self.ctx.blocks[self.ctx.leaf_off + idx];
        self.ctx.below == INVALID_BLOCK_NUMBER || ob < self.ctx.below
    }

    fn key_at(&mut self, idx: usize) -> Result<(u64, u64, u32), SiftError> {
        if let Some(k) = self.keys[idx] {
            return Ok(k);
        }
        let (ostart, _) = self.leaf_range(idx);
        let k = if let Some(ps) = self.ctx.pr.raw_slice() {
            rec_key_tuple(&ps[ostart])
        } else {
            let raw = self.ctx.pr.get_raw(ostart)?;
            rec_key_tuple(&raw)
        };
        self.keys[idx] = Some(k);
        Ok(k)
    }

    /// Binary searches for the first old leaf whose start key is `>= key`.
    fn lower_bound(&mut self, link_mode: u8, key: (u64, u64, u32)) -> Result<usize, SiftError> {
        let mut lo = 0usize;
        let mut hi = self.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let fk = self.key_at(mid)?;
            if cmp_key_tuple(link_mode, key, fk) > 0 {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    }

    /// Advances `next_old` past all fence keys `<= key`, returning the last
    /// index whose fence key matched `key` exactly.
    fn advance_to_key(
        &mut self,
        link_mode: u8,
        key: (u64, u64, u32),
        next_old: &mut usize,
    ) -> Result<Option<usize>, SiftError> {
        let mut matched = None;
        while *next_old < self.len() {
            let fk = self.key_at(*next_old)?;
            let c = cmp_key_tuple(link_mode, key, fk);
            if c < 0 {
                break;
            }
            if c == 0 {
                matched = Some(*next_old);
            }
            *next_old += 1;
        }
        Ok(matched)
    }
}

pub(super) struct PlannedV4Leaf {
    pub(super) end: i32,
    pub(super) prior: i32,
    pub(super) reused: bool,
    pub(super) first_gen: u32,
    pub(super) last_raw: [u8; 384],
    pub(super) content_hash: u64,
    pub(super) packed: Option<Vec<u8>>,
}

pub(super) fn plan_v4_layout<R: DerivedRecReader, P: DerivedRecReader, C: Lz4Codec>(
    cur: &mut R,
    prev: Option<OldLayoutCtx<'_, P>>,
    n: usize,
    link_mode: u8,
    allow_lz4: bool,
    lz4: &C,
    scratch: &mut V4PackScratch,
) -> Result<Vec<PlannedV4Leaf>, SiftError> {
    if n == 0 {
        return Ok(vec![PlannedV4Leaf {
            end: 0,
            prior: -1,
            reused: false,
            first_gen: 0,
            last_raw: [0u8; 384],
            content_hash: 0,
            packed: None,
        }]);
    }
    let mut buf: Vec<[u8; 384]> = Vec::with_capacity(V4_LEAF_LZ4_CAP);
    if n <= V4_LEAF_LZ4_CAP {
        let slice = if let Some(cs) = cur.raw_slice() {
            &cs[..n]
        } else {
            for i in 0..n {
                buf.push(cur.get_raw(i)?);
            }
            &buf[..n]
        };
        if let Some(bytes) =
            try_pack_raw_exact(scratch, slice, V4_ROOT_LEAF_PAYLOAD, allow_lz4, lz4)?
        {
            return Ok(vec![PlannedV4Leaf {
                end: n as i32,
                prior: -1,
                reused: false,
                first_gen: rec_key_fields(&slice[0]).0 as u32,
                last_raw: slice[n - 1],
                content_hash: 0,
                packed: Some(bytes),
            }]);
        }
    }

    let mut leaves: Vec<PlannedV4Leaf> = Vec::new();
    let mut start = 0usize;
    let mut fence_cache = prev
        .filter(|p| !p.leaf_ends.is_empty())
        .map(OldFenceCache::new);
    let mut next_old = 0usize;

    while start < n {
        let max_chunk = V4_LEAF_LZ4_CAP.min(n - start);
        let first_item = if let Some(cs) = cur.raw_slice() {
            cs[start]
        } else {
            cur.get_raw(start)?
        };
        let first_key = rec_key_tuple(&first_item);
        let match_idx: i32 = match fence_cache.as_mut() {
            Some(fc) => fc
                .advance_to_key(link_mode, first_key, &mut next_old)?
                .map_or(-1, |idx| idx as i32),
            None => -1,
        };

        // CoW fast path: if `start` aligns with an eligible old leaf, check
        // O(1) 64-bit content hash (when available) or compare records against
        // `prev` BEFORE doing any LZ4 packing.
        let mut cur_reused = false;
        let mut reused_len = 0usize;
        let mut reused_last = first_item;
        let mut reused_hash = 0u64;
        let mut mismatch_item: Option<(usize, [u8; 384])> = None;
        let mut buf_seeded = false;
        let mut hash_hit_fence = false;
        if match_idx >= 0
            && let Some(ref mut fc) = fence_cache
        {
            let wu = match_idx as usize;
            let (ostart, oend) = fc.leaf_range(wu);
            let old_len = oend - ostart;
            if fc.can_cow_leaf(wu) && old_len > 0 && start + old_len <= n {
                if let Some(old_hashes) = fc.ctx.leaf_hashes {
                    let expected_hash = old_hashes[wu];
                    let expected_sep = fc.ctx.leaf_seps.map(|s| s[wu]);
                    if let Some(cs) = cur.raw_slice() {
                        let cand = &cs[start..start + old_len];
                        let last_raw = cand[old_len - 1];
                        let sep_ok = expected_sep.is_none_or(|(sg, sub)| {
                            rec_key_fields(&last_raw).0 == sg
                                && rec_max_subkey(link_mode, &last_raw) == sub
                        });
                        if sep_ok && v4_leaf_content_hash(cand) == expected_hash {
                            cur_reused = true;
                            reused_len = old_len;
                            reused_last = last_raw;
                            reused_hash = expected_hash;
                        }
                    } else {
                        buf.clear();
                        buf.push(first_item);
                        let mut hasher = V4LeafContentHasher::new();
                        hasher.push_record(&first_item);
                        for k in 1..old_len {
                            let c = cur.get_raw(start + k)?;
                            hasher.push_record(&c);
                            buf.push(c);
                        }
                        let last_raw = buf[old_len - 1];
                        let sep_ok = expected_sep.is_none_or(|(sg, sub)| {
                            rec_key_fields(&last_raw).0 == sg
                                && rec_max_subkey(link_mode, &last_raw) == sub
                        });
                        if sep_ok && hasher.finish() == expected_hash {
                            cur_reused = true;
                            reused_len = old_len;
                            reused_last = last_raw;
                            reused_hash = expected_hash;
                        } else {
                            buf_seeded = true;
                            for k in 1..buf.len() {
                                if let Some(eq) = fc.advance_to_key(
                                    link_mode,
                                    rec_key_tuple(&buf[k]),
                                    &mut next_old,
                                )? {
                                    buf.truncate(k);
                                    next_old = eq;
                                    hash_hit_fence = true;
                                    break;
                                }
                            }
                        }
                    }
                } else if let (Some(cs), Some(ps)) = (cur.raw_slice(), fc.ctx.pr.raw_slice()) {
                    if cs[start..start + old_len] == ps[ostart..ostart + old_len] {
                        cur_reused = true;
                        reused_len = old_len;
                        reused_last = cs[start + old_len - 1];
                        reused_hash = v4_leaf_content_hash(&cs[start..start + old_len]);
                    } else if cs[start] == ps[ostart] {
                        if let Some(k) = (1..old_len).find(|&k| cs[start + k] != ps[ostart + k]) {
                            buf.clear();
                            buf.extend_from_slice(&cs[start..start + k]);
                            buf_seeded = true;
                            mismatch_item = Some((k, cs[start + k]));
                        }
                    }
                } else if fc.ctx.pr.get_raw(ostart)? == first_item {
                    buf.clear();
                    buf.push(first_item);
                    buf_seeded = true;
                    let mut all_match = true;
                    for k in 1..old_len {
                        let c = cur.get_raw(start + k)?;
                        if fc.ctx.pr.get_raw(ostart + k)? != c {
                            all_match = false;
                            mismatch_item = Some((k, c));
                            break;
                        }
                        buf.push(c);
                    }
                    if all_match {
                        cur_reused = true;
                        reused_len = buf.len();
                        reused_last = buf[reused_len - 1];
                        reused_hash = v4_leaf_content_hash(&buf);
                    }
                }
            }
        }

        let (packed, first_gen, last_raw, content_hash, packed_bytes) = if cur_reused {
            (
                reused_len,
                first_key.0 as u32,
                reused_last,
                reused_hash,
                None,
            )
        } else {
            if !buf_seeded {
                buf.clear();
                buf.push(first_item);
            }
            let mut next_chunk = buf.len();
            let mut hit_fence = hash_hit_fence;
            if let Some((k, item)) = mismatch_item {
                let equal = match fence_cache.as_mut() {
                    Some(fc) => {
                        fc.advance_to_key(link_mode, rec_key_tuple(&item), &mut next_old)?
                    }
                    None => None,
                };
                if let Some(eq) = equal {
                    next_old = eq;
                    hit_fence = true;
                } else {
                    buf.push(item);
                    next_chunk = k + 1;
                }
            }
            if !hit_fence {
                for _chunk in next_chunk..max_chunk {
                    let item = if let Some(cs) = cur.raw_slice() {
                        cs[start + buf.len()]
                    } else {
                        cur.get_raw(start + buf.len())?
                    };
                    let equal = match fence_cache.as_mut() {
                        Some(fc) => {
                            fc.advance_to_key(link_mode, rec_key_tuple(&item), &mut next_old)?
                        }
                        None => None,
                    };
                    if let Some(eq) = equal {
                        next_old = eq;
                        break;
                    }
                    buf.push(item);
                }
            }
            let chunk = buf.len();
            let (packed, bytes) =
                pack_raw_records_scratch(scratch, &buf, V4_LEAF_PAYLOAD, allow_lz4, lz4)?;
            if packed < chunk
                && let Some(ref mut fc) = fence_cache
            {
                let resume_key = rec_key_tuple(&buf[packed]);
                next_old = fc.lower_bound(link_mode, resume_key)?;
            }
            (
                packed,
                first_key.0 as u32,
                buf[packed - 1],
                v4_leaf_content_hash(&buf[..packed]),
                Some(bytes),
            )
        };

        start += packed;
        let mut coalesced = false;
        let cur_leaves = leaves.len();
        if cur_leaves > 0 && !(leaves[cur_leaves - 1].reused && cur_reused) {
            let prev_start = if cur_leaves == 1 {
                0
            } else {
                leaves[cur_leaves - 2].end as usize
            };
            if start - prev_start <= V4_LEAF_LZ4_CAP {
                let slice = if let Some(cs) = cur.raw_slice() {
                    &cs[prev_start..start]
                } else {
                    buf.clear();
                    for i in prev_start..start {
                        buf.push(cur.get_raw(i)?);
                    }
                    &buf[..]
                };
                if let Some(bytes2) =
                    try_pack_raw_exact(scratch, slice, V4_LEAF_PAYLOAD, allow_lz4, lz4)?
                {
                    let prev_leaf = &mut leaves[cur_leaves - 1];
                    prev_leaf.end = start as i32;
                    prev_leaf.prior = -1;
                    prev_leaf.reused = false;
                    prev_leaf.last_raw = slice[slice.len() - 1];
                    prev_leaf.content_hash = v4_leaf_content_hash(slice);
                    prev_leaf.packed = Some(bytes2);
                    coalesced = true;
                }
            }
        }
        if !coalesced {
            leaves.push(PlannedV4Leaf {
                end: start as i32,
                prior: if cur_reused { match_idx } else { -1 },
                reused: cur_reused,
                first_gen,
                last_raw,
                content_hash,
                packed: packed_bytes,
            });
        }
    }

    if leaves.len() == 1 {
        let slice = if let Some(cs) = cur.raw_slice() {
            &cs[..n]
        } else {
            buf.clear();
            for i in 0..n {
                buf.push(cur.get_raw(i)?);
            }
            &buf[..]
        };
        if let Some(bytes2) =
            try_pack_raw_exact(scratch, slice, V4_ROOT_LEAF_PAYLOAD, allow_lz4, lz4)?
        {
            leaves[0].reused = false;
            leaves[0].prior = -1;
            leaves[0].packed = Some(bytes2);
        } else {
            let mid = n / 2;
            let (_, left_bytes) = pack_raw_records_scratch(
                scratch,
                &slice[..mid],
                V4_LEAF_PAYLOAD,
                allow_lz4,
                lz4,
            )?;
            let (_, right_bytes) = pack_raw_records_scratch(
                scratch,
                &slice[mid..],
                V4_LEAF_PAYLOAD,
                allow_lz4,
                lz4,
            )?;
            leaves = vec![
                PlannedV4Leaf {
                    end: mid as i32,
                    prior: -1,
                    reused: false,
                    first_gen: rec_key_fields(&slice[0]).0 as u32,
                    last_raw: slice[mid - 1],
                    content_hash: v4_leaf_content_hash(&slice[..mid]),
                    packed: Some(left_bytes),
                },
                PlannedV4Leaf {
                    end: n as i32,
                    prior: -1,
                    reused: false,
                    first_gen: rec_key_fields(&slice[mid]).0 as u32,
                    last_raw: slice[n - 1],
                    content_hash: v4_leaf_content_hash(&slice[mid..]),
                    packed: Some(right_bytes),
                },
            ];
        }
    }
    Ok(leaves)
}
