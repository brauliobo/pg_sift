//! PAG2 v8/v9 SoA columnar block encoder (`SIFT_SOA_SLICE_ROW = 1`,
//! `SIFT_SOA_SLICE_BLOCKS = 2`, Format 2.5 v9 `SIFT_SOA_SLICE_SEEK_BLOCKS = 3`
//! 64..96-cell micro-blocks with 64-bit lead-key Bloom & delta-varint seek table),
//! `FACT_SOA` per-fact columnar streams, and full `PAG2` v2..v9 section assemblers
//! (`src/col/f2/preagg/{v2_soa_pack.c,v2_soa_fact.c,cell_counts.c}`).

use crate::compact::pack_granule;
use crate::soa::codec::SIFT_SOA_CODEC_ALIAS;
use crate::soa::codec::SIFT_SOA_CODEC_BINS_ELIDE;
use crate::soa::codec::SIFT_SOA_CODEC_FACT_SOA;
use crate::soa::codec::SIFT_SOA_CODEC_OMIT;
use crate::soa::codec::SIFT_SOA_CODEC_RAW;
use crate::soa::codec::SIFT_SOA_MEAS_HAS_SCALE;
use crate::soa::codec::SIFT_SOA_MEAS_HAS_SUM_HI;
use crate::soa::codec::SIFT_SOA_MEAS_SINGLETON;
use crate::soa::codec::encode_u64;
use crate::soa::codec::put_bitmap;
use crate::soa::codec::put_meas_head;
use crate::soa::codec::put_sub_vec;
use crate::soa::fact::pack_fact_columns;
use crate::soa::float::pack_float_meas;
use crate::soa::prune::SoaBlockMeta;
use crate::wire::{
    DimKind, MeasKind, PreaggBins, PreaggCell, PreaggCubeDesc, SIFT_PAG_NBINS, SIFT_PCUBE_PER_FACT,
    SIFT_PDIST_EMPTY, SIFT_PDIST_INLINE_I64, SIFT_PDIST_INLINE_U32, SIFT_PREAGG_MAX_DIMS,
    SIFT_PREAGG_MAX_MEAS, lead_bloom_bits, put_varint,
};
use sift_f2_wire::page::crc32c;

pub const SIFT_PAG_SOA_MIN_CELLS: usize = 32;
pub(crate) const SIFT_PAG_SOA_BLK_MIN: usize = 512;
pub(crate) const SIFT_PAG_SOA_BLK_MAX: usize = 2048;
pub(crate) const SIFT_PAG_SOA_BLK_TARGET_BYTES: usize = 4096;
pub(crate) const SIFT_PAG_SOA_MICRO_MIN: usize = 64;
pub(crate) const SIFT_PAG_SOA_MICRO_MAX: usize =
    SIFT_PAG_SOA_MICRO_MIN + SIFT_PAG_SOA_MICRO_MIN / 2;
pub(crate) const SIFT_PAG_SOA_SEEK_MIN_KEYS: usize = 64;

pub const SIFT_SOA_SLICE_ROW: u8 = 1;
pub const SIFT_SOA_SLICE_BLOCKS: u8 = 2;
pub const SIFT_SOA_SLICE_SEEK_BLOCKS: u8 = 3;

pub(crate) const SIFT_SOA_FACT_CNT_ALIAS_ROWS: u8 = 1 << 0;
pub(crate) const SIFT_SOA_FACT_HAS_MEAS: u8 = 1 << 1;
pub(crate) const SIFT_SOA_FACT_HAS_BINS: u8 = 1 << 2;
pub(crate) const SIFT_SOA_FACT_HAS_ENUM: u8 = 1 << 3;
pub(crate) const SIFT_SOA_FACT_VALID_MASK: u8 = 0x0F;

