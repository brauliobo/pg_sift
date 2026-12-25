//! Format 2.5 `SiftScopePlanSynopsis` (`SPSY` v1, bit 61) builder, Block 0
//! tail applier/reader, and `SiblingPreaggBridge` (`sibling_preagg.c`) matching
//! `src/col/f2/scope/{plan_synopsis.h,plan_synopsis.c,sibling_preagg.h,sibling_preagg.c}`.

use sift_f2_cube::shape::{SIFT_SLA_BINS, SIFT_SLA_FLOAT, SiftScopeLeafAgg, SiftScopeShape};
use sift_f2_preagg::wire::PreaggMeasure;
use sift_f2_wire::caps::{
    SIFT_F2_FMT_2_4, SIFT_F25_SCOPE_SYNOPSIS, SiftDerivedLinkHeader, SiftMetaCommon,
};
use sift_f2_wire::page::{BLCKSZ, PageReader, PageWriter, SIFT_PAGE_DATA_OFFSET};
use sift_f2_wire::synopses::{
    SIFT_SCOPE_LAYOUT_DIMS, SIFT_SCOPE_LAYOUT_ROLLUPS, SIFT_SCOPE_SYNOPSIS_MAGIC,
    SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS, SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS,
    SIFT_SCOPE_SYNOPSIS_VERSION, SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SSYN_CLUSTERED,
    SIFT_SSYN_HAS_BASE_BINS, SIFT_SSYN_HAS_DSETS, SIFT_SSYN_HAS_EM_DAY_MASKS,
    SIFT_SSYN_HAS_ENTITY_MONTH, SIFT_SSYN_HAS_LAYOUT, SIFT_SSYN_HAS_LIST_CUBE,
    SIFT_SSYN_HAS_LIST_MEAS, SIFT_SSYN_HAS_MAP_MEAS, SIFT_SSYN_HAS_SUMMARY, SIFT_SSYN_MULTI_TOPK,
    SiftScopeLayoutRollup, SiftScopePlanSynopsis, SiftScopePlanSynopsisHdr,
    SiftScopePlanSynopsisKey, SiftScopeStampImage, scope_synopsis_bloom_add,
};
use sift_host::SiftError;

use crate::{corrupt, le};

/// Per-key statistics fed into [`build_plan_synopsis`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PlanSynopsisKeyStats {
    pub scope_key: i64,
    pub row_count: u64,
    pub granule_count: u32,
    pub member_count: u32,
    pub has_time: bool,
    pub time_min: i64,
    pub time_max: i64,
}

/// Optional layout descriptor mirrored into `SPSY` for zero-open planner cost decisions.
#[derive(Clone, Debug, Default)]
pub struct PlanSynopsisLayout {
    pub has_entity_month: bool,
    pub has_em_day_masks: bool,
    pub has_dsets: bool,
    pub has_map_meas: bool,
    pub has_list_meas: bool,
    pub has_list_cube: bool,
    pub clustered: bool,
    pub topk: u16,
    pub time_leaf: i16,
    pub ring_leaves: Vec<i16>,
    pub dim_leaves: Vec<(i16, u8)>,
    pub rollups: Vec<SiftScopeLayoutRollup>,
    pub base_bin_meas: u32,
    pub base_bin_cut: [[f64; 2]; SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS],
}

/// Complete input for building a Format 2.5 `SPSY` v1 Block 0 tail synopsis.
#[derive(Clone, Debug, Default)]
pub struct PlanSynopsisInput {
    pub derived_link_gen: u64,
    pub derived_link_blk: u32,
    pub nderived_links: u32,
    pub link_hdr: SiftDerivedLinkHeader,
    pub summary_gen: u64,
    pub covered_base_rows: u64,
    pub schema_hash: u64,
    pub total_granules: u64,
    pub njournals: u8,
    pub stamps: [SiftScopeStampImage; 3],
    pub layout: PlanSynopsisLayout,
    pub keys: Vec<PlanSynopsisKeyStats>,
}

