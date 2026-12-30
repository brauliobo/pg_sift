//! Safe Rust codecs for `src/col/f2/compact/{lineage.c, transform_draft.c, hybrid_splice.c}`:
//! wire-format lineage validation, concat detection, source-gen permutation matching,
//! dict remap lookup, granule-run coalescing, and hybrid distinct/skip-bitset remapping.

use sift_f2_wire::transform_log::{
    SIFT_XFORM_PART_FOLDED, SIFT_XFORM_RUN_COL_LINEAGE, SIFT_XFORM_RUN_DELTA_FOLDED,
    SIFT_XFORM_RUN_DV_EXCISED, SIFT_XFORM_RUN_EXACT, SiftTransformPart, SiftTransformRun,
};

use crate::digest::{
    CompactLineageDict, CompactLineageGran, CompactLineageHdr, CompactLineageSrc,
    SIFT_CLNG_DICT_IDENTITY, SIFT_CLNG_DICT_REMAPPED, SIFT_CLNG_DICT_UNMAPPED,
    SIFT_CLNG_GRAN_EXACT, SIFT_CLNG_GRANULE_MAP, SIFT_CLNG_SRC_DICT_IDENTITY,
    SIFT_CLNG_WHOLE_PARTS, SIFT_COMPACT_LINEAGE_MAGIC, SIFT_COMPACT_LINEAGE_VERSION,
};

pub(crate) const CLNG_HDR_BYTES: usize = 56;
pub(crate) const CLNG_SRC_BYTES: usize = 40;
pub(crate) const CLNG_GRAN_BYTES: usize = 16;
pub(crate) const CLNG_DICT_BYTES: usize = 16;

use sift_abi::bytes::{u16_at as u16_le, u32_at as u32_le, u64_at as u64_le};

/// Validation outcome for a raw `SEC_COMPACT_LINEAGE` blob.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LineageBlobCheck {
    Unrecognized,
    Truncated,
    InvalidLength,
    DictOutOfRange,
    Valid {
        hdr: CompactLineageHdr,
        sources_off: usize,
        grans_off: usize,
        dicts_off: usize,
        codes_off: usize,
    },
}

/// Validates a raw `SEC_COMPACT_LINEAGE` section buffer (`sift_compact_lineage_read_for_ledger`).
pub fn validate_lineage_blob(blob: &[u8]) -> LineageBlobCheck {
    if blob.len() < CLNG_HDR_BYTES {
        return LineageBlobCheck::Truncated;
    }
    let hdr = CompactLineageHdr {
        magic: u32_le(blob, 0),
        version: u16_le(blob, 4),
        reserved: u16_le(blob, 6),
        flags: u32_le(blob, 8),
        nsources: u32_le(blob, 12),
        ngranules: u32_le(blob, 16),
        ndicts: u32_le(blob, 20),
        ncodes: u32_le(blob, 24),
        pad: u32_le(blob, 28),
        folded_att_bloom: u64_le(blob, 32),
        folded_delta_gen: u64_le(blob, 40),
        out_nrows: u64_le(blob, 48),
    };
    if hdr.magic != SIFT_COMPACT_LINEAGE_MAGIC || hdr.version != SIFT_COMPACT_LINEAGE_VERSION {
        return LineageBlobCheck::Unrecognized;
    }
    let src_bytes = u64::from(hdr.nsources) * (CLNG_SRC_BYTES as u64);
    let gran_bytes = u64::from(hdr.ngranules) * (CLNG_GRAN_BYTES as u64);
    let dict_bytes = u64::from(hdr.ndicts) * (CLNG_DICT_BYTES as u64);
    let code_bytes = u64::from(hdr.ncodes) * 4;
    let need = (CLNG_HDR_BYTES as u64)
        .saturating_add(src_bytes)
        .saturating_add(gran_bytes)
        .saturating_add(dict_bytes)
        .saturating_add(code_bytes);
    if need != blob.len() as u64 || hdr.nsources == 0 || hdr.nsources > i32::MAX as u32 {
        return LineageBlobCheck::InvalidLength;
    }
    let sources_off = CLNG_HDR_BYTES;
    let grans_off = sources_off + src_bytes as usize;
    let dicts_off = grans_off + gran_bytes as usize;
    let codes_off = dicts_off + dict_bytes as usize;
    for i in 0..(hdr.ndicts as usize) {
        let base = dicts_off + i * CLNG_DICT_BYTES;
        let ncodes = u32_le(blob, base + 4);
        let off = u32_le(blob, base + 8);
        if u64::from(off) + u64::from(ncodes) > u64::from(hdr.ncodes) {
            return LineageBlobCheck::DictOutOfRange;
        }
    }
    LineageBlobCheck::Valid {
        hdr,
        sources_off,
        grans_off,
        dicts_off,
        codes_off,
    }
}