pub(crate) const SIFT_SOA_FACT_MODE_OMIT: u8 = 0;
pub(crate) const SIFT_SOA_FACT_MODE_ALIAS_ELEM: u8 = 1;
pub(crate) const SIFT_SOA_FACT_MODE_MIXED: u8 = 2;
pub(crate) const SIFT_SOA_FACT_MODE_FULL: u8 = 3;

pub(crate) const SIFT_SOA_STR_ROWS: u8 = 0;
pub(crate) const SIFT_SOA_STR_FLAGS: u8 = 1;
pub(crate) const SIFT_SOA_STR_DIM_BASE: u8 = 2;
pub(crate) const SIFT_SOA_STR_MEAS_BASE: u8 = SIFT_SOA_STR_DIM_BASE + SIFT_PREAGG_MAX_DIMS as u8;
pub(crate) const SIFT_SOA_STR_BINS: u8 = SIFT_SOA_STR_MEAS_BASE + SIFT_PREAGG_MAX_MEAS as u8;
pub(crate) const SIFT_SOA_STR_FACT: u8 = SIFT_SOA_STR_BINS + 1;
pub(crate) const SIFT_SOA_STR_SKETCH: u8 = SIFT_SOA_STR_FACT + 1;
pub(crate) const SIFT_SOA_STR_DIST_BASE: u8 = SIFT_SOA_STR_SKETCH + 1;
pub(crate) const SIFT_SOA_MAX_STREAMS: usize =
    (SIFT_SOA_STR_DIST_BASE as usize) + crate::wire::SIFT_PREAGG_MAX_DIST * (SIFT_PAG_NBINS + 1);

#[inline]
pub(crate) const fn str_dim(d: usize) -> u8 {
    SIFT_SOA_STR_DIM_BASE + d as u8
}

#[inline]
pub(crate) const fn str_meas(m: usize) -> u8 {
    SIFT_SOA_STR_MEAS_BASE + m as u8
}

#[inline]
pub(crate) const fn str_dist(slot: usize) -> u8 {
    SIFT_SOA_STR_DIST_BASE + slot as u8
}

#[inline]
pub(crate) const fn slice_is_blocks(slice_kind: u8) -> bool {
    slice_kind == SIFT_SOA_SLICE_BLOCKS || slice_kind == SIFT_SOA_SLICE_SEEK_BLOCKS
}

/// Write-ceiling & feature controls for PAG2 assembly.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SoaPackOptions {
    /// Emit `PAG2` v8/v9 SoA slices when any granule has `>= SIFT_PAG_SOA_MIN_CELLS` cells.
    pub allow_soa: bool,
    /// Emit Format 2.5 `PAG2` v9 (`SIFT_F25_PAG2_SEEK`) 64-cell micro-blocks + seek directory.
    pub allow_v9_seek: bool,
    /// Attempt `per_fact` rollup cell elision against cube 0.
    pub allow_rollup_elide: bool,
}

impl Default for SoaPackOptions {
    fn default() -> Self {
        Self {
            allow_soa: true,
            allow_v9_seek: true,
            allow_rollup_elide: true,
        }
    }
}

impl SoaPackOptions {}

/// True when any cube granule meets the SoA cell threshold (`sift_preagg_soa_should_use`).
pub(crate) fn soa_should_use(cube_granules: &[Vec<Vec<PreaggCell>>]) -> bool {
    cube_granules.iter().any(|grans| {
        grans
            .iter()
            .any(|cells| cells.len() >= SIFT_PAG_SOA_MIN_CELLS)
    })
}

#[derive(Copy, Clone, Debug, Default)]
struct StreamEntry {
    id: u8,
    codec: u8,
    ref_id: u8,
    len: u32,
    crc: u32,
}

#[derive(Default)]
struct BlockWriter {
    entries: Vec<StreamEntry>,
    payload: Vec<u8>,
}

