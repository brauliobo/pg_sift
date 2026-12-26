//! Zero-copy flat-buffer projected AoS decoder for PAG2 v8/v9 SoA granule slices
//! (`soa_gran_unpack_projected_into`).
//!
//! Writes decoded SoA columns directly into a caller-supplied flat `&mut [u8]` buffer
//! (sized `kept_cells * cd.cell_size()`) without allocating intermediate `Vec<PreaggCell>`,
//! per-cell inner `Vec`s, or re-encoding AoS bytes.

#[path = "soa_read_aos_compact.rs"]
pub(crate) mod compact_aos;

use sift_host::SiftError;

use crate::soa_codec::{
    SIFT_SOA_CODEC_FACT_SOA, SIFT_SOA_CODEC_OMIT, SIFT_SOA_CODEC_RAW, decode_u64,
    get_bitmap_counted, get_sub_vec,
};
use crate::soa_fact::unpack_fact_columns_flat;
use crate::soa_float::FloatDecodeScratch;
use crate::soa_pack::{
    SIFT_SOA_MAX_STREAMS, SIFT_SOA_SLICE_ROW, SIFT_SOA_STR_BINS, SIFT_SOA_STR_FACT,
    SIFT_SOA_STR_FLAGS, SIFT_SOA_STR_ROWS, SIFT_SOA_STR_SKETCH, str_dim, str_dist, str_meas,
};
use crate::soa_prune::{PreaggReadSpec, SoaDecodeStats};
use crate::soa_read::{
    DecodedStreamEntry, parse_block_entries, resolve_stream_fast, unpack_meas_stream_scratch,
};
use crate::wire::cube::compact_gran_unpack_into;
use crate::wire::{
    DimKind, MeasKind, PreaggBins, PreaggCubeDesc, PreaggDistRef, PreaggElemEnum, PreaggGroupHdr,
    PreaggMeasure, PreaggSketchRef, SIFT_PAG_NBINS, SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN,
    SIFT_PCUBE_PER_FACT, SIFT_PDIST_INLINE_I64, SIFT_PDIST_INLINE_U32, SIFT_PM_IS_FLOAT,
    SIFT_PREAGG_MAX_MEAS, Span, corrupt,
};
use compact_aos::{unpack_fact_body_into_aos, unpack_sketch_body_into_aos};

/// Result metadata returned by [`soa_gran_unpack_projected_into`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SoaAosUnpackResult {
    pub ncells: usize,
    pub pruned_all: bool,
    pub budget_exceeded: bool,
    pub stats: SoaDecodeStats,
}

/// Reusable per-granule scratch buffers shared across all decoded blocks.
#[derive(Default)]
pub(crate) struct DecodeScratch {
    pub(crate) rows: Vec<u64>,
    pub(crate) flags: Vec<u64>,
    pub(crate) tmp: Vec<u64>,
    pub(crate) tmp2: Vec<u64>,
    pub(crate) tmp3: Vec<u64>,
    pub(crate) tmp4: Vec<u64>,
    pub(crate) fcnt: Vec<u64>,
    pub(crate) bm: Vec<u8>,
    pub(crate) bm2: Vec<u8>,
    pub(crate) meas: Vec<PreaggMeasure>,
    pub(crate) float_sc: FloatDecodeScratch,
}

impl DecodeScratch {
    pub(crate) fn with_capacity(max_n: usize) -> Self {
        Self {
            rows: Vec::with_capacity(max_n),
            flags: Vec::with_capacity(max_n),
            tmp: Vec::with_capacity(max_n),
            tmp2: Vec::with_capacity(max_n),
            tmp3: Vec::with_capacity(max_n),
            tmp4: Vec::with_capacity(max_n),
            fcnt: Vec::with_capacity(max_n),
            bm: Vec::with_capacity(max_n),
            bm2: Vec::with_capacity(max_n),
            meas: Vec::with_capacity(max_n),
            float_sc: FloatDecodeScratch::default(),
        }
    }
}

