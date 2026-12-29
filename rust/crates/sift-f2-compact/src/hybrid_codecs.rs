//! Safe Rust hybrid compaction dictionary union, section splicing (`SEC_KEY_MARKS`,
//! `SEC_COL_STATS`), granule codec-compat checking, class-item sorting, and transform-log
//! prune compaction (`src/col/f2/compact/{hybrid_dict.c, hybrid_splice.c, hybrid.c, transform_log_gc.c}`).

use std::collections::HashSet;
use std::hash::{BuildHasherDefault, Hasher};

use crate::xform_wire::OutIdxEntry;

#[derive(Default)]
struct FxHasher {
    hash: u64,
}

impl FxHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let w = u64::from_ne_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            self.add(w);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let w = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            self.add(u64::from(w));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let w = u16::from_ne_bytes([bytes[0], bytes[1]]);
            self.add(u64::from(w));
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add(u64::from(b));
        }
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
}

type FxHashSet<T> = HashSet<T, BuildHasherDefault<FxHasher>>;

pub(crate) const SIFT_ENC_MASK: u16 = 0x00FF;
pub const SIFT_ENC_PART_DICT: u16 = 0x0200;
pub const SIFT_CENC_INT_FOR: u16 = 2;
pub(crate) const SIFT_CENC_INT_DELTA: u16 = 3;
pub(crate) const SIFT_CENC_INT_CONST: u16 = 4;
pub const SIFT_CENC_DICT_CODE: u16 = 5;
pub(crate) const SIFT_CENC_STR_INLINE: u16 = 6;
pub(crate) const SIFT_CENC_ALL_NULL: u16 = 9;
pub(crate) const SIFT_CENC_BOOL_BITS: u16 = 10;
pub(crate) const SIFT_CENC_RLE: u16 = 15;
pub(crate) const SIFT_CENC_STR_VIEW: u16 = 18;
pub(crate) const SIFT_CENC_STR_FSST: u16 = 21;
pub const SIFT_CENC_STR_BLOCK: u16 = 22;

pub(crate) const SIFT_KEY_MARKS_MAGIC: u32 = 0x4B4D_524B;
pub(crate) const SIFT_KEY_MARKS_VERSION: u16 = 1;
pub(crate) const SIFT_KEY_MARKS_HAS_HI: u32 = 1;
pub(crate) const SIFT_KEY_MARKS_EXACT: u32 = 2;

pub(crate) const SIFT_COL_STATS_MAGIC: u32 = 0x4154_5343;
pub(crate) const SIFT_COL_STATS_VERSION: u16 = 1;
pub(crate) const SIFT_COLSTATS_HAS_NULLS: u32 = 1;
pub(crate) const SIFT_COLSTAT_ALL_NULL: u16 = 1 << 0;
pub(crate) const SIFT_COLSTAT_NDV_EXACT: u16 = 1 << 1;

/// Outcome of building the union string dictionary for one column (`build_dict_for_col`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UnionDictOutcome {
    /// Failed hard constraint (cardinality exceeded cap when pass-through or preagg requires it).
    Reject,
    /// No dictionary needed or cap exceeded without hard requirement; proceed without part dict.
    Skip,
    /// Built sorted union dictionary arena + per-pass-part code remap tables.
    Built {
        arena: Vec<u8>,
        offsets: Vec<u32>,
        lens: Vec<u32>,
        part_maps: Vec<Option<(Vec<u32>, bool)>>,
    },
}

/// Error when an input part's dictionary is not sorted in ascending byte order.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct UnsortedInputDict {
    pub part_idx: usize,
}