impl BlockWriter {
    fn add_stream(&mut self, id: u8, codec: u8, ref_id: u8, data: &[u8]) {
        let len = data.len() as u32;
        let crc = if codec != SIFT_SOA_CODEC_OMIT && codec != SIFT_SOA_CODEC_ALIAS && len > 0 {
            crc32c(data)
        } else {
            0
        };
        self.entries.push(StreamEntry {
            id,
            codec,
            ref_id,
            len,
            crc,
        });
        if len > 0 {
            self.payload.extend_from_slice(data);
        }
    }
}

pub(crate) fn bins_track_elide(
    bs: &PreaggBins,
    total: u64,
    bmin: &mut [u32; SIFT_PAG_NBINS],
    bmax: &mut [u32; SIFT_PAG_NBINS],
) -> bool {
    let mut sum = 0u64;
    for b in 0..SIFT_PAG_NBINS {
        sum += u64::from(bs.n[b]);
        if bs.n[b] < bmin[b] {
            bmin[b] = bs.n[b];
        }
        if bs.n[b] > bmax[b] {
            bmax[b] = bs.n[b];
        }
    }
    sum == total && total <= u64::from(u32::MAX)
}

pub(crate) fn bins_pick_elide(bmin: &[u32; SIFT_PAG_NBINS], bmax: &[u32; SIFT_PAG_NBINS]) -> usize {
    let mut best_span = 0u32;
    let mut elide_b = 0usize;
    for b in 0..SIFT_PAG_NBINS {
        let span = bmax[b].saturating_sub(bmin[b]);
        if span > best_span {
            best_span = span;
            elide_b = b;
        }
    }
    elide_b
}

fn pack_meas_stream(
    cd: &PreaggCubeDesc,
    cells: &[PreaggCell],
    m: usize,
    rows: &[u64],
    out: &mut Vec<u8>,
) {
    let n = cells.len();
    let mk = cd.meas_kind_at(m).unwrap_or(MeasKind::Int64);
    if mk.is_float() {
        let mut pms = Vec::with_capacity(n);
        let mut any_nondefault = false;
        for c in cells {
            let pm = c.measures[m];
            if !pm.is_default(mk) {
                any_nondefault = true;
            }
            pms.push(pm);
        }
        if any_nondefault {
            pack_float_meas(&pms, Some(rows), out);
        }
        return;
    }

    let is_num64 = mk == MeasKind::Num64;
    let mut cnt = Vec::with_capacity(n);
    let mut flg = Vec::with_capacity(n);
    let mut any_nondefault = false;
    let mut all_singleton = true;
    let mut any_wide = false;
    let mut any_scale = false;

    for c in cells {
        let pm = &c.measures[m];
        cnt.push(pm.count_nonnull);
        flg.push(u64::from(pm.flags));
        if !pm.is_default(mk) {
            any_nondefault = true;
        }
        let min_i = pm.min_i();
        let max_i = pm.max_i();
        let sum_lo = pm.sum_lo_i();
        let sum_hi = pm.sum_hi_i();
        if pm.count_nonnull > 1
            || (pm.count_nonnull == 1
                && (min_i != max_i || sum_lo != min_i || sum_hi != if min_i < 0 { -1 } else { 0 }))
        {
            all_singleton = false;
        }
        if pm.count_nonnull > 0 && sum_hi != if sum_lo < 0 { -1 } else { 0 } {
            any_wide = true;
        }
        if is_num64 && pm.scale_or_special != 0 {
            any_scale = true;
        }
    }
    if !any_nondefault {
        return;
    }
    let mut mflags = 0u8;
    if all_singleton {
        mflags |= SIFT_SOA_MEAS_SINGLETON;
    }
    if any_wide {
        mflags |= SIFT_SOA_MEAS_HAS_SUM_HI;
    }
    if any_scale {
        mflags |= SIFT_SOA_MEAS_HAS_SCALE;
    }
    put_meas_head(out, mflags, &cnt, &flg, Some(rows));

    let mut v0 = vec![0u64; n];
    if any_scale {
        for (i, c) in cells.iter().enumerate() {
            v0[i] = u64::from(c.measures[m].scale_or_special);
        }
        put_sub_vec(out, &v0, false, false);
    }
    // Field 0: min_i
    for (i, c) in cells.iter().enumerate() {
        let pm = &c.measures[m];
        v0[i] = if pm.count_nonnull == 0 {
            0
        } else {
            pm.min_i() as u64
        };
    }
    put_sub_vec(out, &v0, true, true);
    if !all_singleton {
        // Field 1: max_i - min_i
        for (i, c) in cells.iter().enumerate() {
            let pm = &c.measures[m];
            v0[i] = if pm.count_nonnull == 0 {
                0
            } else {
                (pm.max_i() as u64).wrapping_sub(pm.min_i() as u64)
            };
        }
        put_sub_vec(out, &v0, false, true);
        // Field 2: sum_lo
        for (i, c) in cells.iter().enumerate() {
            let pm = &c.measures[m];
            v0[i] = if pm.count_nonnull == 0 {
                0
            } else {
                pm.sum_lo_i() as u64
            };
        }
        put_sub_vec(out, &v0, true, true);
        if any_wide {
            // Field 3: sum_hi
            for (i, c) in cells.iter().enumerate() {
                let pm = &c.measures[m];
                v0[i] = if pm.count_nonnull == 0 {
                    0
                } else {
                    pm.sum_hi_i() as u64
                };
            }
            put_sub_vec(out, &v0, true, false);
        }
    }
}