/// Builds a Format 2.5 [`SiftScopePlanSynopsis`] (`SPSY` v1) matching
/// `sift_scope_plan_synopsis_build`:
/// - Populates 512-bit key Bloom over all `keys`
/// - Selects top-64 heaviest keys by `row_count` (tie-break by `scope_key` asc),
///   then sorts `top_keys` ascending by `scope_key` for O(log N) binary search
/// - Computes `median_key_rows` and `p90_key_rows` from up to 1024 deterministic samples.
pub fn build_plan_synopsis(input: &PlanSynopsisInput) -> SiftScopePlanSynopsis {
    let mut hdr = SiftScopePlanSynopsisHdr {
        magic: SIFT_SCOPE_SYNOPSIS_MAGIC,
        version: SIFT_SCOPE_SYNOPSIS_VERSION,
        ntop_keys: 0,
        flags: SIFT_SSYN_HAS_SUMMARY,
        crc32c: 0,
        derived_link_gen: input.derived_link_gen,
        derived_link_blk: input.derived_link_blk,
        nderived_links: input.nderived_links,
        link_hdr: input.link_hdr,
        summary_gen: input.summary_gen,
        covered_base_rows: input.covered_base_rows,
        schema_hash: input.schema_hash,
        total_granules: input.total_granules,
        total_keys: input.keys.len() as u64,
        median_key_rows: 0,
        p90_key_rows: 0,
        key_min: 0,
        key_max: 0,
        day_min: 0,
        day_max: 0,
        stamps: input.stamps,
        key_bloom: [0u64; 8],
        ndims: 0,
        nrollups: 0,
        nrings: 0,
        njournals: input.njournals.min(3),
        topk: input.layout.topk,
        time_leaf: input.layout.time_leaf,
        ring_leaf: [-1; 3],
        pad0: 0,
        dim_leaf: [-1; SIFT_SCOPE_LAYOUT_DIMS],
        dim_kind: [0; SIFT_SCOPE_LAYOUT_DIMS],
        rollups: [SiftScopeLayoutRollup::default(); SIFT_SCOPE_LAYOUT_ROLLUPS],
        base_bin_meas: 0,
        pad1: 0,
        base_bin_cut: [[0.0; 2]; SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS],
    };

    if input.layout.has_entity_month {
        hdr.flags |= SIFT_SSYN_HAS_ENTITY_MONTH;
        if input.layout.has_em_day_masks {
            hdr.flags |= SIFT_SSYN_HAS_EM_DAY_MASKS;
        }
    }
    if input.layout.has_dsets {
        hdr.flags |= SIFT_SSYN_HAS_DSETS;
    }
    if input.layout.has_map_meas {
        hdr.flags |= SIFT_SSYN_HAS_MAP_MEAS;
    }
    if input.layout.has_list_meas {
        hdr.flags |= SIFT_SSYN_HAS_LIST_MEAS;
    }
    if input.layout.has_list_cube {
        hdr.flags |= SIFT_SSYN_HAS_LIST_CUBE;
    }
    if input.layout.base_bin_meas != 0 {
        hdr.flags |= SIFT_SSYN_HAS_BASE_BINS;
        hdr.base_bin_meas = input.layout.base_bin_meas;
        hdr.base_bin_cut = input.layout.base_bin_cut;
    }
    if input.layout.clustered {
        hdr.flags |= SIFT_SSYN_CLUSTERED;
    }

    if input.layout.time_leaf >= 0 {
        let total_rings =
            (1 + input.layout.ring_leaves.len()).min(usize::from(SIFT_SCOPE_TOPK_RINGS_CAP)) as u8;
        hdr.nrings = total_rings;
        if total_rings > 1 {
            hdr.flags |= SIFT_SSYN_MULTI_TOPK;
            for (q, &leaf) in input.layout.ring_leaves.iter().take(3).enumerate() {
                hdr.ring_leaf[q] = leaf;
            }
        }
    }

    let layout_ok = !input.layout.has_map_meas
        && !input.layout.has_list_cube
        && input.layout.dim_leaves.len() <= SIFT_SCOPE_LAYOUT_DIMS
        && input.layout.rollups.len() <= SIFT_SCOPE_LAYOUT_ROLLUPS
        && input.layout.dim_leaves.iter().all(|&(leaf, _)| leaf >= 0);
    if layout_ok {
        hdr.ndims = input.layout.dim_leaves.len() as u8;
        for (d, &(leaf, kind)) in input.layout.dim_leaves.iter().enumerate() {
            hdr.dim_leaf[d] = leaf;
            hdr.dim_kind[d] = kind;
        }
        hdr.nrollups = input.layout.rollups.len() as u8;
        for (r, &ru) in input.layout.rollups.iter().enumerate() {
            hdr.rollups[r] = ru;
        }
        hdr.flags |= SIFT_SSYN_HAS_LAYOUT;
    }

    let mut top_keys: Vec<SiftScopePlanSynopsisKey> = Vec::new();
    if !input.keys.is_empty() {
        let nkeys = input.keys.len();
        let sample_n = nkeys.min(1024);
        let mut samples = Vec::with_capacity(sample_n);
        let mut kmin = i64::MAX;
        let mut kmax = i64::MIN;
        let mut tmin = i64::MAX;
        let mut tmax = i64::MIN;
        let mut has_time = false;

        for (i, k) in input.keys.iter().enumerate() {
            scope_synopsis_bloom_add(&mut hdr.key_bloom, k.scope_key);
            kmin = kmin.min(k.scope_key);
            kmax = kmax.max(k.scope_key);
            if k.row_count > 0 && k.has_time && k.time_min <= k.time_max {
                if !has_time || k.time_min < tmin {
                    tmin = k.time_min;
                }
                if !has_time || k.time_max > tmax {
                    tmax = k.time_max;
                }
                has_time = true;
            }
            if (nkeys <= sample_n || (i * sample_n) % nkeys < sample_n) && samples.len() < sample_n
            {
                samples.push(k.row_count);
            }
            let cand = SiftScopePlanSynopsisKey {
                scope_key: k.scope_key,
                row_count: k.row_count,
                granule_count: k.granule_count,
                member_count: k.member_count,
            };
            if top_keys.len() < SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS {
                top_keys.push(cand);
                top_keys.sort_by(|a, b| {
                    b.row_count
                        .cmp(&a.row_count)
                        .then_with(|| a.scope_key.cmp(&b.scope_key))
                });
            } else if let Some(last) = top_keys.last()
                && (cand.row_count > last.row_count
                    || (cand.row_count == last.row_count && cand.scope_key < last.scope_key))
            {
                let last_idx = top_keys.len() - 1;
                top_keys[last_idx] = cand;
                top_keys.sort_by(|a, b| {
                    b.row_count
                        .cmp(&a.row_count)
                        .then_with(|| a.scope_key.cmp(&b.scope_key))
                });
            }
        }
        hdr.key_min = if kmin <= kmax { kmin } else { 0 };
        hdr.key_max = if kmin <= kmax { kmax } else { 0 };
        if has_time {
            hdr.day_min = tmin;
            hdr.day_max = tmax;
        }
        if !samples.is_empty() {
            samples.sort_unstable();
            hdr.median_key_rows = samples[samples.len() / 2];
            hdr.p90_key_rows = samples[(samples.len() * 9) / 10];
        }
        top_keys.sort_by_key(|k| k.scope_key);
        hdr.ntop_keys = top_keys.len() as u16;
    }

    SiftScopePlanSynopsis { hdr, top_keys }
}