/// Builds the bytewise-sorted union dictionary and per-part code maps (`build_dict_for_col`).
pub fn build_union_str_dict<'a>(
    part_dicts: &[Option<Vec<&'a [u8]>>],
    rew_strings: &[&'a [u8]],
    part_has_pass: &[bool],
    dmax: usize,
    need_pass_dict: bool,
    need_codes: bool,
) -> Result<UnionDictOutcome, UnsortedInputDict> {
    let any_in = part_dicts.iter().any(|d| d.is_some());
    if !any_in && !need_pass_dict {
        return Ok(UnionDictOutcome::Skip);
    }
    let init_cap = part_dicts
        .iter()
        .flatten()
        .map(Vec::len)
        .max()
        .unwrap_or(0)
        .min(dmax.saturating_add(1));
    let mut seen: FxHashSet<&'a [u8]> = FxHashSet::default();
    if init_cap > 0 {
        seen.reserve(init_cap);
    }
    let mut overflow = false;
    'first: for pd in part_dicts.iter().flatten() {
        for &s in pd {
            if seen.insert(s) && seen.len() > dmax {
                overflow = true;
                break 'first;
            }
        }
    }
    if !overflow {
        for &s in rew_strings {
            if seen.insert(s) && seen.len() > dmax {
                overflow = true;
                break;
            }
        }
    }
    if !overflow && seen.is_empty() {
        return Ok(UnionDictOutcome::Skip);
    }
    if overflow && need_pass_dict && !need_codes {
        seen.clear();
        overflow = false;
        'fallback: for (p, pd) in part_dicts.iter().enumerate() {
            if part_has_pass.get(p).copied().unwrap_or(false)
                && let Some(strings) = pd
            {
                for &s in strings {
                    if seen.insert(s) && seen.len() > dmax {
                        overflow = true;
                        break 'fallback;
                    }
                }
            }
        }
    }
    if overflow {
        return Ok(if need_pass_dict {
            UnionDictOutcome::Reject
        } else {
            UnionDictOutcome::Skip
        });
    }
    let mut all: Vec<&'a [u8]> = seen.into_iter().collect();
    all.sort_unstable();
    let total_bytes: usize = all.iter().map(|s| s.len()).sum();
    let mut arena = Vec::with_capacity(total_bytes);
    let mut offsets = Vec::with_capacity(all.len());
    let mut lens = Vec::with_capacity(all.len());
    for s in &all {
        offsets.push(arena.len() as u32);
        lens.push(s.len() as u32);
        arena.extend_from_slice(s);
    }
    let mut part_maps = Vec::with_capacity(part_dicts.len());
    for (p, pd) in part_dicts.iter().enumerate() {
        if !part_has_pass.get(p).copied().unwrap_or(false) {
            part_maps.push(None);
            continue;
        }
        let Some(strings) = pd else {
            part_maps.push(None);
            continue;
        };
        let mut map = Vec::with_capacity(strings.len());
        let mut ident = true;
        let mut j = 0usize;
        for (i, &key) in strings.iter().enumerate() {
            while j < all.len() && all[j] < key {
                j += 1;
            }
            if j == all.len() || all[j] != key {
                return Err(UnsortedInputDict { part_idx: p });
            }
            map.push(j as u32);
            if j != i {
                ident = false;
            }
            j += 1;
        }
        part_maps.push(Some((map, ident)));
    }
    Ok(UnionDictOutcome::Built {
        arena,
        offsets,
        lens,
        part_maps,
    })
}

/// Checks whether any column chunk of a granule conflicts with `codec_diff`
/// (`sift_hybrid_granule_codec_bad` in `hybrid_dict.c`).
pub fn hyb_granule_codec_bad(encs: &[u16], nnonnull: &[u32], codec_diff: &[u8]) -> bool {
    let n = encs.len().min(nnonnull.len()).min(codec_diff.len());
    for c in 0..n {
        let enc = encs[c];
        let base = enc & SIFT_ENC_MASK;
        let diff = codec_diff[c];
        if (diff & 1) != 0
            && (enc & SIFT_ENC_PART_DICT) != 0
            && (base == SIFT_CENC_STR_BLOCK || base == SIFT_CENC_STR_FSST)
        {
            return true;
        }
        if (diff & 2) != 0 && (enc & SIFT_ENC_PART_DICT) != 0 && base == SIFT_CENC_DICT_CODE {
            return true;
        }
        if (diff & 4) != 0 && nnonnull[c] > 0 {
            return true;
        }
    }
    false
}

/// Assembles a `SEC_KEY_MARKS` section (`sift_hybrid_splice_marks` in `hybrid_splice.c`).
pub fn splice_key_marks_bytes(
    nkey_cols: u8,
    key_bytes: u8,
    lo_keys: &[[u8; 40]],
    hi_keys: &[[u8; 40]],
    exact: bool,
) -> Option<Vec<u8>> {
    let ng = lo_keys.len();
    if ng < 2 || hi_keys.len() != ng {
        return None;
    }
    let kb = usize::from(key_bytes);
    let flags = SIFT_KEY_MARKS_HAS_HI | if exact { SIFT_KEY_MARKS_EXACT } else { 0 };
    let total = 16 + ng * kb * 2;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&SIFT_KEY_MARKS_MAGIC.to_le_bytes());
    out.extend_from_slice(&SIFT_KEY_MARKS_VERSION.to_le_bytes());
    out.push(nkey_cols);
    out.push(key_bytes);
    out.extend_from_slice(&(ng as u32).to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    for g in 0..ng {
        out.extend_from_slice(&lo_keys[g][..kb]);
        out.extend_from_slice(&hi_keys[g][..kb]);
    }
    Some(out)
}

