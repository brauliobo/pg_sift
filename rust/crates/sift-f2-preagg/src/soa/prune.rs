//! PAG2 v8/v9 SoA block directory parser, SIMD zone-map + 64-bit lead-key Bloom
//! + exact delta-varint seek pruner (`src/col/f2/preagg/v2_soa_prune.c`).

use sift_host::SiftError;
use sift_simd::codec::zone_range;

use crate::soa::pack::SIFT_SOA_SLICE_ROW;
use crate::soa::pack::SIFT_SOA_SLICE_SEEK_BLOCKS;
use crate::soa::pack::slice_is_blocks;
use crate::wire::{
    DimKind, PreaggCubeDesc, SIFT_PREAGG_MAX_DIMS, Span, corrupt, lead_bloom_bits, unzigzag,
};

/// Dimension range / span / NULL pruning bound (`SiftPreaggDimBound`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DimBound {
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub require_nonnull: bool,
    pub require_null: bool,
    /// Optional disjoint `[lo, hi]` spans (e.g., `IN (...)` point keys when `lo == hi`).
    pub spans: Vec<(i64, i64)>,
}

impl DimBound {
    pub fn range(lo: i64, hi: i64) -> Self {
        Self {
            has_lo: true,
            has_hi: true,
            lo,
            hi,
            require_nonnull: true,
            ..Self::default()
        }
    }
}

/// Column projection, pruning bounds, and pre-decode work budget (`SiftPreaggReadSpec`).
#[derive(Clone, Debug)]
pub struct PreaggReadSpec {
    pub dim_mask: u16,
    pub meas_mask: u16,
    pub dist_mask: u64,
    pub sketch_mask: u16,
    pub need_bins: bool,
    pub need_fact: bool,
    pub soa_only: bool,
    pub bound_mask: u16,
    pub dim_bound: [DimBound; SIFT_PREAGG_MAX_DIMS],
    pub max_stored_work: f64,
    pub cell_work: f64,
}

impl Default for PreaggReadSpec {
    fn default() -> Self {
        Self {
            dim_mask: u16::MAX,
            meas_mask: u16::MAX,
            dist_mask: u64::MAX,
            sketch_mask: u16::MAX,
            need_bins: true,
            need_fact: true,
            soa_only: false,
            bound_mask: 0,
            dim_bound: core::array::from_fn(|_| DimBound::default()),
            max_stored_work: 0.0,
            cell_work: 0.0,
        }
    }
}

/// Decoded block directory metadata (`SiftPreaggSoaBlockMeta`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SoaBlockMeta {
    pub ncells: u32,
    pub block_off: u32,
    pub block_len: u32,
    pub has_null_mask: u16,
    pub all_null_mask: u16,
    pub lead_bloom: u64,
    pub nlead_keys: u32,
    pub seek_off: u32,
    pub seek_len: u32,
    pub has_lead_bloom: bool,
    pub min_key: [i64; SIFT_PREAGG_MAX_DIMS],
    pub max_key: [i64; SIFT_PREAGG_MAX_DIMS],
}

/// Columnar decoded granule projection (`SiftPreaggSoaGran`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]

pub struct SoaDecodeStats {
    pub blocks_total: u32,
    pub blocks_decoded: u32,
    pub blocks_pruned: u32,
    pub stream_bytes_decoded: u64,
}

/// Compact surviving micro-block descriptor produced by [`soa_plan_blocks`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SoaKeptBlock {
    pub ncells: u32,
    pub block_off: u32,
    pub block_len: u32,
}

/// Pre-decode block pruning plan produced by [`soa_plan_blocks`].
///
/// Reused by [`crate::soa_read::soa_decode_planned_blocks_into`] and
/// [`crate::soa_read::soa_decode_planned_blocks_into_soa`] so callers read only
/// surviving micro-block byte ranges and skip re-parsing the block directory.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SoaSkipPlan {
    pub verdict: SoaSkipVerdict,
    pub slice_kind: u8,
    pub payload_off: u32,
    pub kept_cells: usize,
    pub max_blk_cells: usize,
    pub kept_blocks: Vec<SoaKeptBlock>,
}