/// Applies (or strips, when `syn = None`) an `SPSY` v1 synopsis onto a Format 2
/// Block 0 metapage tail starting at `meta_base_size`, updating `compat_flags`
/// bit 61 (`SIFT_F25_SCOPE_SYNOPSIS`) and re-sealing the Block 0 metapage CRC32C.
pub fn apply_synopsis_to_block0(
    page: &mut [u8; BLCKSZ],
    meta_base_size: usize,
    syn: Option<&SiftScopePlanSynopsis>,
) -> Result<(), SiftError> {
    let common = SiftMetaCommon::decode(&page[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + 32])?;
    if common.format_minor < SIFT_F2_FMT_2_4 && syn.is_some() {
        return Err(SiftError::InvalidParam {
            msg: "SPSY synopsis requires format_minor >= 2.4".to_owned(),
        });
    }
    let mut compat = common.compat_flags;
    let mut pw = PageWriter::from_existing(page)?;

    match syn {
        Some(s) => {
            let encoded = s.encode()?;
            compat |= SIFT_F25_SCOPE_SYNOPSIS;
            pw.write_payload_at(16, &compat.to_le_bytes())?;
            pw.write_payload_at(meta_base_size, &encoded)?;
            pw.seal_meta(meta_base_size + encoded.len())?;
        }
        None => {
            compat &= !SIFT_F25_SCOPE_SYNOPSIS;
            pw.write_payload_at(16, &compat.to_le_bytes())?;
            pw.seal_meta(meta_base_size)?;
        }
    }
    Ok(())
}