/// Checks whether a lineage granule map is an exact sequential concatenation of all
/// source granules (`lineage_gmap_is_concat` in `lineage.c`).
pub fn lineage_gmap_is_concat(
    hdr_flags: u32,
    sources: &[CompactLineageSrc],
    grans: &[CompactLineageGran],
) -> bool {
    if (hdr_flags & SIFT_CLNG_WHOLE_PARTS) == 0
        || (hdr_flags & SIFT_CLNG_GRANULE_MAP) == 0
        || grans.is_empty()
    {
        return false;
    }
    let mut at = 0usize;
    for (i, src) in sources.iter().enumerate() {
        let sg = src.ngranules as usize;
        if sg == 0 || sg > grans.len() - at {
            return false;
        }
        for k in 0..sg {
            let g = &grans[at];
            if (g.flags & SIFT_CLNG_GRAN_EXACT) == 0
                || g.src_idx != i as u32
                || g.src_granule != k as u32
            {
                return false;
            }
            at += 1;
        }
    }
    at == grans.len()
}

/// Outcome of matching `SEC_GRANULE_SOURCE_GENS` against `sources[]`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SourceGenMatch {
    None,
    Concat,
    GranuleMap(Vec<CompactLineageGran>),
}

/// Matches `ggens` (`SEC_GRANULE_SOURCE_GENS`) against `sources`.
pub fn match_lineage_source_gens(
    sources: &[CompactLineageSrc],
    ggens: &[u64],
    part_ngranules: u32,
) -> SourceGenMatch {
    let ns = sources.len();
    if ns == 0 || ggens.len() != ns {
        return SourceGenMatch::None;
    }
    let mut perm = vec![0usize; ns];
    let mut used = vec![false; ns];
    let mut same = true;
    let mut total_g = 0u64;
    for (i, &gg) in ggens.iter().enumerate() {
        let Some(m) = (0..ns).find(|&j| !used[j] && sources[j].src_gen == gg) else {
            return SourceGenMatch::None;
        };
        used[m] = true;
        perm[i] = m;
        same &= m == i;
        total_g = total_g.saturating_add(u64::from(sources[m].ngranules));
    }
    if same {
        return SourceGenMatch::Concat;
    }
    if total_g == u64::from(part_ngranules) && total_g > 0 {
        let mut gmap = Vec::with_capacity(total_g as usize);
        for &si in &perm {
            let sg = sources[si].ngranules;
            for k in 0..sg {
                gmap.push(CompactLineageGran {
                    src_idx: si as u32,
                    src_granule: k,
                    flags: SIFT_CLNG_GRAN_EXACT,
                    reserved: 0,
                });
            }
        }
        return SourceGenMatch::GranuleMap(gmap);
    }
    SourceGenMatch::None
}

/// Result of `lineage_dict_map_lookup` (`sift_compact_lineage_dict_map` in `lineage.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DictMapLookup {
    Identity,
    Unmapped,
    Mapped { off: u32, ncodes: u32 },
}