/// Result of [`soa_try_skip`].
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct SoaSkipVerdict {
    pub need_bytes: u32,
    pub pruned_all: bool,
    pub budget_exceeded: bool,
    pub budget_work: f64,
    pub budget_all_blocks: bool,
    pub blocks_total: u32,
    pub blocks_pruned: u32,
}

#[inline]
const fn ord_key(key: i64, uns: bool) -> i64 {
    if uns {
        ((key as u64) ^ (1u64 << 63)) as i64
    } else {
        key
    }
}

fn spans_overlap_vec(
    spans: &[(i64, i64)],
    lo: i64,
    hi: i64,
    uns: bool,
    check_bloom: bool,
    lead_bloom: u64,
) -> bool {
    let lo_ord = ord_key(lo, uns);
    let hi_ord = ord_key(hi, uns);
    let nspans = spans.len();
    let mut base = 0usize;
    let mut slo = [0i64; 64];
    let mut shi = [0i64; 64];
    while base < nspans {
        let cnt = (nspans - base).min(64);
        for i in 0..cnt {
            let (a, b) = spans[base + i];
            slo[i] = ord_key(a, uns);
            shi[i] = ord_key(b, uns);
        }
        let mut keep = [u64::MAX; 1];
        zone_range(&slo[..cnt], &shi[..cnt], lo_ord, hi_ord, &mut keep);
        let mask = if cnt == 64 {
            u64::MAX
        } else {
            (1u64 << cnt) - 1
        };
        let mut m = keep[0] & mask;
        if m == 0 {
            base += cnt;
            continue;
        }
        if !check_bloom {
            return true;
        }
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            m &= m - 1;
            let (s_lo, s_hi) = spans[base + bit];
            if s_lo == s_hi {
                let bbits = lead_bloom_bits(s_lo);
                if (lead_bloom & bbits) != bbits {
                    continue;
                }
            }
            return true;
        }
        base += cnt;
    }
    false
}

pub(crate) fn key_matches_bound(key: i64, uns: bool, b: &DimBound) -> bool {
    if b.has_lo
        && (if uns {
            (key as u64) < (b.lo as u64)
        } else {
            key < b.lo
        })
    {
        return false;
    }
    if b.has_hi
        && (if uns {
            (key as u64) > (b.hi as u64)
        } else {
            key > b.hi
        })
    {
        return false;
    }
    if !b.spans.is_empty() {
        if b.spans.len() >= 8 {
            return spans_overlap_vec(&b.spans, key, key, uns, false, 0);
        }
        for &(slo, shi) in &b.spans {
            let lo_ok = if uns {
                (key as u64) >= (slo as u64)
            } else {
                key >= slo
            };
            let hi_ok = if uns {
                (key as u64) <= (shi as u64)
            } else {
                key <= shi
            };
            if lo_ok && hi_ok {
                return true;
            }
        }
        return false;
    }
    true
}

fn seek_matches_bound(bm: &SoaBlockMeta, dir_buf: &[u8], uns: bool, b: &DimBound) -> bool {
    let s0 = bm.seek_off as usize;
    let s1 = s0 + bm.seek_len as usize;
    let Some(slice) = dir_buf.get(s0..s1) else {
        return true;
    };
    let mut sp = Span::new(slice);
    let mut cur = bm.min_key[0];
    if sp.read_varint32().is_none() {
        return true;
    }
    if key_matches_bound(cur, uns, b) {
        return true;
    }
    for _ in 1..bm.nlead_keys {
        let Some(delta) = sp.read_varint() else {
            return true;
        };
        if sp.read_varint32().is_none() {
            return true;
        }
        cur = (cur as u64).wrapping_add(delta) as i64;
        if key_matches_bound(cur, uns, b) {
            return true;
        }
    }
    false
}