fn pack_bins_stream(cells: &[PreaggCell], rows: &[u64], out: &mut Vec<u8>) -> u8 {
    let n = cells.len();
    let mut present = vec![0u8; n];
    let mut np = 0usize;
    let mut sum_eq_rows = true;
    let mut bmin = [u32::MAX; SIFT_PAG_NBINS];
    let mut bmax = [0u32; SIFT_PAG_NBINS];
    for (i, c) in cells.iter().enumerate() {
        let bs = c.bins.unwrap_or_default();
        if bs.is_nonzero() {
            present[i] = 1;
            np += 1;
            if sum_eq_rows && !bins_track_elide(&bs, rows[i], &mut bmin, &mut bmax) {
                sum_eq_rows = false;
            }
        }
    }
    if np == 0 {
        return SIFT_SOA_CODEC_RAW;
    }
    let elide_b = if sum_eq_rows {
        let eb = bins_pick_elide(&bmin, &bmax);
        out.push(eb as u8);
        Some(eb)
    } else {
        None
    };
    put_bitmap(&present, out);
    let mut bv = Vec::with_capacity(np);
    for b in 0..SIFT_PAG_NBINS {
        if elide_b == Some(b) {
            continue;
        }
        bv.clear();
        for (i, c) in cells.iter().enumerate() {
            if present[i] != 0 {
                bv.push(u64::from(c.bins.unwrap_or_default().n[b]));
            }
        }
        put_sub_vec(out, &bv, false, false);
    }
    if elide_b.is_some() {
        SIFT_SOA_CODEC_BINS_ELIDE
    } else {
        SIFT_SOA_CODEC_RAW
    }
}

fn pack_sketch_stream(cd: &PreaggCubeDesc, cells: &[PreaggCell], out: &mut Vec<u8>) {
    let n = cells.len();
    let nsk = usize::from(cd.nsketches);
    let mut present = vec![0u8; n];
    let mut np = 0usize;
    for (i, c) in cells.iter().enumerate() {
        if c.sketches.iter().take(nsk).any(|s| s.len != 0) {
            present[i] = 1;
            np += 1;
        }
    }
    if np == 0 {
        return;
    }
    put_bitmap(&present, out);
    for (i, c) in cells.iter().enumerate() {
        if present[i] == 0 {
            continue;
        }
        let mut smask = 0u32;
        for s in 0..nsk {
            if c.sketches[s].len != 0 {
                smask |= 1u32 << s;
            }
        }
        put_varint(out, u64::from(smask));
        for s in 0..nsk {
            if (smask & (1u32 << s)) != 0 {
                put_varint(out, u64::from(c.sketches[s].off));
                put_varint(out, u64::from(c.sketches[s].len));
            }
        }
    }
}