/// Looks up the dictionary remap entry for `(src_idx, leaf)` in a lineage view.
pub fn lineage_dict_map_lookup(
    hdr_flags: u32,
    sources: &[CompactLineageSrc],
    dicts: &[CompactLineageDict],
    src_idx: u32,
    leaf: u16,
    legacy_join: bool,
) -> DictMapLookup {
    if (hdr_flags & SIFT_CLNG_DICT_IDENTITY) != 0 {
        return DictMapLookup::Identity;
    }
    if let Some(src) = sources.get(src_idx as usize)
        && (src.flags & SIFT_CLNG_SRC_DICT_IDENTITY) != 0
    {
        return DictMapLookup::Identity;
    }
    for d in dicts {
        if u32::from(d.src_idx) == src_idx && d.leaf == leaf {
            if (d.flags & SIFT_CLNG_DICT_UNMAPPED) != 0 {
                return DictMapLookup::Unmapped;
            }
            return DictMapLookup::Mapped {
                off: d.off,
                ncodes: d.ncodes,
            };
        }
    }
    if dicts.is_empty()
        && (hdr_flags & SIFT_CLNG_DICT_IDENTITY) == 0
        && (hdr_flags & SIFT_CLNG_DICT_REMAPPED) != 0
        && !legacy_join
    {
        return DictMapLookup::Unmapped;
    }
    DictMapLookup::Identity
}

// ---------------------------------------------------------------------------
// TransformDraft run coalescing (`transform_draft.c`)
// ---------------------------------------------------------------------------

/// Lightweight descriptor of one hybrid output granule for run coalescing.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct HybridRunGran {
    pub src_part: u32,
    pub src_g: u32,
    pub is_pass: bool,
    pub has_col_lineage: bool,
}

#[inline]
fn run_flags_for(g: &HybridRunGran, src: &SiftTransformPart) -> u32 {
    let mut f = SIFT_XFORM_RUN_EXACT;
    if g.has_col_lineage {
        f |= SIFT_XFORM_RUN_COL_LINEAGE;
    }
    if !g.is_pass {
        if src.ndead > 0 && !g.has_col_lineage {
            f |= SIFT_XFORM_RUN_DV_EXCISED;
        }
        if (src.flags & SIFT_XFORM_PART_FOLDED) != 0 {
            f |= SIFT_XFORM_RUN_DELTA_FOLDED;
        }
    }
    f
}

/// Coalesces contiguous mapped output granules into `SiftTransformRun` records.
pub fn coalesce_granule_runs(
    grans: &[HybridRunGran],
    srcs: &[SiftTransformPart],
    pass_only: bool,
) -> Vec<SiftTransformRun> {
    let mut runs = Vec::new();
    let ng = grans.len();
    let mut g = 0usize;
    while g != ng {
        if pass_only && !grans[g].is_pass && !grans[g].has_col_lineage {
            g += 1;
            continue;
        }
        let si = grans[g].src_part;
        let sg = grans[g].src_g;
        let Some(src) = srcs.get(si as usize) else {
            g += 1;
            continue;
        };
        let rflags = run_flags_for(&grans[g], src);
        let mut cnt = 1u32;
        while g + (cnt as usize) < ng {
            let nxt = &grans[g + (cnt as usize)];
            if (pass_only && !nxt.is_pass && !nxt.has_col_lineage)
                || nxt.src_part != si
                || nxt.src_g != sg + cnt
                || run_flags_for(nxt, src) != rflags
            {
                break;
            }
            cnt += 1;
        }
        runs.push(SiftTransformRun {
            src_idx: si,
            src_first: sg,
            dst_idx: 0,
            dst_first: g as u32,
            count: cnt,
            flags: rflags,
        });
        g += cnt as usize;
    }
    runs
}