/// Evaluates zone-map, NULL-mask, 64-bit lead-key Bloom, and exact delta-varint seek
/// pruning on one SoA block (`sift_preagg_soa_block_matches`).
pub(crate) fn block_matches(
    cd: &PreaggCubeDesc,
    bm: &SoaBlockMeta,
    dir_buf: Option<&[u8]>,
    spec: &PreaggReadSpec,
) -> bool {
    if spec.bound_mask == 0 {
        return true;
    }
    for d in 0..usize::from(cd.ndims) {
        if (spec.bound_mask & (1u16 << d)) == 0 {
            continue;
        }
        let b = &spec.dim_bound[d];
        let uns = cd.dim_kind_at(d).is_some_and(DimKind::is_unsigned);
        if b.require_null {
            if (bm.has_null_mask & (1u16 << d)) == 0 {
                return false;
            }
            continue;
        }
        if b.require_nonnull && (bm.all_null_mask & (1u16 << d)) != 0 {
            return false;
        }
        if (bm.all_null_mask & (1u16 << d)) != 0 {
            continue;
        }
        if b.has_lo
            && b.has_hi
            && if uns {
                (b.lo as u64) > (b.hi as u64)
            } else {
                b.lo > b.hi
            }
        {
            return false;
        }
        if b.has_lo
            && if uns {
                (bm.max_key[d] as u64) < (b.lo as u64)
            } else {
                bm.max_key[d] < b.lo
            }
        {
            return false;
        }
        if b.has_hi
            && if uns {
                (bm.min_key[d] as u64) > (b.hi as u64)
            } else {
                bm.min_key[d] > b.hi
            }
        {
            return false;
        }
        if !b.spans.is_empty() {
            let any = if b.spans.len() >= 8 {
                spans_overlap_vec(
                    &b.spans,
                    bm.min_key[d],
                    bm.max_key[d],
                    uns,
                    d == 0 && bm.has_lead_bloom,
                    bm.lead_bloom,
                )
            } else {
                let mut found = false;
                for &(slo, shi) in &b.spans {
                    let lo_ok = if uns {
                        (bm.max_key[d] as u64) >= (slo as u64)
                    } else {
                        bm.max_key[d] >= slo
                    };
                    let hi_ok = if uns {
                        (bm.min_key[d] as u64) <= (shi as u64)
                    } else {
                        bm.min_key[d] <= shi
                    };
                    if lo_ok && hi_ok {
                        if d == 0 && bm.has_lead_bloom && slo == shi {
                            let bits = lead_bloom_bits(slo);
                            if (bm.lead_bloom & bits) != bits {
                                continue;
                            }
                        }
                        found = true;
                        break;
                    }
                }
                found
            };
            if !any {
                return false;
            }
        } else if d == 0 && bm.has_lead_bloom && b.has_lo && b.has_hi && b.lo == b.hi {
            let bits = lead_bloom_bits(b.lo);
            if (bm.lead_bloom & bits) != bits {
                return false;
            }
        }
        if d == 0
            && bm.seek_len > 0
            && (b.has_lo || b.has_hi || !b.spans.is_empty())
            && let Some(db) = dir_buf
            && !seek_matches_bound(bm, db, uns, b)
        {
            return false;
        }
    }
    true
}