/// Maps a granule chunk encoding to its 5-bucket codec class (`hyb_codec_class`).
#[inline]
pub(crate) const fn hyb_codec_class(enc: u16) -> usize {
    match enc & SIFT_ENC_MASK {
        SIFT_CENC_INT_CONST | SIFT_CENC_ALL_NULL => 0,
        SIFT_CENC_INT_FOR | SIFT_CENC_INT_DELTA => 1,
        SIFT_CENC_BOOL_BITS | SIFT_CENC_RLE => 2,
        SIFT_CENC_STR_INLINE | SIFT_CENC_STR_VIEW => 3,
        _ => 4,
    }
}

/// Per-column dominant-encoding tracker (`HybEncBytes[16]` in `hybrid_splice.c`).
#[derive(Clone, Debug, Default)]
pub(crate) struct HybEncTable {
    entries: [(u16, u64); 16],
    len: usize,
}

impl HybEncTable {
    pub fn add(&mut self, enc: u16, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let mut lightest = 0usize;
        for i in 0..self.len {
            if self.entries[i].0 == enc {
                self.entries[i].1 = self.entries[i].1.saturating_add(bytes);
                return;
            }
            if self.entries[i].1 < self.entries[lightest].1 {
                lightest = i;
            }
        }
        if self.len < 16 {
            self.entries[self.len] = (enc, bytes);
            self.len += 1;
        } else {
            self.entries[lightest] = (enc, self.entries[lightest].1.saturating_add(bytes));
        }
    }

    pub(crate) fn best(&self) -> u16 {
        if self.len == 0 {
            return 0;
        }
        let mut best = 0usize;
        for i in 1..self.len {
            if self.entries[i].1 > self.entries[best].1 {
                best = i;
            }
        }
        self.entries[best].0
    }
}

/// Input per-part column stat summary for proportional scaling in `SEC_COL_STATS` splicing.
#[derive(Copy, Clone, Debug, Default)]
pub struct PassPartColStat {
    pub total_bytes: u64,
    pub est_ndv: u32,
    pub dominant_enc: u16,
    pub chunks: [u32; 5],
}

/// Stateful `SEC_COL_STATS` accumulator & serializer (`sift_hybrid_splice_col_stats`).
#[derive(Clone, Debug)]
pub struct HybColStatsBuilder {
    ncols: usize,
    ngranules: u32,
    total_rows: u64,
    nulls: Vec<u64>,
    bytes: Vec<u64>,
    ndv: Vec<u32>,
    chunks: Vec<[u32; 5]>,
    encs: Vec<HybEncTable>,
}

impl HybColStatsBuilder {
    pub fn new(ncols: usize, ngranules: u32) -> Self {
        Self {
            ncols,
            ngranules,
            total_rows: 0,
            nulls: vec![0; ncols],
            bytes: vec![0; ncols],
            ndv: vec![0; ncols],
            chunks: vec![[0; 5]; ncols],
            encs: vec![HybEncTable::default(); ncols],
        }
    }

    #[inline]
    pub fn add_rows(&mut self, nrows: u64) {
        self.total_rows = self.total_rows.saturating_add(nrows);
    }

    #[inline]
    pub fn add_pass_nulls(&mut self, col: usize, nnull: u64) {
        if col < self.ncols {
            self.nulls[col] = self.nulls[col].saturating_add(nnull);
        }
    }

    #[inline]
    pub fn add_rew_chunk(&mut self, col: usize, nnull: u64, len: u64, enc: u16) {
        if col < self.ncols {
            self.nulls[col] = self.nulls[col].saturating_add(nnull);
            self.bytes[col] = self.bytes[col].saturating_add(len);
            self.chunks[col][hyb_codec_class(enc)] += 1;
            self.encs[col].add(enc & SIFT_ENC_MASK, len);
        }
    }

    /// Merges proportionally scaled stats from one input part contributing `pass_g` of `in_ng`.
    pub fn merge_pass_part_col(
        &mut self,
        col: usize,
        st: &PassPartColStat,
        pass_g: u32,
        in_ng: u32,
    ) {
        if col >= self.ncols || pass_g == 0 || in_ng == 0 {
            return;
        }
        let pg = u64::from(pass_g);
        let ing = u64::from(in_ng);
        if st.total_bytes > 0 {
            let q = st.total_bytes / ing;
            let r = st.total_bytes % ing;
            let sb = (q.saturating_mul(pg) + (r.saturating_mul(pg)) / ing).max(1);
            self.bytes[col] = self.bytes[col].saturating_add(sb);
            self.encs[col].add(st.dominant_enc, sb);
        }
        let total: u64 = st.chunks.iter().map(|&c| u64::from(c)).sum();
        if total > 0 {
            let mut carry = 0u64;
            for k in 0..5 {
                let scaled = u64::from(st.chunks[k]).saturating_mul(pg);
                carry += scaled % total;
                self.chunks[col][k] =
                    self.chunks[col][k].saturating_add((scaled / total + carry / total) as u32);
                carry %= total;
            }
        }
        self.ndv[col] = self.ndv[col].max(st.est_ndv);
    }