/// Builds whole-source concatenation runs when output granule count equals sum of sources.
pub fn build_concat_runs(
    srcs: &[SiftTransformPart],
    out_ngranules: u32,
) -> Option<Vec<SiftTransformRun>> {
    let total: u64 = srcs.iter().map(|s| u64::from(s.ngranules)).sum();
    if total != u64::from(out_ngranules) {
        return None;
    }
    let mut out_g = 0u32;
    let mut runs = Vec::with_capacity(srcs.len());
    for (i, s) in srcs.iter().enumerate() {
        runs.push(SiftTransformRun {
            src_idx: i as u32,
            src_first: 0,
            dst_idx: 0,
            dst_first: out_g,
            count: s.ngranules,
            flags: SIFT_XFORM_RUN_EXACT,
        });
        out_g += s.ngranules;
    }
    Some(runs)
}

// ---------------------------------------------------------------------------
// Hybrid distinct-set & skip-bitset remapping (`hybrid_splice.c`)
// ---------------------------------------------------------------------------

/// Result of remapping a preagg distinct bitmap through a union dictionary map.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemappedDist {
    U32List(Vec<u8>),
    DictBitmap(Vec<u8>),
    Overflow,
}

/// Remaps and sorts a raw little-endian `u32` list (`SIFT_PDIST_U32_LIST`).
pub fn remap_distinct_u32_list(raw: &[u8], code_map: &[u32]) -> Option<Vec<u8>> {
    if !raw.len().is_multiple_of(4) {
        return None;
    }
    let mut vals = Vec::with_capacity(raw.len() / 4);
    for ch in raw.chunks_exact(4) {
        let code = u32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]);
        let &mapped = code_map.get(code as usize)?;
        vals.push(mapped);
    }
    vals.sort_unstable();
    let mut out = Vec::with_capacity(raw.len());
    for v in vals {
        out.extend_from_slice(&v.to_le_bytes());
    }
    Some(out)
}

/// Remaps a byte-granular distinct dictionary bitmap (`SIFT_PDIST_DICT_BM`).
pub fn remap_distinct_bitmap(
    bm: &[u8],
    code_map: &[u32],
    list_max: usize,
    bm_max_bits: u32,
) -> Option<RemappedDist> {
    let mut codes = Vec::new();
    let mut max_code = 0u32;
    for (b, &byte) in bm.iter().enumerate() {
        let mut bits = byte;
        while bits != 0 {
            let tz = bits.trailing_zeros();
            let src_code = (b as u32) * 8 + tz;
            let &mapped = code_map.get(src_code as usize)?;
            codes.push(mapped);
            max_code = max_code.max(mapped);
            bits &= bits - 1;
        }
    }
    if codes.len() <= list_max {
        codes.sort_unstable();
        let mut out = Vec::with_capacity(codes.len() * 4);
        for v in codes {
            out.extend_from_slice(&v.to_le_bytes());
        }
        return Some(RemappedDist::U32List(out));
    }
    if max_code < bm_max_bits {
        let nbytes = (max_code as usize) / 8 + 1;
        let mut nbm = vec![0u8; nbytes];
        for v in codes {
            nbm[(v >> 3) as usize] |= 1u8 << (v & 7);
        }
        return Some(RemappedDist::DictBitmap(nbm));
    }
    Some(RemappedDist::Overflow)
}

/// Remaps a 64-bit word skip-index dictionary bitset (`remap_dict_bits` in `hybrid_splice.c`).
pub fn remap_skip_dict_bitset(pay: &[u8], code_map: &[u32], nwords: usize) -> Option<Vec<u8>> {
    let mut words = vec![0u64; nwords];
    for (w, ch) in pay.chunks_exact(8).enumerate() {
        let mut bits = u64::from_le_bytes([ch[0], ch[1], ch[2], ch[3], ch[4], ch[5], ch[6], ch[7]]);
        while bits != 0 {
            let code = (w as u32) * 64 + bits.trailing_zeros();
            let &to = code_map.get(code as usize)?;
            let dst_w = (to >> 6) as usize;
            if dst_w >= nwords {
                return None;
            }
            words[dst_w] |= 1u64 << (to & 63);
            bits &= bits - 1;
        }
    }
    let mut out = Vec::with_capacity(nwords * 8);
    for w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
    Some(out)
}