/// Vectorized 64-block zone-map filter via `sift_simd::codec::zone_range` followed by
/// Bloom + seek verification (`sift_preagg_soa_filter_blocks`).
pub(crate) fn filter_blocks(
    cd: &PreaggCubeDesc,
    metas: &[SoaBlockMeta],
    dir_buf: Option<&[u8]>,
    spec: Option<&PreaggReadSpec>,
) -> Vec<bool> {
    let nblocks = metas.len();
    let Some(spec) = spec else {
        return vec![true; nblocks];
    };
    if spec.bound_mask == 0 {
        return vec![true; nblocks];
    }
    let mut keep = vec![false; nblocks];
    let mut base = 0usize;
    let mut mn = [0i64; 64];
    let mut mx = [0i64; 64];
    while base < nblocks {
        let cnt = (nblocks - base).min(64);
        let mut alive = if cnt == 64 {
            u64::MAX
        } else {
            (1u64 << cnt) - 1
        };
        if cnt >= 8 {
            for d in 0..usize::from(cd.ndims) {
                if alive == 0 {
                    break;
                }
                if (spec.bound_mask & (1u16 << d)) == 0 {
                    continue;
                }
                let b = &spec.dim_bound[d];
                if b.require_null || (!b.has_lo && !b.has_hi) {
                    continue;
                }
                let uns = cd.dim_kind_at(d).is_some_and(DimKind::is_unsigned);
                let lo_ord = if b.has_lo {
                    ord_key(b.lo, uns)
                } else {
                    i64::MIN
                };
                let hi_ord = if b.has_hi {
                    ord_key(b.hi, uns)
                } else {
                    i64::MAX
                };
                let mut all_null_bits = 0u64;
                for i in 0..cnt {
                    let bm = &metas[base + i];
                    if (bm.all_null_mask & (1u16 << d)) != 0 {
                        all_null_bits |= 1u64 << i;
                        mn[i] = 0;
                        mx[i] = 0;
                    } else {
                        mn[i] = ord_key(bm.min_key[d], uns);
                        mx[i] = ord_key(bm.max_key[d], uns);
                    }
                }
                let mut zw = [u64::MAX; 1];
                if lo_ord > hi_ord {
                    zw[0] = 0;
                } else {
                    zone_range(&mn[..cnt], &mx[..cnt], lo_ord, hi_ord, &mut zw);
                }
                alive &= if b.require_nonnull {
                    zw[0] & !all_null_bits
                } else {
                    zw[0] | all_null_bits
                };
            }
        }
        let mut m = alive;
        while m != 0 {
            let idx = base + (m.trailing_zeros() as usize);
            m &= m - 1;
            if block_matches(cd, &metas[idx], dir_buf, spec) {
                keep[idx] = true;
            }
        }
        base += cnt;
    }
    keep
}

/// Parses and validates a PAG2 v8/v9 SoA block directory (`sift_preagg_soa_parse_block_dir`).
pub(crate) fn parse_block_dir(
    cd: &PreaggCubeDesc,
    dir_buf: &[u8],
    slice_kind: u8,
    nblocks: u32,
    payload_len: u32,
) -> Result<Vec<SoaBlockMeta>, SiftError> {
    let has_seek = slice_kind == SIFT_SOA_SLICE_SEEK_BLOCKS;
    let mut sp = Span::new(dir_buf);
    let mut metas = Vec::with_capacity(nblocks as usize);
    for _ in 0..nblocks {
        let mut bm = SoaBlockMeta {
            ncells: sp
                .read_varint32()
                .ok_or_else(|| corrupt("soa dir ncells"))?,
            block_off: sp.read_varint32().ok_or_else(|| corrupt("soa dir off"))?,
            block_len: sp.read_varint32().ok_or_else(|| corrupt("soa dir len"))?,
            ..SoaBlockMeta::default()
        };
        if bm.ncells == 0
            || u64::from(bm.block_off) + u64::from(bm.block_len) > u64::from(payload_len)
        {
            return Err(corrupt("invalid soa block bounds"));
        }
        if cd.ndims > 0 {
            let hn = sp
                .read_varint()
                .ok_or_else(|| corrupt("soa dir has_null"))?;
            if (hn >> cd.ndims) != 0 {
                return Err(corrupt("soa dir has_null out of range"));
            }
            bm.has_null_mask = hn as u16;
            let an = sp
                .read_varint()
                .ok_or_else(|| corrupt("soa dir all_null"))?;
            if (an >> cd.ndims) != 0 {
                return Err(corrupt("soa dir all_null out of range"));
            }
            bm.all_null_mask = an as u16;
            for d in 0..usize::from(cd.ndims) {
                if (bm.all_null_mask & (1u16 << d)) != 0 {
                    continue;
                }
                let uns = cd.dim_kind_at(d).is_some_and(DimKind::is_unsigned);
                let v = sp.read_varint().ok_or_else(|| corrupt("soa dir min_key"))?;
                let delta = sp.read_varint().ok_or_else(|| corrupt("soa dir delta"))?;
                bm.min_key[d] = if uns { v as i64 } else { unzigzag(v) };
                bm.max_key[d] = (bm.min_key[d] as u64).wrapping_add(delta) as i64;
            }
            if has_seek && (bm.all_null_mask & 1) == 0 {
                bm.lead_bloom = sp.read_u64_le().ok_or_else(|| corrupt("soa lead bloom"))?;
                bm.nlead_keys = sp
                    .read_varint32()
                    .ok_or_else(|| corrupt("soa nlead_keys"))?;
                let has_seek_idx = sp.read_u8().ok_or_else(|| corrupt("soa has_seek_idx"))?;
                if bm.nlead_keys == 0 || bm.nlead_keys > bm.ncells || has_seek_idx > 1 {
                    return Err(corrupt("invalid soa seek header"));
                }
                bm.has_lead_bloom = true;
                if has_seek_idx == 1 {
                    let uns = cd.dim_kind_at(0).is_some_and(DimKind::is_unsigned);
                    if (bm.has_null_mask & 1) != 0 || bm.nlead_keys > bm.ncells / 2 {
                        return Err(corrupt("invalid soa seek index invariants"));
                    }
                    bm.seek_off = sp.pos() as u32;
                    let cnt0 = sp.read_varint32().ok_or_else(|| corrupt("soa seek cnt0"))?;
                    if cnt0 == 0 {
                        return Err(corrupt("soa seek zero count"));
                    }
                    let mut cur = bm.min_key[0];
                    let mut sum_cnt = u64::from(cnt0);
                    for _ in 1..bm.nlead_keys {
                        let delta = sp.read_varint().ok_or_else(|| corrupt("soa seek delta"))?;
                        let cnt = sp.read_varint32().ok_or_else(|| corrupt("soa seek cnt"))?;
                        if delta == 0 || cnt == 0 {
                            return Err(corrupt("soa seek zero delta/cnt"));
                        }
                        let next = (cur as u64).wrapping_add(delta) as i64;
                        let mono_ok = if uns {
                            (next as u64) > (cur as u64)
                        } else {
                            next > cur
                        };
                        if !mono_ok {
                            return Err(corrupt("soa seek non-monotonic key"));
                        }
                        cur = next;
                        sum_cnt += u64::from(cnt);
                    }
                    if sum_cnt != u64::from(bm.ncells) || cur != bm.max_key[0] {
                        return Err(corrupt("soa seek count/max_key mismatch"));
                    }
                    bm.seek_len = (sp.pos() as u32) - bm.seek_off;
                }
            }
        }
        metas.push(bm);
    }
    if !sp.is_empty() {
        return Err(corrupt("trailing bytes in soa block directory"));
    }
    Ok(metas)
}