fn pack_dist_stream(cells: &[PreaggCell], slot: usize, out: &mut Vec<u8>) {
    let n = cells.len();
    let mut present = vec![0u8; n];
    let mut np = 0usize;
    let mut all_inline_i64 = true;
    let mut all_inline_u32 = true;
    for (i, c) in cells.iter().enumerate() {
        let mode = c.dists[slot].base_mode();
        if mode != SIFT_PDIST_EMPTY {
            present[i] = 1;
            np += 1;
            if mode != SIFT_PDIST_INLINE_I64 {
                all_inline_i64 = false;
            }
            if mode != SIFT_PDIST_INLINE_U32 {
                all_inline_u32 = false;
            }
        }
    }
    if np == 0 {
        return;
    }
    put_bitmap(&present, out);
    let mut modes = Vec::with_capacity(np);
    let mut offs = Vec::with_capacity(np);
    let mut lens = Vec::with_capacity(np);
    let mut cnts = Vec::with_capacity(np);
    for (i, c) in cells.iter().enumerate() {
        if present[i] == 0 {
            continue;
        }
        let dr = c.dists[slot];
        modes.push(u64::from(dr.base_mode()));
        offs.push(if all_inline_i64 {
            i64::from(dr.off as i32) as u64
        } else {
            u64::from(dr.off)
        });
        lens.push(u64::from(dr.len));
        cnts.push(u64::from(dr.count));
    }
    put_sub_vec(out, &modes, false, false);
    put_sub_vec(out, &offs, all_inline_i64, false);
    if !all_inline_i64 && !all_inline_u32 {
        put_sub_vec(out, &lens, false, false);
    }
    if !all_inline_u32 {
        put_sub_vec(out, &cnts, false, false);
    }
}

fn gran_use_seek_blocks(cd: &PreaggCubeDesc, cells: &[PreaggCell], allow_v9_seek: bool) -> bool {
    if !allow_v9_seek
        || cd.ndims < 1
        || !cd.dim_kind_at(0).is_some_and(DimKind::is_seek_eligible)
        || cells.len() < 2 * SIFT_PAG_SOA_BLK_MIN
    {
        return false;
    }
    let mut have_prev = false;
    let mut prev_kv = 0i64;
    let mut runs = 0usize;
    for c in cells {
        if (c.hdr.dim_null_mask & 1) != 0 {
            continue;
        }
        let kv = c.hdr.keys[0];
        if !have_prev || kv != prev_kv {
            prev_kv = kv;
            have_prev = true;
            runs += 1;
        }
    }
    runs >= SIFT_PAG_SOA_SEEK_MIN_KEYS && (runs as u64) * 16 >= (cells.len() as u64)
}