    #[inline]
    pub fn raise_ndv(&mut self, col: usize, est: u64) {
        if col < self.ncols {
            let clamped = est.min(u64::from(u32::MAX)) as u32;
            self.ndv[col] = self.ndv[col].max(clamped);
        }
    }

    /// Serializes `SiftColStatsHdr` + `ncols * SiftPartColStat` + `ncols * u64` nulls.
    pub fn finish(&self, exact_dict_n: &[Option<u32>]) -> Vec<u8> {
        let size = 16 + self.ncols * 40 + self.ncols * 8;
        let mut out = Vec::with_capacity(size);
        out.extend_from_slice(&SIFT_COL_STATS_MAGIC.to_le_bytes());
        out.extend_from_slice(&SIFT_COL_STATS_VERSION.to_le_bytes());
        out.extend_from_slice(&(self.ncols as u16).to_le_bytes());
        out.extend_from_slice(&self.ngranules.to_le_bytes());
        out.extend_from_slice(&SIFT_COLSTATS_HAS_NULLS.to_le_bytes());
        for c in 0..self.ncols {
            let nonnull = self.total_rows.saturating_sub(self.nulls[c]);
            let dict_n = exact_dict_n.get(c).copied().flatten();
            let raw_ndv = dict_n.unwrap_or_else(|| self.ndv[c].max(1));
            let est_ndv = u64::from(raw_ndv).min(nonnull).min(u64::from(u32::MAX)) as u32;
            let flags = if self.total_rows > 0 && self.nulls[c] == self.total_rows {
                SIFT_COLSTAT_ALL_NULL
            } else {
                0
            } | if dict_n.is_some() {
                SIFT_COLSTAT_NDV_EXACT
            } else {
                0
            };
            out.extend_from_slice(&self.bytes[c].to_le_bytes());
            out.extend_from_slice(&est_ndv.to_le_bytes());
            out.extend_from_slice(&self.encs[c].best().to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            for k in 0..5 {
                out.extend_from_slice(&self.chunks[c][k].to_le_bytes());
            }
            out.extend_from_slice(&0u32.to_le_bytes());
        }
        for c in 0..self.ncols {
            out.extend_from_slice(&self.nulls[c].to_le_bytes());
        }
        out
    }
}

/// Computes the sorted permutation of hybrid granule classification items (`class_item_cmp`).
pub fn sort_hyb_class_order(keys: &[([u8; 40], [u8; 40], u16, u32)], key_bytes: u8) -> Vec<usize> {
    let kb = usize::from(key_bytes).min(40);
    let mut order: Vec<usize> = (0..keys.len()).collect();
    sift_host::sort::sort_by(&mut order[..], &mut |&a, &b| {
        let (la, ha, pa, ga) = &keys[a];
        let (lb, hb, pb, gb) = &keys[b];
        la[..kb]
            .cmp(&lb[..kb])
            .then_with(|| ha[..kb].cmp(&hb[..kb]))
            .then_with(|| pa.cmp(pb))
            .then_with(|| ga.cmp(gb))
    });
    order
}

/// Compacts directory indices and remaps `out_idx[]` for `sift_transform_prune`.
pub fn prune_compact_out_idx(
    keep: &[bool],
    out_idx: &[OutIdxEntry],
) -> (Vec<u32>, Vec<OutIdxEntry>) {
    let mut old_to_new = vec![u32::MAX; keep.len()];
    let mut kept_indices = Vec::new();
    for (i, &k) in keep.iter().enumerate() {
        if k {
            old_to_new[i] = kept_indices.len() as u32;
            kept_indices.push(i as u32);
        }
    }
    let mut kout = Vec::new();
    for e in out_idx {
        if let Some(&new_di) = old_to_new.get(e.dir_idx as usize)
            && new_di != u32::MAX
        {
            kout.push(OutIdxEntry {
                out_gen: e.out_gen,
                dir_idx: new_di,
                dst_idx: e.dst_idx,
            });
        }
    }
    (kept_indices, kout)
}