/// Precomputed byte offsets within a single canonical AoS cell (`WireLayout::Compact`).
#[derive(Copy, Clone, Debug)]
pub(crate) struct AosCellLayout {
    pub cell_size: usize,
    pub meas_off: usize,
    pub bins_off: usize,
    pub fact_off: usize,
    pub fact_meas_off: usize,
    pub fact_bins_off: usize,
    pub fact_enum_off: usize,
    pub fact_enum_nn_off: usize,
    pub sketches_off: usize,
    pub dists_off: usize,
    pub has_bins: bool,
    pub per_fact: bool,
    pub has_enum: bool,
    pub has_enum_nn: bool,
    pub nmeas: usize,
    pub nsketches: usize,
    pub ndist: usize,
    pub default_meas_flags: [u32; SIFT_PREAGG_MAX_MEAS],
}

impl AosCellLayout {
    pub(crate) fn from_cube(cd: &PreaggCubeDesc) -> Self {
        let nmeas = usize::from(cd.nmeasures);
        let nsketches = usize::from(cd.nsketches);
        let ndist = cd.cell_ndist();
        let has_bins = cd.bin_meas != 0;
        let per_fact = (cd.flags & SIFT_PCUBE_PER_FACT) != 0;
        let has_enum = per_fact && (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0;
        let has_enum_nn = has_enum && (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0;

        let meas_off = PreaggGroupHdr::WIRE_SIZE;
        let bins_off = meas_off + nmeas * PreaggMeasure::WIRE_SIZE;
        let fact_off = bins_off + cd.bins_size();
        let fact_meas_off = fact_off + 8;
        let fact_bins_off = fact_meas_off + nmeas * PreaggMeasure::WIRE_SIZE;
        let fact_enum_off = fact_bins_off + cd.bins_size();
        let fact_enum_nn_off = fact_enum_off + PreaggElemEnum::WIRE_SIZE;
        let sketches_off = fact_off + cd.fact_size();
        let dists_off = sketches_off + nsketches * PreaggSketchRef::WIRE_SIZE;
        let cell_size = cd.cell_size();

        let mut default_meas_flags = [0u32; SIFT_PREAGG_MAX_MEAS];
        for (m, slot) in default_meas_flags.iter_mut().enumerate().take(nmeas) {
            *slot = cd
                .meas_kind_at(m)
                .unwrap_or(MeasKind::Int64)
                .default_flags();
        }

        Self {
            cell_size,
            meas_off,
            bins_off,
            fact_off,
            fact_meas_off,
            fact_bins_off,
            fact_enum_off,
            fact_enum_nn_off,
            sketches_off,
            dists_off,
            has_bins,
            per_fact,
            has_enum,
            has_enum_nn,
            nmeas,
            nsketches,
            ndist,
            default_meas_flags,
        }
    }
}

pub(crate) use sift_abi::bytes::{
    put_u16_at as put_u16_le, put_u32_at as put_u32_le, put_u64_at as put_u64_le,
};

#[inline(always)]
pub(crate) fn write_five_bins_le(dst: &mut [u8], vals: [u32; SIFT_PAG_NBINS]) {
    dst[0..4].copy_from_slice(&vals[0].to_le_bytes());
    dst[4..8].copy_from_slice(&vals[1].to_le_bytes());
    dst[8..12].copy_from_slice(&vals[2].to_le_bytes());
    dst[12..16].copy_from_slice(&vals[3].to_le_bytes());
    dst[16..20].copy_from_slice(&vals[4].to_le_bytes());
}

#[inline(always)]
pub(crate) fn write_measure_at(cell: &mut [u8], off: usize, pm: &PreaggMeasure) {
    let dst = &mut cell[off..off + PreaggMeasure::WIRE_SIZE];
    dst[0..8].copy_from_slice(&pm.count_nonnull.to_le_bytes());
    dst[8..12].copy_from_slice(&pm.flags.to_le_bytes());
    dst[12..16].copy_from_slice(&pm.scale_or_special.to_le_bytes());
    dst[16..24].copy_from_slice(&pm.words[0].to_le_bytes());
    dst[24..32].copy_from_slice(&pm.words[1].to_le_bytes());
    dst[32..40].copy_from_slice(&pm.words[2].to_le_bytes());
    dst[40..48].copy_from_slice(&pm.words[3].to_le_bytes());
}

#[inline(always)]
pub(crate) fn write_bins_at(cell: &mut [u8], off: usize, b: &PreaggBins) {
    let dst = &mut cell[off..off + PreaggBins::WIRE_SIZE];
    write_five_bins_le(&mut dst[..20], b.n);
    dst[20..24].copy_from_slice(&b.pad.to_le_bytes());
}

#[inline(always)]
pub(crate) fn write_dist_at(
    cell: &mut [u8],
    off: usize,
    d_off: u32,
    d_len: u16,
    mode: u8,
    count: u8,
) {
    let dst = &mut cell[off..off + PreaggDistRef::WIRE_SIZE];
    dst[0..4].copy_from_slice(&d_off.to_le_bytes());
    dst[4..6].copy_from_slice(&d_len.to_le_bytes());
    dst[6] = mode;
    dst[7] = count;
}

#[inline(always)]
pub(crate) fn copy_within_cells(
    aos_blk: &mut [u8],
    csize: usize,
    src_off: usize,
    dst_off: usize,
    len: usize,
) {
    assert!(csize >= src_off + len && csize >= dst_off + len);
    for cell in aos_blk.chunks_exact_mut(csize) {
        cell.copy_within(src_off..src_off + len, dst_off);
    }
}

#[inline(always)]
pub(crate) fn read_five_bins_at(bv: &[u64], np: usize, p: usize) -> [u32; SIFT_PAG_NBINS] {
    [
        bv[p] as u32,
        bv[np + p] as u32,
        bv[2 * np + p] as u32,
        bv[3 * np + p] as u32,
        bv[4 * np + p] as u32,
    ]
}

#[inline(always)]
fn write_five_bins_checked(
    dst: &mut [u8],
    mut vals: [u32; SIFT_PAG_NBINS],
    elide_b: Option<usize>,
    tot: u64,
) -> bool {
    if let Some(eb) = elide_b {
        vals[eb] = 0;
        let sum = u64::from(vals[0])
            + u64::from(vals[1])
            + u64::from(vals[2])
            + u64::from(vals[3])
            + u64::from(vals[4]);
        if sum > tot || tot - sum > u64::from(u32::MAX) {
            return false;
        }
        vals[eb] = (tot - sum) as u32;
    }
    write_five_bins_le(dst, vals);
    true
}

/// Decodes 4 (when `elide_b.is_some()`) or 5 bin sub-vectors into `bv` (`5 * np`) and writes
/// all 5 `u32` bins per present cell in a single pass over `aos_blk` with hoisted bounds checks.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_five_bins_flat(
    sp: &mut Span<'_>,
    n: usize,
    np: usize,
    present: Option<&[u8]>,
    elide_b: Option<usize>,
    totals: &[u64],
    aos_blk: &mut [u8],
    csize: usize,
    bins_off: usize,
    bv: &mut Vec<u64>,
) -> bool {
    if np == 0 {
        return true;
    }
    if let Some(eb) = elide_b {
        assert!(eb < SIFT_PAG_NBINS);
    }
    bv.resize(SIFT_PAG_NBINS * np, 0);
    for b in 0..SIFT_PAG_NBINS {
        if elide_b == Some(b) {
            continue;
        }
        if !get_sub_vec(sp, np, false, &mut bv[b * np..(b + 1) * np]) {
            return false;
        }
    }
    assert!(aos_blk.len() == n * csize && csize >= bins_off + 20 && totals.len() >= n);
    let (a, rest) = bv.split_at(np);
    let (b, rest) = rest.split_at(np);
    let (c, rest) = rest.split_at(np);
    let (d, e) = rest.split_at(np);
    let mut bins = (0..np).map(|i| {
        [
            a[i] as u32,
            b[i] as u32,
            c[i] as u32,
            d[i] as u32,
            e[i] as u32,
        ]
    });
    let cells = aos_blk.chunks_exact_mut(csize).zip(totals);
    if let Some(pres) = present
        && np < n
    {
        for ((cell, &total), &flag) in cells.zip(&pres[..n]) {
            if flag != 0 {
                let Some(vals) = bins.next() else {
                    return false;
                };
                if !write_five_bins_checked(
                    &mut cell[bins_off..bins_off + 20],
                    vals,
                    elide_b,
                    total,
                ) {
                    return false;
                }
            }
        }
    } else {
        assert!(np == n);
        for ((cell, &total), vals) in cells.zip(bins) {
            if !write_five_bins_checked(&mut cell[bins_off..bins_off + 20], vals, elide_b, total) {
                return false;
            }
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn unpack_bins_stream_flat(
    layout: &AosCellLayout,
    data: &[u8],
    codec: u8,
    n: usize,
    rows: &[u64],
    aos_blk: &mut [u8],
    present: &mut Vec<u8>,
    bv: &mut Vec<u64>,
) -> bool {
    if data.is_empty() {
        return true;
    }
    let mut sp = Span::new(data);
    let Some(elide_b) = compact_aos::parse_bins_elide_codec(&mut sp, codec) else {
        return false;
    };
    present.resize(n, 0);
    let Some(np) = get_bitmap_counted(&mut sp, n, &mut present[..n]) else {
        return false;
    };
    if !decode_five_bins_flat(
        &mut sp,
        n,
        np,
        Some(&present[..n]),
        elide_b,
        rows,
        aos_blk,
        layout.cell_size,
        layout.bins_off,
        bv,
    ) {
        return false;
    }
    sp.is_empty()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn ensure_aos_bins_flat(
    layout: &AosCellLayout,
    entries: &[DecodedStreamEntry],
    id_to_idx: &[u8; 256],
    payload: &[u8],
    verified: &mut [bool],
    stats: &mut SoaDecodeStats,
    n: usize,
    rows: &[u64],
    aos_blk: &mut [u8],
    present: &mut Vec<u8>,
    bv: &mut Vec<u64>,
    decoded_bins: &mut bool,
) -> Result<(), SiftError> {
    if *decoded_bins {
        return Ok(());
    }
    if let Some(se) = resolve_stream_fast(
        entries,
        id_to_idx,
        payload,
        SIFT_SOA_STR_BINS,
        verified,
        stats,
    )? && !unpack_bins_stream_flat(
        layout,
        &payload[se.off..se.off + se.len],
        se.codec,
        n,
        rows,
        aos_blk,
        present,
        bv,
    ) {
        return Err(corrupt("invalid soa bins stream"));
    }
    *decoded_bins = true;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn ensure_aos_meas_flat(
    cd: &PreaggCubeDesc,
    layout: &AosCellLayout,
    entries: &[DecodedStreamEntry],
    id_to_idx: &[u8; 256],
    payload: &[u8],
    verified: &mut [bool],
    stats: &mut SoaDecodeStats,
    n: usize,
    m: usize,
    rows: &[u64],
    aos_blk: &mut [u8],
    scratch: &mut DecodeScratch,
    decoded_meas_mask: &mut u32,
) -> Result<(), SiftError> {
    if (*decoded_meas_mask & (1u32 << m)) != 0 {
        return Ok(());
    }
    let se = resolve_stream_fast(entries, id_to_idx, payload, str_meas(m), verified, stats)?;
    let data = se.map_or(&[][..], |e| &payload[e.off..e.off + e.len]);
    let csize = layout.cell_size;
    let m_off = layout.meas_off + m * PreaggMeasure::WIRE_SIZE;
    assert!(aos_blk.len() == n * csize && csize >= m_off + PreaggMeasure::WIRE_SIZE);
    if data.is_empty() {
        let df = layout.default_meas_flags[m];
        if df != 0 {
            for cell in aos_blk.chunks_exact_mut(csize) {
                put_u32_le(cell, m_off + 8, df);
            }
        }
    } else {
        scratch.meas.resize(n, PreaggMeasure::default());
        if !unpack_meas_stream_scratch(
            cd,
            data,
            n,
            m,
            rows,
            &mut scratch.meas[..n],
            &mut scratch.tmp,
            &mut scratch.tmp2,
            &mut scratch.bm,
            &mut scratch.float_sc,
        ) {
            return Err(corrupt("invalid soa measure stream"));
        }
        for (cell, pm) in aos_blk.chunks_exact_mut(csize).zip(&scratch.meas[..n]) {
            write_measure_at(cell, m_off, pm);
        }
    }
    *decoded_meas_mask |= 1u32 << m;
    Ok(())
}

fn unpack_dist_stream_flat(
    layout: &AosCellLayout,
    data: &[u8],
    n: usize,
    slot: usize,
    aos_blk: &mut [u8],
    scratch: &mut DecodeScratch,
) -> bool {
    if data.is_empty() {
        return true;
    }
    let mut sp = Span::new(data);
    scratch.bm.resize(n, 0);
    let Some(np) = get_bitmap_counted(&mut sp, n, &mut scratch.bm[..n]) else {
        return false;
    };
    if np == 0 {
        return sp.is_empty();
    }
    scratch.tmp.resize(np, 0);
    scratch.tmp2.resize(np, 0);
    scratch.tmp3.resize(np, 0);
    scratch.tmp4.resize(np, 0);
    if !get_sub_vec(&mut sp, np, false, &mut scratch.tmp[..np]) {
        return false;
    }
    let all_inline_i64 = scratch.tmp[..np]
        .iter()
        .all(|&m| m == u64::from(SIFT_PDIST_INLINE_I64));
    let all_inline_u32 = scratch.tmp[..np]
        .iter()
        .all(|&m| m == u64::from(SIFT_PDIST_INLINE_U32));
    if !get_sub_vec(&mut sp, np, all_inline_i64, &mut scratch.tmp2[..np]) {
        return false;
    }
    if !all_inline_i64 && !all_inline_u32 {
        if !get_sub_vec(&mut sp, np, false, &mut scratch.tmp3[..np]) {
            return false;
        }
    } else {
        scratch.tmp3[..np].fill(0);
    }
    if !all_inline_u32 && !get_sub_vec(&mut sp, np, false, &mut scratch.tmp4[..np]) {
        return false;
    }
    if !sp.is_empty() {
        return false;
    }
    let csize = layout.cell_size;
    let d_off = layout.dists_off + slot * PreaggDistRef::WIRE_SIZE;
    assert!(aos_blk.len() == n * csize && csize >= d_off + PreaggDistRef::WIRE_SIZE);
    let modes = &scratch.tmp[..np];
    let offs = &scratch.tmp2[..np];
    let lens = &scratch.tmp3[..np];
    let cnts = &scratch.tmp4[..np];
    if np == n {
        for (i, cell) in aos_blk.chunks_exact_mut(csize).enumerate() {
            let cnt = if all_inline_u32 { 1u8 } else { cnts[i] as u8 };
            write_dist_at(
                cell,
                d_off,
                offs[i] as u32,
                lens[i] as u16,
                modes[i] as u8,
                cnt,
            );
        }
    } else {
        let bm = &scratch.bm[..n];
        let mut p = 0usize;
        for (i, cell) in aos_blk.chunks_exact_mut(csize).enumerate() {
            if bm[i] == 0 {
                continue;
            }
            if p >= np {
                return false;
            }
            let cnt = if all_inline_u32 { 1u8 } else { cnts[p] as u8 };
            write_dist_at(
                cell,
                d_off,
                offs[p] as u32,
                lens[p] as u16,
                modes[p] as u8,
                cnt,
            );
            p += 1;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn decode_block_aos(
    cd: &PreaggCubeDesc,
    layout: &AosCellLayout,
    blk: &[u8],
    n: usize,
    spec: Option<&PreaggReadSpec>,
    aos_blk: &mut [u8],
    scratch: &mut DecodeScratch,
    stats: &mut SoaDecodeStats,
) -> Result<(), SiftError> {
    let mut entries = [DecodedStreamEntry::default(); SIFT_SOA_MAX_STREAMS];
    let mut id_to_idx = [u8::MAX; 256];
    let (nent, payload) = parse_block_entries(blk, &mut entries, &mut id_to_idx)?;
    let entries = &entries[..nent];
    let mut verified = [false; SIFT_SOA_MAX_STREAMS];

    scratch.rows.resize(n, 0);
    scratch.flags.resize(n, 0);
    scratch.tmp.resize(n, 0);

    compact_aos::decode_u64_stream_or_zero(
        entries,
        &id_to_idx,
        payload,
        SIFT_SOA_STR_ROWS,
        n,
        &mut verified,
        stats,
        &mut scratch.rows[..n],
        true,
        "invalid soa rows stream",
    )?;
    compact_aos::decode_u64_stream_or_zero(
        entries,
        &id_to_idx,
        payload,
        SIFT_SOA_STR_FLAGS,
        n,
        &mut verified,
        stats,
        &mut scratch.flags[..n],
        true,
        "invalid soa flags stream",
    )?;

    aos_blk.fill(0);
    let csize = layout.cell_size;
    assert!(aos_blk.len() == n * csize && csize >= PreaggGroupHdr::WIRE_SIZE);
    let proj_meas_mask = spec.map_or(u16::MAX, |s| s.meas_mask);
    let mut unproj_default_flags = [(0usize, 0u32); SIFT_PREAGG_MAX_MEAS];
    let mut n_unproj_def = 0usize;
    for m in 0..layout.nmeas {
        if (proj_meas_mask & (1u16 << m)) == 0 && layout.default_meas_flags[m] != 0 {
            let off = layout.meas_off + m * PreaggMeasure::WIRE_SIZE + 8;
            assert!(off + 4 <= csize);
            unproj_default_flags[n_unproj_def] = (off, layout.default_meas_flags[m]);
            n_unproj_def += 1;
        }
    }
    if layout.per_fact && layout.nmeas > 0 {
        assert!(layout.fact_meas_off + layout.nmeas * PreaggMeasure::WIRE_SIZE <= csize);
    }

    let mut flags_or = 0u64;
    let rows_sl = &scratch.rows[..n];
    let flags_sl = &scratch.flags[..n];
    if n_unproj_def == 0 && !layout.per_fact {
        for (cell, (&rv, &fv)) in aos_blk
            .chunks_exact_mut(csize)
            .zip(rows_sl.iter().zip(flags_sl.iter()))
        {
            put_u64_le(cell, 0, rv);
            flags_or |= fv;
            if fv != 0 {
                put_u16_le(cell, 8, (fv & 0xFFFF) as u16);
                cell[10] = ((fv >> 16) & 0xFF) as u8;
            }
        }
    } else {
        for (cell, (&rv, &fv)) in aos_blk
            .chunks_exact_mut(csize)
            .zip(rows_sl.iter().zip(flags_sl.iter()))
        {
            put_u64_le(cell, 0, rv);
            flags_or |= fv;
            if fv != 0 {
                put_u16_le(cell, 8, (fv & 0xFFFF) as u16);
                cell[10] = ((fv >> 16) & 0xFF) as u8;
            }
            for &(off, df) in &unproj_default_flags[..n_unproj_def] {
                put_u32_le(cell, off, df);
            }
            if layout.per_fact {
                for m in 0..layout.nmeas {
                    put_u32_le(
                        cell,
                        layout.fact_meas_off + m * PreaggMeasure::WIRE_SIZE + 8,
                        SIFT_PM_IS_FLOAT,
                    );
                }
            }
        }
    }

    for d in 0..usize::from(cd.ndims) {
        if spec.is_some_and(|s| (s.dim_mask & (1u16 << d)) == 0) {
            continue;
        }
        let Some(se) = resolve_stream_fast(
            entries,
            &id_to_idx,
            payload,
            str_dim(d),
            &mut verified,
            stats,
        )?
        else {
            continue;
        };
        if se.codec == SIFT_SOA_CODEC_OMIT {
            if se.len != 0 {
                return Err(corrupt("invalid soa dim stream"));
            }
            continue;
        }
        let uns = cd.dim_kind_at(d).is_some_and(DimKind::is_unsigned);
        if !decode_u64(
            se.codec,
            &payload[se.off..se.off + se.len],
            n,
            !uns,
            &mut scratch.tmp[..n],
        ) {
            return Err(corrupt("invalid soa dim stream"));
        }
        let key_off = 16 + d * 8;
        assert!(key_off + 8 <= csize);
        let vals = &scratch.tmp[..n];
        if (flags_or & (1u64 << d)) == 0 {
            for (cell, &val) in aos_blk.chunks_exact_mut(csize).zip(vals) {
                put_u64_le(cell, key_off, val);
            }
        } else {
            for (cell, (&fv, &val)) in aos_blk
                .chunks_exact_mut(csize)
                .zip(scratch.flags[..n].iter().zip(vals.iter()))
            {
                if ((fv >> d) & 1) == 0 {
                    put_u64_le(cell, key_off, val);
                }
            }
        }
    }

    let mut decoded_meas_mask = 0u32;
    let mut decoded_bins = false;
    for m in 0..layout.nmeas {
        if (proj_meas_mask & (1u16 << m)) == 0 {
            continue;
        }
        let rows_ref = core::mem::take(&mut scratch.rows);
        let res = ensure_aos_meas_flat(
            cd,
            layout,
            entries,
            &id_to_idx,
            payload,
            &mut verified,
            stats,
            n,
            m,
            &rows_ref[..n],
            aos_blk,
            scratch,
            &mut decoded_meas_mask,
        );
        scratch.rows = rows_ref;
        res?;
    }

    if layout.has_bins && spec.is_none_or(|s| s.need_bins) {
        ensure_aos_bins_flat(
            layout,
            entries,
            &id_to_idx,
            payload,
            &mut verified,
            stats,
            n,
            &scratch.rows[..n],
            aos_blk,
            &mut scratch.bm,
            &mut scratch.tmp,
            &mut decoded_bins,
        )?;
    }

    if layout.per_fact
        && spec.is_none_or(|s| s.need_fact)
        && let Some((codec, data)) = compact_aos::resolve_stream_slice(
            entries,
            &id_to_idx,
            payload,
            SIFT_SOA_STR_FACT,
            &mut verified,
            stats,
        )?
    {
        if codec == SIFT_SOA_CODEC_FACT_SOA {
            let rows_ref = core::mem::take(&mut scratch.rows);
            let res = unpack_fact_columns_flat(
                cd,
                layout,
                data,
                n,
                &rows_ref[..n],
                entries,
                &id_to_idx,
                payload,
                &mut verified,
                stats,
                aos_blk,
                scratch,
                &mut decoded_meas_mask,
                &mut decoded_bins,
            );
            scratch.rows = rows_ref;
            res?;
        } else if codec == SIFT_SOA_CODEC_RAW {
            unpack_aos_present(
                data,
                n,
                &mut scratch.bm,
                aos_blk,
                csize,
                (
                    "raw fact present",
                    "raw fact body",
                    "trailing raw fact bytes",
                ),
                |fsp, cell| unpack_fact_body_into_aos(fsp, cd, layout, cell),
            )?;
        } else {
            return Err(corrupt("unknown fact codec"));
        }
    }

    if layout.nsketches > 0
        && spec.is_none_or(|s| s.sketch_mask != 0)
        && let Some((_, data)) = compact_aos::resolve_stream_slice(
            entries,
            &id_to_idx,
            payload,
            SIFT_SOA_STR_SKETCH,
            &mut verified,
            stats,
        )?
    {
        unpack_aos_present(
            data,
            n,
            &mut scratch.bm,
            aos_blk,
            csize,
            ("sketch present", "sketch body", "trailing sketch bytes"),
            |ssp, cell| unpack_sketch_body_into_aos(ssp, cd, layout, cell),
        )?;
    }

    for slot in 0..layout.ndist {
        if spec.is_some_and(|s| (s.dist_mask & (1u64 << slot)) == 0) {
            continue;
        }
        if let Some((_, data)) = compact_aos::resolve_stream_slice(
            entries,
            &id_to_idx,
            payload,
            str_dist(slot),
            &mut verified,
            stats,
        )? && !unpack_dist_stream_flat(layout, data, n, slot, aos_blk, scratch)
        {
            return Err(corrupt("invalid soa dist stream"));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn unpack_aos_present(
    data: &[u8],
    n: usize,
    bm: &mut Vec<u8>,
    aos_blk: &mut [u8],
    csize: usize,
    errs: (&'static str, &'static str, &'static str),
    mut f: impl FnMut(&mut Span<'_>, &mut [u8]) -> Option<()>,
) -> Result<(), SiftError> {
    compact_aos::unpack_present_stream_records(data, n, bm, errs.0, errs.1, errs.2, |sp, i| {
        f(sp, &mut aos_blk[i * csize..(i + 1) * csize])
    })
}

/// Direct flat-buffer projected AoS decoder for PAG2 v8/v9 SoA granule slices.
///
/// Calls `alloc_buf(total_bytes)` once after block pruning and work-budget gating when
/// `kept_cells > 0`, then decodes every kept block directly into the returned `&mut [u8]`
/// with zero intermediate `PreaggCell` heap structs, zero `encode_aos_into`, and zero
/// output buffer copies.
pub fn soa_gran_unpack_projected_into<'a, F>(
    cd: &PreaggCubeDesc,
    wire: &[u8],
    spec: Option<&PreaggReadSpec>,
    alloc_buf: F,
) -> Result<SoaAosUnpackResult, SiftError>
where
    F: FnOnce(usize) -> Option<&'a mut [u8]>,
{
    let mut stats = SoaDecodeStats::default();
    if wire.is_empty() {
        return Ok(SoaAosUnpackResult {
            ncells: 0,
            pruned_all: false,
            budget_exceeded: false,
            stats,
        });
    }
    let layout = AosCellLayout::from_cube(cd);
    let mut sp = Span::new(wire);
    let slice_kind = sp.read_u8().ok_or_else(|| corrupt("soa slice kind"))?;
    if slice_kind == SIFT_SOA_SLICE_ROW {
        if compact_aos::row_slice_exceeds_budget(spec, sp.remaining()) {
            return Ok(SoaAosUnpackResult {
                ncells: 0,
                pruned_all: false,
                budget_exceeded: true,
                stats,
            });
        }
        stats.blocks_total = 1;
        stats.blocks_decoded = 1;
        stats.stream_bytes_decoded = sp.remaining() as u64;
        let ncells = compact_gran_unpack_into(cd, sp.rest(), alloc_buf)?;
        return Ok(SoaAosUnpackResult {
            ncells,
            pruned_all: false,
            budget_exceeded: false,
            stats,
        });
    }

    let (metas, keep, payload, kept_cells, max_blk_cells, budget_exceeded) =
        compact_aos::block_slice_select(cd, slice_kind, &mut sp, spec, &mut stats)?;
    if budget_exceeded {
        return Ok(SoaAosUnpackResult {
            ncells: 0,
            pruned_all: false,
            budget_exceeded: true,
            stats,
        });
    }
    if kept_cells == 0 {
        return Ok(SoaAosUnpackResult {
            ncells: 0,
            pruned_all: true,
            budget_exceeded: false,
            stats,
        });
    }

    let total_bytes = kept_cells
        .checked_mul(layout.cell_size)
        .ok_or_else(|| corrupt("aos buffer size overflow"))?;
    let aos_buf = alloc_buf(total_bytes).ok_or_else(|| corrupt("aos buffer allocation failed"))?;
    if aos_buf.len() < total_bytes {
        return Err(corrupt("aos buffer shorter than requested"));
    }

    let mut scratch = DecodeScratch::with_capacity(max_blk_cells);
    let mut out_pos = 0usize;
    let csize = layout.cell_size;
    for (b, bm) in metas.iter().enumerate() {
        if !keep[b] {
            continue;
        }
        let n = bm.ncells as usize;
        let b_start = bm.block_off as usize;
        let b_end = b_start + bm.block_len as usize;
        let dst_start = out_pos * csize;
        let dst_end = dst_start + n * csize;
        decode_block_aos(
            cd,
            &layout,
            &payload[b_start..b_end],
            n,
            spec,
            &mut aos_buf[dst_start..dst_end],
            &mut scratch,
            &mut stats,
        )?;
        out_pos += n;
    }

    Ok(SoaAosUnpackResult {
        ncells: kept_cells,
        pruned_all: false,
        budget_exceeded: false,
        stats,
    })
}