fn pack_block(
    cd: &PreaggCubeDesc,
    cells: &[PreaggCell],
    emit_seek: bool,
    seek_buf: &mut Vec<u8>,
    out: &mut Vec<u8>,
) -> SoaBlockMeta {
    let n = cells.len();
    let nd = cd.cell_ndist();
    let mut bw = BlockWriter::default();
    let mut rows = Vec::with_capacity(n);
    let mut flags_vec = Vec::with_capacity(n);

    let all_dims_mask = if cd.ndims >= 16 {
        u16::MAX
    } else {
        (1u16 << cd.ndims) - 1
    };
    let mut meta = SoaBlockMeta {
        ncells: n as u32,
        all_null_mask: all_dims_mask,
        ..SoaBlockMeta::default()
    };

    for c in cells {
        rows.push(c.hdr.row_count);
        flags_vec.push(u64::from(c.hdr.dim_null_mask) | (u64::from(c.hdr.flags) << 16));
        meta.has_null_mask |= c.hdr.dim_null_mask;
        meta.all_null_mask &= c.hdr.dim_null_mask;
    }

    let mut tmp = Vec::new();
    let rc = encode_u64(&rows, false, false, &mut tmp);
    bw.add_stream(SIFT_SOA_STR_ROWS, rc, 0, &tmp);
    tmp.clear();

    let fc = encode_u64(&flags_vec, false, false, &mut tmp);
    if fc != SIFT_SOA_CODEC_OMIT {
        bw.add_stream(SIFT_SOA_STR_FLAGS, fc, 0, &tmp);
    }
    tmp.clear();

    let mut dim_vecs: [Option<Vec<u64>>; SIFT_PREAGG_MAX_DIMS] = Default::default();
    for d in 0..usize::from(cd.ndims) {
        if (meta.all_null_mask & (1u16 << d)) != 0 {
            continue;
        }
        let uns = cd.dim_kind_at(d).is_some_and(DimKind::is_unsigned);
        let mut vec_d = Vec::with_capacity(n);
        let mut have_val = false;
        let mut lead_sorted = true;
        let mut nlead = 0usize;
        let mut prev_kv = 0i64;
        let mut sk_keys = [0i64; SIFT_PAG_SOA_MICRO_MAX];
        let mut sk_cnt = [0u32; SIFT_PAG_SOA_MICRO_MAX];

        for c in cells {
            let is_null = ((c.hdr.dim_null_mask >> d) & 1) != 0;
            let kv = if is_null { 0 } else { c.hdr.keys[d] };
            vec_d.push(kv as u64);
            if !is_null {
                if d == 0 && emit_seek {
                    meta.lead_bloom |= lead_bloom_bits(kv);
                    if !have_val {
                        nlead = 1;
                        prev_kv = kv;
                        if n <= SIFT_PAG_SOA_MICRO_MAX {
                            sk_keys[0] = kv;
                            sk_cnt[0] = 1;
                        }
                    } else if if uns {
                        (kv as u64) < (prev_kv as u64)
                    } else {
                        kv < prev_kv
                    } {
                        lead_sorted = false;
                        nlead += 1;
                        prev_kv = kv;
                    } else if kv != prev_kv {
                        if lead_sorted && nlead < SIFT_PAG_SOA_MICRO_MAX {
                            sk_keys[nlead] = kv;
                            sk_cnt[nlead] = 1;
                        }
                        nlead += 1;
                        prev_kv = kv;
                    } else if lead_sorted && nlead > 0 && nlead <= SIFT_PAG_SOA_MICRO_MAX {
                        sk_cnt[nlead - 1] += 1;
                    }
                }
                if !have_val {
                    meta.min_key[d] = kv;
                    meta.max_key[d] = kv;
                    have_val = true;
                } else if uns {
                    if (kv as u64) < (meta.min_key[d] as u64) {
                        meta.min_key[d] = kv;
                    }
                    if (kv as u64) > (meta.max_key[d] as u64) {
                        meta.max_key[d] = kv;
                    }
                } else {
                    meta.min_key[d] = meta.min_key[d].min(kv);
                    meta.max_key[d] = meta.max_key[d].max(kv);
                }
            }
        }

        if d == 0 && emit_seek && have_val {
            meta.has_lead_bloom = true;
            meta.nlead_keys = nlead as u32;
            if (meta.has_null_mask & 1) == 0
                && lead_sorted
                && nlead >= 1
                && nlead <= n / 2
                && n <= SIFT_PAG_SOA_MICRO_MAX
            {
                let sstart = seek_buf.len();
                put_varint(seek_buf, u64::from(sk_cnt[0]));
                for k in 1..nlead {
                    put_varint(
                        seek_buf,
                        (sk_keys[k] as u64).wrapping_sub(sk_keys[k - 1] as u64),
                    );
                    put_varint(seek_buf, u64::from(sk_cnt[k]));
                }
                meta.seek_off = sstart as u32;
                meta.seek_len = (seek_buf.len() - sstart) as u32;
            }
        }

        let mut alias_id = None;
        if uns && vec_d == rows {
            alias_id = Some(SIFT_SOA_STR_ROWS);
        }
        if alias_id.is_none() {
            for (prev, prev_vec) in dim_vecs.iter().enumerate().take(d) {
                let prev_uns = cd.dim_kind_at(prev).is_some_and(DimKind::is_unsigned);
                if prev_uns == uns && prev_vec.as_ref().is_some_and(|pv| *pv == vec_d) {
                    alias_id = Some(str_dim(prev));
                    break;
                }
            }
        }
        if let Some(ref_id) = alias_id {
            bw.add_stream(str_dim(d), SIFT_SOA_CODEC_ALIAS, ref_id, &[]);
        } else {
            let dc = encode_u64(&vec_d, !uns, false, &mut tmp);
            if dc != SIFT_SOA_CODEC_OMIT {
                bw.add_stream(str_dim(d), dc, 0, &tmp);
            }
            tmp.clear();
        }
        dim_vecs[d] = Some(vec_d);
    }

    let mut meas_bufs: [Vec<u8>; SIFT_PREAGG_MAX_MEAS] = Default::default();
    for m in 0..usize::from(cd.nmeasures) {
        pack_meas_stream(cd, cells, m, &rows, &mut meas_bufs[m]);
        if meas_bufs[m].is_empty() {
            continue;
        }
        let mut alias_id = None;
        for prev in 0..m {
            if cd.meas_kind[prev] == cd.meas_kind[m] && meas_bufs[prev] == meas_bufs[m] {
                alias_id = Some(str_meas(prev));
                break;
            }
        }
        if let Some(ref_id) = alias_id {
            bw.add_stream(str_meas(m), SIFT_SOA_CODEC_ALIAS, ref_id, &[]);
        } else {
            bw.add_stream(str_meas(m), SIFT_SOA_CODEC_RAW, 0, &meas_bufs[m]);
        }
    }

    if cd.bin_meas != 0 {
        let bcodec = pack_bins_stream(cells, &rows, &mut tmp);
        if !tmp.is_empty() {
            bw.add_stream(SIFT_SOA_STR_BINS, bcodec, 0, &tmp);
        }
        tmp.clear();
    }
    if (cd.flags & SIFT_PCUBE_PER_FACT) != 0 {
        pack_fact_columns(cd, cells, &rows, &mut tmp);
        if !tmp.is_empty() {
            bw.add_stream(SIFT_SOA_STR_FACT, SIFT_SOA_CODEC_FACT_SOA, 0, &tmp);
        }
        tmp.clear();
    }
    if cd.nsketches > 0 {
        pack_sketch_stream(cd, cells, &mut tmp);
        if !tmp.is_empty() {
            bw.add_stream(SIFT_SOA_STR_SKETCH, SIFT_SOA_CODEC_RAW, 0, &tmp);
        }
        tmp.clear();
    }
    for slot in 0..nd {
        pack_dist_stream(cells, slot, &mut tmp);
        if !tmp.is_empty() {
            bw.add_stream(str_dist(slot), SIFT_SOA_CODEC_RAW, 0, &tmp);
        }
        tmp.clear();
    }

    let start = out.len();
    put_varint(out, bw.entries.len() as u64);
    for e in &bw.entries {
        out.push(e.id);
        out.push(e.codec);
        if e.codec == SIFT_SOA_CODEC_ALIAS {
            out.push(e.ref_id);
        } else if e.codec != SIFT_SOA_CODEC_OMIT {
            put_varint(out, u64::from(e.len));
            out.extend_from_slice(&e.crc.to_le_bytes());
        }
    }
    out.extend_from_slice(&bw.payload);
    meta.block_len = (out.len() - start) as u32;
    meta
}