/// Reads and validates an `SPSY` v1 synopsis from a Block 0 metapage tail,
/// verifying metapage CRC32C, bit 61, derived link anchor tuple, and `SPSY` CRC32C.
pub fn read_synopsis_from_block0(
    page: &[u8; BLCKSZ],
    meta_base_size: usize,
    derived_link_gen: u64,
    derived_link_blk: u32,
    nderived_links: u32,
) -> Result<Option<SiftScopePlanSynopsis>, SiftError> {
    let pr = PageReader::open(page)?;
    let pay = pr.payload();
    if pay.len() < 32 {
        return Err(corrupt("truncated Block 0 metapage payload"));
    }
    let common = SiftMetaCommon::decode(&pay[..32])?;
    if usize::from(common.struct_size) != pay.len() {
        return Err(corrupt("Block 0 metapage struct_size mismatch"));
    }
    let expected_crc = sift_f2_wire::page::crc32c(&pay[16..]);
    if expected_crc != common.crc32c {
        return Err(corrupt("Block 0 metapage CRC32C mismatch"));
    }
    if (common.compat_flags & SIFT_F25_SCOPE_SYNOPSIS) == 0 || pay.len() <= meta_base_size {
        return Ok(None);
    }
    let tail = &pay[meta_base_size..];
    let syn = SiftScopePlanSynopsis::decode(
        tail,
        common.compat_flags,
        derived_link_gen,
        derived_link_blk,
        nderived_links,
    )?;
    Ok(Some(syn))
}

// ---------------------------------------------------------------------------
// SiblingPreaggBridge (`sibling_preagg.h` / `sibling_preagg.c`)
// ---------------------------------------------------------------------------

/// Converts sibling `PAG2` preaggregate measures (`PreaggMeasure`) into
/// `sift-f2-cube` [`SiftScopeLeafAgg`] leaves (`sift_f2s_preagg_measures_to_leaves`).
#[derive(Debug, Default)]
pub struct SiblingPreaggBridge;

impl SiblingPreaggBridge {
    /// Translates `preagg_measures` into `shape.nmeas` scope leaf aggregates using
    /// `meas_map[scope_meas_idx] = Some(preagg_meas_idx)`.
    pub fn measures_to_leaves(
        preagg_measures: &[PreaggMeasure],
        row_count: u64,
        meas_map: &[Option<usize>],
        shape: &SiftScopeShape,
        extra_zflags: u16,
    ) -> Result<Vec<SiftScopeLeafAgg>, SiftError> {
        shape.validate()?;
        let nmeas = usize::from(shape.nmeas);
        let mut leaves = vec![SiftScopeLeafAgg::default(); nmeas];
        for (m, leaf) in leaves.iter_mut().enumerate() {
            let Some(Some(pm_idx)) = meas_map.get(m).copied() else {
                leaf.nnull = row_count;
                leaf.zflags = shape.leaf_flags(m as u32) | extra_zflags;
                continue;
            };
            let pm = preagg_measures
                .get(pm_idx)
                .ok_or_else(|| SiftError::InvalidParam {
                    msg: format!("sibling preagg measure index {pm_idx} out of range"),
                })?;
            let nnull = row_count.saturating_sub(pm.count_nonnull);
            let mut zflags = shape.leaf_flags(m as u32) | extra_zflags;
            if pm.is_float() {
                zflags |= SIFT_SLA_FLOAT;
                leaf.sum_f = pm.sum_hi_f() + f64::from_bits(pm.words[1]);
                leaf.min = pm.words[2] as i64;
                leaf.max = pm.words[3] as i64;
            } else {
                leaf.sum = pm.sum_i128();
                leaf.min = pm.min_i();
                leaf.max = pm.max_i();
            }
            leaf.nnull = nnull;
            leaf.zflags = zflags & !SIFT_SLA_BINS;
            if pm.count_nonnull > 0 {
                let min_cnt = (pm.flags >> 8) & 0x0FFF;
                let max_cnt = (pm.flags >> 20) & 0x0FFF;
                leaf.min_cnt = min_cnt.max(1);
                leaf.max_cnt = max_cnt.max(1);
            }
        }
        Ok(leaves)
    }

    /// Reads an optional `u32` block tag helper (kept for future preagg sibling validation).
    #[inline]
    pub fn check_pag2_magic(bytes: &[u8]) -> bool {
        bytes.len() >= 4 && le::u32_at(bytes, 0) == sift_f2_preagg::SIFT_PREAGG_MAGIC
    }
}