/// Pre-decode O(1) directory & Bloom/seek pruner returning both the skip verdict
/// and the surviving micro-block byte-range plan for single-pass selective I/O.
pub fn soa_plan_blocks(
    cd: &PreaggCubeDesc,
    hdr_buf: &[u8],
    wlen: u64,
    spec: &PreaggReadSpec,
) -> Result<SoaSkipPlan, SiftError> {
    let mut plan = SoaSkipPlan::default();
    if wlen == 0 || (spec.max_stored_work <= 0.0 && spec.bound_mask == 0) {
        return Ok(plan);
    }
    let mut sp = Span::new(hdr_buf);
    let slice_kind = sp.read_u8().ok_or_else(|| corrupt("soa try_skip kind"))?;
    plan.slice_kind = slice_kind;
    if slice_kind == SIFT_SOA_SLICE_ROW {
        if spec.max_stored_work > 0.0
            && wlen.saturating_sub(1) >= 4096
            && ((wlen - 1) as f64) / 64.0 >= spec.max_stored_work
        {
            plan.verdict.budget_exceeded = true;
            plan.verdict.budget_work = ((wlen - 1) as f64) / 64.0;
            plan.verdict.budget_all_blocks = true;
        }
        return Ok(plan);
    }
    let (nblocks, total_cells, dir_len) = parse_soa_block_hdr(slice_kind, &mut sp, "try_skip")?;
    plan.verdict.blocks_total = nblocks;
    let dir_off = sp.pos() as u32;
    if u64::from(dir_off) + u64::from(dir_len) > wlen {
        return Err(corrupt("soa dir past slice end"));
    }
    plan.payload_off = dir_off + dir_len;
    if spec.bound_mask == 0 {
        let work = f64::from(total_cells) * spec.cell_work;
        if spec.max_stored_work > 0.0 && total_cells >= 64 && work >= spec.max_stored_work {
            plan.verdict.budget_exceeded = true;
            plan.verdict.budget_work = work;
            plan.verdict.budget_all_blocks = true;
        }
        return Ok(plan);
    }
    if (dir_len as usize) > sp.remaining() {
        plan.verdict.need_bytes = dir_off + dir_len;
        return Ok(plan);
    }
    let dir_buf = sp
        .take(dir_len as usize)
        .ok_or_else(|| corrupt("try_skip dir"))?;
    let payload_len = (wlen - u64::from(dir_off) - u64::from(dir_len)) as u32;
    let metas = parse_block_dir(cd, dir_buf, slice_kind, nblocks, payload_len)?;
    let keep = filter_blocks(cd, &metas, Some(dir_buf), Some(spec));
    let mut kept_cells = 0u32;
    let mut kept_blocks = 0u32;
    let mut max_blk_cells = 0usize;
    let mut kept = Vec::new();
    for (b, &k) in keep.iter().enumerate() {
        if k {
            let bm = &metas[b];
            kept_cells += bm.ncells;
            kept_blocks += 1;
            max_blk_cells = max_blk_cells.max(bm.ncells as usize);
            kept.push(SoaKeptBlock {
                ncells: bm.ncells,
                block_off: bm.block_off,
                block_len: bm.block_len,
            });
        }
    }
    plan.verdict.blocks_pruned = nblocks - kept_blocks;
    if kept_cells == 0 {
        plan.verdict.pruned_all = true;
    } else if spec.max_stored_work > 0.0 && kept_cells >= 64 {
        let work = f64::from(kept_cells) * spec.cell_work;
        if work >= spec.max_stored_work {
            plan.verdict.budget_exceeded = true;
            plan.verdict.budget_work = work;
            plan.verdict.budget_all_blocks = kept_blocks == nblocks;
        }
    }
    if !plan.verdict.pruned_all && !plan.verdict.budget_exceeded {
        plan.kept_cells = kept_cells as usize;
        plan.max_blk_cells = max_blk_cells;
        plan.kept_blocks = kept;
    }
    Ok(plan)
}