/// Packs one granule's cells into PAG2 v8/v9 SoA slice framing (`sift_preagg_soa_gran_pack`).
pub fn soa_gran_pack(
    cd: &PreaggCubeDesc,
    cells: &[PreaggCell],
    allow_v9_seek: bool,
    out: &mut Vec<u8>,
) {
    let ncells = cells.len();
    if ncells == 0 {
        return;
    }
    if ncells < SIFT_PAG_SOA_MIN_CELLS {
        out.push(SIFT_SOA_SLICE_ROW);
        pack_granule(cd, cells, out);
        return;
    }
    let use_seek = gran_use_seek_blocks(cd, cells, allow_v9_seek);
    let (blk_min, blk_max, target) = if use_seek {
        (
            SIFT_PAG_SOA_MICRO_MIN,
            SIFT_PAG_SOA_MICRO_MAX,
            SIFT_PAG_SOA_MICRO_MIN,
        )
    } else {
        let est_bpc = 4
            + usize::from(cd.ndims) * 2
            + usize::from(cd.nmeasures) * 5
            + if cd.bin_meas != 0 { 4 } else { 0 }
            + usize::from(cd.ndistinct) * 4;
        let t = (SIFT_PAG_SOA_BLK_TARGET_BYTES / est_bpc.max(1))
            .clamp(SIFT_PAG_SOA_BLK_MIN, SIFT_PAG_SOA_BLK_MAX);
        (SIFT_PAG_SOA_BLK_MIN, SIFT_PAG_SOA_BLK_MAX, t)
    };

    let mut metas = Vec::new();
    let mut payload = Vec::new();
    let mut seek_buf = Vec::new();
    let mut pos = 0usize;
    while pos < ncells {
        let rem = ncells - pos;
        let take = if rem <= blk_max && rem <= target + blk_min / 2 {
            rem
        } else {
            rem.min(target)
        };
        let mut bm = pack_block(
            cd,
            &cells[pos..pos + take],
            use_seek,
            &mut seek_buf,
            &mut payload,
        );
        bm.block_off = (payload.len() as u32) - bm.block_len;
        metas.push(bm);
        pos += take;
    }

    let mut dir = Vec::new();
    for bm in &metas {
        put_varint(&mut dir, u64::from(bm.ncells));
        put_varint(&mut dir, u64::from(bm.block_off));
        put_varint(&mut dir, u64::from(bm.block_len));
        if cd.ndims > 0 {
            put_varint(&mut dir, u64::from(bm.has_null_mask));
            put_varint(&mut dir, u64::from(bm.all_null_mask));
            for d in 0..usize::from(cd.ndims) {
                if (bm.all_null_mask & (1u16 << d)) != 0 {
                    continue;
                }
                let uns = cd.dim_kind_at(d).is_some_and(DimKind::is_unsigned);
                let delta = (bm.max_key[d] as u64).wrapping_sub(bm.min_key[d] as u64);
                if uns {
                    put_varint(&mut dir, bm.min_key[d] as u64);
                } else {
                    put_varint(&mut dir, crate::wire::zigzag(bm.min_key[d]));
                }
                put_varint(&mut dir, delta);
            }
            if use_seek && (bm.all_null_mask & 1) == 0 {
                dir.extend_from_slice(&bm.lead_bloom.to_le_bytes());
                put_varint(&mut dir, u64::from(bm.nlead_keys));
                dir.push(u8::from(bm.seek_len > 0));
                if bm.seek_len > 0 {
                    let s0 = bm.seek_off as usize;
                    let s1 = s0 + bm.seek_len as usize;
                    dir.extend_from_slice(&seek_buf[s0..s1]);
                }
            }
        }
    }

    out.push(if use_seek {
        SIFT_SOA_SLICE_SEEK_BLOCKS
    } else {
        SIFT_SOA_SLICE_BLOCKS
    });
    put_varint(out, metas.len() as u64);
    put_varint(out, ncells as u64);
    put_varint(out, dir.len() as u64);
    out.extend_from_slice(&dir);
    out.extend_from_slice(&payload);
}