/// Pre-decode O(1) directory & Bloom/seek pruner (`sift_preagg_soa_try_skip`).
pub fn soa_try_skip(
    cd: &PreaggCubeDesc,
    hdr_buf: &[u8],
    wlen: u64,
    spec: &PreaggReadSpec,
) -> Result<SoaSkipVerdict, SiftError> {
    Ok(soa_plan_blocks(cd, hdr_buf, wlen, spec)?.verdict)
}

pub(crate) fn parse_soa_block_hdr(
    slice_kind: u8,
    sp: &mut Span<'_>,
    ctx: &str,
) -> Result<(u32, u32, u32), SiftError> {
    if !slice_is_blocks(slice_kind) {
        return Err(corrupt(format!("invalid soa slice kind in {ctx}")));
    }
    let nblocks = sp
        .read_varint32()
        .ok_or_else(|| corrupt(format!("{ctx} nblocks")))?;
    let total_cells = sp
        .read_varint32()
        .ok_or_else(|| corrupt(format!("{ctx} cells")))?;
    let dir_len = sp
        .read_varint32()
        .ok_or_else(|| corrupt(format!("{ctx} dir_len")))?;
    if nblocks == 0 || total_cells == 0 {
        return Err(corrupt("zero nblocks/total_cells"));
    }
    Ok((nblocks, total_cells, dir_len))
}

pub(crate) type SoaBlockSliceParts<'a> = (u32, u32, &'a [u8], &'a [u8]);

pub(crate) fn split_soa_block_slice<'a>(
    slice_kind: u8,
    sp: &mut Span<'a>,
    ctx: &str,
) -> Result<SoaBlockSliceParts<'a>, SiftError> {
    let (nblocks, total_cells, dir_len) = parse_soa_block_hdr(slice_kind, sp, ctx)?;
    if (dir_len as usize) > sp.remaining() {
        return Err(corrupt(format!("invalid block header in {ctx}")));
    }
    let dir_buf = sp
        .take(dir_len as usize)
        .ok_or_else(|| corrupt(format!("{ctx} dir")))?;
    Ok((nblocks, total_cells, dir_buf, sp.rest()))
}
