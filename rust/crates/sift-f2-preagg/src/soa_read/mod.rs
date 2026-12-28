//! PAG2 v8/v9 SoA block decoder and projected AoS/SoA reader (`src/col/f2/preagg/v2_soa.c`).

mod args;
use args::{DecodeBlockArgs, DecodeSelectedBlocksArgs};
pub(crate) use args::{EnsureAosMeasArgs, UnpackMeasStreamScratchArgs};
pub(crate) mod aos;

pub use aos::soa_gran_unpack_projected_into;

use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

use crate::compact::{unpack_fact_body, unpack_granule, unpack_sketch_body};
use crate::soa::codec::SIFT_SOA_CODEC_ALIAS;
use crate::soa::codec::SIFT_SOA_CODEC_FACT_SOA;
use crate::soa::codec::SIFT_SOA_CODEC_OMIT;
use crate::soa::codec::SIFT_SOA_CODEC_RAW;
use crate::soa::codec::SIFT_SOA_MEAS_FLOAT_SOA;
use crate::soa::codec::SIFT_SOA_MEAS_HAS_SCALE;
use crate::soa::codec::SIFT_SOA_MEAS_HAS_SPECIAL;
use crate::soa::codec::SIFT_SOA_MEAS_HAS_SUM_HI;
use crate::soa::codec::SIFT_SOA_MEAS_IS_FLOAT;
use crate::soa::codec::SIFT_SOA_MEAS_SINGLETON;
use crate::soa::codec::decode_u64;
use crate::soa::codec::get_bitmap;
use crate::soa::codec::get_meas_head_scratch;
use crate::soa::codec::get_present;
use crate::soa::codec::get_sub_vec;
use crate::soa::fact::{FactStreams, unpack_fact_columns};
use crate::soa::float::FloatDecodeScratch;
use crate::soa::float::unpack_float_payload_scratch;
use crate::soa::pack::SIFT_SOA_MAX_STREAMS;
use crate::soa::pack::SIFT_SOA_SLICE_ROW;
use crate::soa::pack::SIFT_SOA_STR_BINS;
use crate::soa::pack::SIFT_SOA_STR_FACT;
use crate::soa::pack::SIFT_SOA_STR_FLAGS;
use crate::soa::pack::SIFT_SOA_STR_ROWS;
use crate::soa::pack::SIFT_SOA_STR_SKETCH;
use crate::soa::pack::str_dim;
use crate::soa::pack::str_dist;
use crate::soa::pack::str_meas;
use crate::soa::prune::PreaggReadSpec;
use crate::soa::prune::SoaDecodeStats;
use crate::wire::{
    DimKind, MeasKind, PreaggBins, PreaggCell, PreaggCubeDesc, PreaggMeasure, SIFT_PAG_NBINS,
    SIFT_PCUBE_PER_FACT, SIFT_PDIST_INLINE_I64, SIFT_PDIST_INLINE_U32, SIFT_PREAGG_MAX_DIMS,
    SIFT_PREAGG_MAX_MEAS, Span, corrupt,
};

/// Columnar decoded granule projection (`SiftPreaggSoaGran`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggSoaGran {
    pub ncells: usize,
    pub row_count: Vec<u64>,
    pub dim_null_mask: Option<Vec<u16>>,
    pub grp_flags: Option<Vec<u8>>,
    pub dim_mask: u16,
    pub dim_i64: [Vec<i64>; SIFT_PREAGG_MAX_DIMS],
    pub dim_u32: [Vec<u32>; SIFT_PREAGG_MAX_DIMS],
    pub meas_mask: u16,
    pub meas: [Vec<PreaggMeasure>; SIFT_PREAGG_MAX_MEAS],
}

impl PreaggSoaGran {
    /// Resets and resizes only active projected columns, preserving existing
    /// `Vec` heap capacities across granules without re-zeroing all 48 `Vec`s.
    pub(crate) fn prepare_for(
        &mut self,
        cd: &PreaggCubeDesc,
        dim_mask: u16,
        meas_mask: u16,
        kept_cells: usize,
    ) {
        self.ncells = kept_cells;
        self.dim_mask = dim_mask;
        self.meas_mask = meas_mask;
        self.row_count.clear();
        self.row_count.resize(kept_cells, 0);
        self.dim_null_mask = None;
        self.grp_flags = None;
        let ndims = usize::from(cd.ndims);
        for d in 0..SIFT_PREAGG_MAX_DIMS {
            self.dim_u32[d].clear();
            self.dim_i64[d].clear();
            if d < ndims && (dim_mask & (1u16 << d)) != 0 {
                if cd.dim_kind_at(d).is_some_and(DimKind::is_dict) {
                    self.dim_u32[d].resize(kept_cells, 0);
                } else {
                    self.dim_i64[d].resize(kept_cells, 0);
                }
            }
        }
        let nmeas = usize::from(cd.nmeasures);
        for m in 0..SIFT_PREAGG_MAX_MEAS {
            self.meas[m].clear();
            if m < nmeas && (meas_mask & (1u16 << m)) != 0 {
                self.meas[m].resize(kept_cells, PreaggMeasure::default());
            }
        }
    }
}

/// Summary of [`soa_gran_unpack_projected_into_soa`].
#[derive(Clone, Debug, Default)]
pub struct SoaReuseResult {
    pub ncells: usize,
    pub pruned_all: bool,
    pub budget_exceeded: bool,
    pub stats: SoaDecodeStats,
}

/// Result of [`soa_gran_unpack_projected`].
#[derive(Clone, Debug)]
pub struct SoaUnpackResult {
    pub cells: Vec<PreaggCell>,
    pub soa: Option<PreaggSoaGran>,
    pub ncells: usize,
    pub pruned_all: bool,
    pub budget_exceeded: bool,
    pub stats: SoaDecodeStats,
}

impl SoaUnpackResult {
    fn empty(pruned_all: bool, budget_exceeded: bool, stats: SoaDecodeStats) -> Self {
        Self {
            cells: Vec::new(),
            soa: None,
            ncells: 0,
            pruned_all,
            budget_exceeded,
            stats,
        }
    }
}

#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct DecodedStreamEntry {
    pub(crate) id: u8,
    pub(crate) codec: u8,
    pub(crate) ref_id: u8,
    pub(crate) off: usize,
    pub(crate) len: usize,
    pub(crate) crc: u32,
}

const _: () = assert!(SIFT_SOA_MAX_STREAMS < u8::MAX as usize);

pub(crate) fn parse_block_entries<'a>(
    blk: &'a [u8],
    entries: &mut [DecodedStreamEntry; SIFT_SOA_MAX_STREAMS],
    id_to_idx: &mut [u8; 256],
) -> Result<(usize, &'a [u8]), SiftError> {
    let mut sp = Span::new(blk);
    let nent = sp.read_varint32().ok_or_else(|| corrupt("soa nent"))? as usize;
    if nent > SIFT_SOA_MAX_STREAMS {
        return Err(corrupt("soa stream count exceeds max"));
    }
    let mut cur_off = 0usize;
    for (idx, slot) in entries.iter_mut().enumerate().take(nent) {
        let id = sp.read_u8().ok_or_else(|| corrupt("soa stream id"))?;
        let codec = sp.read_u8().ok_or_else(|| corrupt("soa stream codec"))?;
        let mut e = DecodedStreamEntry {
            id,
            codec,
            ..DecodedStreamEntry::default()
        };
        if codec == SIFT_SOA_CODEC_ALIAS {
            e.ref_id = sp.read_u8().ok_or_else(|| corrupt("soa alias ref"))?;
        } else if codec != SIFT_SOA_CODEC_OMIT {
            e.len = sp
                .read_varint32()
                .ok_or_else(|| corrupt("soa stream len"))? as usize;
            e.crc = sp.read_u32_le().ok_or_else(|| corrupt("soa stream crc"))?;
            e.off = cur_off;
            cur_off = cur_off
                .checked_add(e.len)
                .ok_or_else(|| corrupt("soa stream offset overflow"))?;
            if cur_off > blk.len() {
                return Err(corrupt("soa stream past block end"));
            }
        }
        *slot = e;
        let id_slot = &mut id_to_idx[usize::from(id)];
        if *id_slot == u8::MAX {
            *id_slot = idx as u8;
        }
    }
    if cur_off != sp.remaining() {
        return Err(corrupt("soa block payload length mismatch"));
    }
    Ok((nent, sp.rest()))
}

fn verify_stream<'a>(
    e: &'a DecodedStreamEntry,
    idx: usize,
    payload: &[u8],
    verified: &mut [bool],
    stats: &mut SoaDecodeStats,
) -> Result<&'a DecodedStreamEntry, SiftError> {
    if e.codec != SIFT_SOA_CODEC_OMIT && e.len > 0 && !verified[idx] {
        let slice = payload
            .get(e.off..e.off + e.len)
            .ok_or_else(|| corrupt("soa stream out of bounds"))?;
        if crc32c(slice) != e.crc {
            return Err(corrupt("soa stream CRC32C mismatch"));
        }
        verified[idx] = true;
        stats.stream_bytes_decoded += e.len as u64;
    }
    Ok(e)
}

pub(crate) fn resolve_stream_fast<'a>(
    entries: &'a [DecodedStreamEntry],
    id_to_idx: &[u8; 256],
    payload: &[u8],
    mut id: u8,
    verified: &mut [bool],
    stats: &mut SoaDecodeStats,
) -> Result<Option<&'a DecodedStreamEntry>, SiftError> {
    for _ in 0..8 {
        let raw = id_to_idx[usize::from(id)];
        if raw == u8::MAX {
            return Ok(None);
        }
        let idx = usize::from(raw);
        if entries[idx].codec != SIFT_SOA_CODEC_ALIAS {
            return verify_stream(&entries[idx], idx, payload, verified, stats).map(Some);
        }
        id = entries[idx].ref_id;
    }
    Err(corrupt("soa alias loop"))
}

fn resolve_stream<'a>(
    entries: &'a [DecodedStreamEntry],
    payload: &[u8],
    mut id: u8,
    verified: &mut [bool],
    stats: &mut SoaDecodeStats,
) -> Result<Option<&'a DecodedStreamEntry>, SiftError> {
    for _ in 0..8 {
        let Some(idx) = entries.iter().position(|e| e.id == id) else {
            return Ok(None);
        };
        if entries[idx].codec != SIFT_SOA_CODEC_ALIAS {
            return verify_stream(&entries[idx], idx, payload, verified, stats).map(Some);
        }
        id = entries[idx].ref_id;
    }
    Err(corrupt("soa alias loop"))
}

pub(crate) fn unpack_meas_stream_scratch(
    UnpackMeasStreamScratchArgs {
        cd,
        data,
        n,
        m,
        rows,
        dst,
        v0,
        v1,
        present,
        float_sc,
    }: UnpackMeasStreamScratchArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    if data.is_empty() {
        let mk = cd.meas_kind_at(m).unwrap_or(MeasKind::Int64);
        dst[..n].fill(PreaggMeasure::default_for_kind(mk));
        return true;
    }
    let mut sp = Span::new(data);
    v0.resize(n, 0);
    v1.resize(n, 0);
    let Some(mflags) =
        get_meas_head_scratch::<true>(&mut sp, n, Some(rows), dst, &mut v0[..n], &mut v1[..n])
    else {
        return false;
    };
    if (mflags & SIFT_SOA_MEAS_IS_FLOAT) == 0 {
        let read_sub = |sp: &mut Span<'_>, signed: bool, buf: &mut [u64]| -> bool {
            get_sub_vec(sp, n, signed, buf)
        };
        if (mflags & SIFT_SOA_MEAS_HAS_SCALE) != 0 {
            if !read_sub(&mut sp, false, &mut v0[..n]) {
                return false;
            }
            for (d, &v) in dst.iter_mut().zip(&v0[..n]) {
                d.scale_or_special = v as u32;
            }
        }
        if !read_sub(&mut sp, true, &mut v0[..n]) {
            return false;
        }
        for (d, &v) in dst.iter_mut().zip(&v0[..n]) {
            if d.count_nonnull > 0 {
                d.words[2] = v;
            }
        }
        if (mflags & SIFT_SOA_MEAS_SINGLETON) != 0 {
            for pm in dst.iter_mut().take(n) {
                if pm.count_nonnull > 0 {
                    let mn = pm.min_i();
                    pm.set_int_parts(mn, if mn < 0 { -1 } else { 0 }, mn, mn);
                }
            }
        } else {
            if !read_sub(&mut sp, false, &mut v0[..n]) {
                return false;
            }
            for (d, &v) in dst.iter_mut().zip(&v0[..n]) {
                if d.count_nonnull > 0 {
                    d.words[3] = (d.min_i() as u64).wrapping_add(v);
                }
            }
            if !read_sub(&mut sp, true, &mut v0[..n]) {
                return false;
            }
            for (d, &v) in dst.iter_mut().zip(&v0[..n]) {
                if d.count_nonnull > 0 {
                    let slo = v as i64;
                    d.words[0] = slo as u64;
                    d.words[1] = (if slo < 0 { -1i64 } else { 0i64 }) as u64;
                }
            }
            if (mflags & SIFT_SOA_MEAS_HAS_SUM_HI) != 0 {
                if !read_sub(&mut sp, true, &mut v0[..n]) {
                    return false;
                }
                for (d, &v) in dst.iter_mut().zip(&v0[..n]) {
                    if d.count_nonnull > 0 {
                        d.words[1] = v;
                    }
                }
            }
        }
    } else {
        if (mflags & SIFT_SOA_MEAS_HAS_SPECIAL) != 0 {
            if !get_sub_vec(&mut sp, n, false, &mut v0[..n]) {
                return false;
            }
            for i in 0..n {
                dst[i].scale_or_special = v0[i] as u32;
            }
        }
        if (mflags & SIFT_SOA_MEAS_FLOAT_SOA) != 0 {
            if !unpack_float_payload_scratch(&mut sp, n, dst, float_sc) {
                return false;
            }
        } else {
            present.resize(n, 0);
            if !get_bitmap(&mut sp, n, &mut present[..n]) {
                return false;
            }
            for i in 0..n {
                if present[i] == 0 {
                    continue;
                }
                if (mflags & SIFT_SOA_MEAS_SINGLETON) != 0 {
                    let Some(v) = sp.read_f64_le() else {
                        return false;
                    };
                    dst[i].set_float_parts(v, 0.0, v, v);
                } else {
                    for w in &mut dst[i].words {
                        let Some(bits) = sp.read_u64_le() else {
                            return false;
                        };
                        *w = bits;
                    }
                }
            }
        }
    }
    sp.is_empty()
}

fn unpack_meas_stream(
    cd: &PreaggCubeDesc,
    data: &[u8],
    n: usize,
    m: usize,
    rows: &[u64],
    dst: &mut [PreaggMeasure],
) -> bool {
    let mut v0 = Vec::new();
    let mut v1 = Vec::new();
    let mut present = Vec::new();
    let mut float_sc = FloatDecodeScratch::default();
    unpack_meas_stream_scratch(UnpackMeasStreamScratchArgs {
        cd,
        data,
        n,
        m,
        rows,
        dst,
        v0: &mut v0,
        v1: &mut v1,
        present: &mut present,
        float_sc: &mut float_sc,
    })
}

fn unpack_bins_stream(data: &[u8], codec: u8, cells: &mut [PreaggCell]) -> bool {
    let n = cells.len();
    if data.is_empty() {
        return true;
    }
    let mut sp = Span::new(data);
    let Some(elide_b) = aos::compact_aos::parse_bins_elide_codec(&mut sp, codec) else {
        return false;
    };
    let Some((present, np)) = get_present(&mut sp, n) else {
        return false;
    };
    let mut bv = vec![0u64; np];
    for b in 0..SIFT_PAG_NBINS {
        if elide_b == Some(b) {
            continue;
        }
        if np > 0 && !get_sub_vec(&mut sp, np, false, &mut bv) {
            return false;
        }
        if np > 0 {
            let mut p = 0usize;
            for (i, c) in cells.iter_mut().enumerate() {
                if present[i] != 0 {
                    let bs = c.bins.get_or_insert_with(PreaggBins::default);
                    bs.n[b] = bv[p] as u32;
                    p += 1;
                }
            }
        }
    }
    if let Some(eb) = elide_b
        && np > 0
    {
        for (i, c) in cells.iter_mut().enumerate() {
            if present[i] == 0 {
                continue;
            }
            let bs = c.bins.get_or_insert_with(PreaggBins::default);
            let mut sum = 0u64;
            for b in 0..SIFT_PAG_NBINS {
                if b != eb {
                    sum += u64::from(bs.n[b]);
                }
            }
            if sum > c.hdr.row_count || c.hdr.row_count - sum > u64::from(u32::MAX) {
                return false;
            }
            bs.n[eb] = (c.hdr.row_count - sum) as u32;
        }
    }
    sp.is_empty()
}

pub(crate) fn ensure_aos_bins(
    entries: &[DecodedStreamEntry],
    payload: &[u8],
    verified: &mut [bool],
    stats: &mut SoaDecodeStats,
    cells: &mut [PreaggCell],
    decoded_bins: &mut bool,
) -> Result<(), SiftError> {
    if *decoded_bins {
        return Ok(());
    }
    if let Some(se) = resolve_stream(entries, payload, SIFT_SOA_STR_BINS, verified, stats)?
        && !unpack_bins_stream(&payload[se.off..se.off + se.len], se.codec, cells)
    {
        return Err(corrupt("invalid soa bins stream"));
    }
    *decoded_bins = true;
    Ok(())
}

pub(crate) fn ensure_aos_meas(
    EnsureAosMeasArgs {
        cd,
        entries,
        payload,
        verified,
        stats,
        m,
        rows,
        cells,
        decoded_meas_mask,
    }: EnsureAosMeasArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    if (*decoded_meas_mask & (1u32 << m)) != 0 {
        return Ok(());
    }
    let se = resolve_stream(entries, payload, str_meas(m), verified, stats)?;
    let data = se.map_or(&[][..], |e| &payload[e.off..e.off + e.len]);
    let mut marr = vec![PreaggMeasure::default(); cells.len()];
    if !unpack_meas_stream(cd, data, cells.len(), m, rows, &mut marr) {
        return Err(corrupt("invalid soa measure stream"));
    }
    for (c, pm) in cells.iter_mut().zip(marr) {
        c.measures[m] = pm;
    }
    *decoded_meas_mask |= 1u32 << m;
    Ok(())
}

fn unpack_dist_stream(data: &[u8], slot: usize, cells: &mut [PreaggCell]) -> bool {
    let n = cells.len();
    if data.is_empty() {
        return true;
    }
    let mut sp = Span::new(data);
    let Some((present, np)) = get_present(&mut sp, n) else {
        return false;
    };
    if np == 0 {
        return sp.is_empty();
    }
    let mut modes = vec![0u64; np];
    let mut offs = vec![0u64; np];
    let mut lens = vec![0u64; np];
    let mut cnts = vec![0u64; np];
    if !get_sub_vec(&mut sp, np, false, &mut modes) {
        return false;
    }
    let all_inline_i64 = modes.iter().all(|&m| m == u64::from(SIFT_PDIST_INLINE_I64));
    let all_inline_u32 = modes.iter().all(|&m| m == u64::from(SIFT_PDIST_INLINE_U32));
    if !get_sub_vec(&mut sp, np, all_inline_i64, &mut offs) {
        return false;
    }
    if !all_inline_i64 && !all_inline_u32 && !get_sub_vec(&mut sp, np, false, &mut lens) {
        return false;
    }
    if !all_inline_u32 && !get_sub_vec(&mut sp, np, false, &mut cnts) {
        return false;
    }
    if !sp.is_empty() {
        return false;
    }
    let mut p = 0usize;
    for (i, c) in cells.iter_mut().enumerate() {
        if present[i] == 0 {
            continue;
        }
        c.dists[slot].mode = modes[p] as u8;
        c.dists[slot].off = offs[p] as u32;
        c.dists[slot].len = lens[p] as u16;
        c.dists[slot].count = if all_inline_u32 { 1 } else { cnts[p] as u8 };
        p += 1;
    }
    true
}

fn decode_block(
    DecodeBlockArgs {
        cd,
        blk,
        n,
        spec,
        aos_dst,
        mut soa_dst,
        cell_base,
        stats,
    }: DecodeBlockArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    let mut entries = [DecodedStreamEntry::default(); SIFT_SOA_MAX_STREAMS];
    let mut id_to_idx = [u8::MAX; 256];
    let (nent, payload) = parse_block_entries(blk, &mut entries, &mut id_to_idx)?;
    let entries = &entries[..nent];
    let mut verified = [false; SIFT_SOA_MAX_STREAMS];

    let mut rows = vec![0u64; n];
    let mut flags_vec = vec![0u64; n];
    let mut tmp_vec = vec![0u64; n];

    aos::compact_aos::decode_u64_stream_or_zero(aos::compact_aos::DecodeU64StreamOrZeroArgs {
        entries,
        id_to_idx: &id_to_idx,
        payload,
        sid: SIFT_SOA_STR_ROWS,
        n,
        verified: &mut verified,
        stats,
        out: &mut rows,
        zero_if_absent: false,
        err_msg: "invalid soa rows stream",
    })?;
    aos::compact_aos::decode_u64_stream_or_zero(aos::compact_aos::DecodeU64StreamOrZeroArgs {
        entries,
        id_to_idx: &id_to_idx,
        payload,
        sid: SIFT_SOA_STR_FLAGS,
        n,
        verified: &mut verified,
        stats,
        out: &mut flags_vec,
        zero_if_absent: false,
        err_msg: "invalid soa flags stream",
    })?;

    let mut aos = aos_dst;
    if let Some(cells) = aos.as_deref_mut() {
        for i in 0..n {
            cells[i].hdr.row_count = rows[i];
            cells[i].hdr.dim_null_mask = (flags_vec[i] & 0xFFFF) as u16;
            cells[i].hdr.flags = ((flags_vec[i] >> 16) & 0xFF) as u8;
        }
    }
    if let Some(soa) = soa_dst.as_deref_mut() {
        soa.row_count[cell_base..cell_base + n].copy_from_slice(&rows);
        for (i, &fv) in flags_vec.iter().enumerate() {
            let nm = (fv & 0xFFFF) as u16;
            let gf = ((fv >> 16) & 0xFF) as u8;
            if nm != 0 && soa.dim_null_mask.is_none() {
                soa.dim_null_mask = Some(vec![0u16; soa.ncells]);
            }
            if let Some(arr) = soa.dim_null_mask.as_mut() {
                arr[cell_base + i] = nm;
            }
            if gf != 0 && soa.grp_flags.is_none() {
                soa.grp_flags = Some(vec![0u8; soa.ncells]);
            }
            if let Some(arr) = soa.grp_flags.as_mut() {
                arr[cell_base + i] = gf;
            }
        }
    }

    for d in 0..usize::from(cd.ndims) {
        if spec.is_some_and(|s| (s.dim_mask & (1u16 << d)) == 0) {
            continue;
        }
        let uns = cd.dim_kind_at(d).is_some_and(DimKind::is_unsigned);
        match resolve_stream_fast(
            entries,
            &id_to_idx,
            payload,
            str_dim(d),
            &mut verified,
            stats,
        )? {
            None => tmp_vec.fill(0),
            Some(se) => {
                if !decode_u64(
                    se.codec,
                    &payload[se.off..se.off + se.len],
                    n,
                    !uns,
                    &mut tmp_vec,
                ) {
                    return Err(corrupt("invalid soa dim stream"));
                }
            }
        }
        if let Some(cells) = aos.as_deref_mut() {
            for i in 0..n {
                if ((cells[i].hdr.dim_null_mask >> d) & 1) == 0 {
                    cells[i].hdr.keys[d] = tmp_vec[i] as i64;
                }
            }
        }
        if let Some(soa) = soa_dst.as_deref_mut() {
            if cd.dim_kind_at(d).is_some_and(DimKind::is_dict) {
                for (i, &val) in tmp_vec.iter().enumerate().take(n) {
                    soa.dim_u32[d][cell_base + i] = val as u32;
                }
            } else {
                for (i, &val) in tmp_vec.iter().enumerate().take(n) {
                    soa.dim_i64[d][cell_base + i] = val as i64;
                }
            }
        }
    }

    let mut decoded_meas_mask = 0u32;
    let mut decoded_bins = false;
    for m in 0..usize::from(cd.nmeasures) {
        if spec.is_some_and(|s| (s.meas_mask & (1u16 << m)) == 0) {
            continue;
        }
        let se = resolve_stream_fast(
            entries,
            &id_to_idx,
            payload,
            str_meas(m),
            &mut verified,
            stats,
        )?;
        let data = se.map_or(&[][..], |e| &payload[e.off..e.off + e.len]);
        if let Some(soa) = soa_dst.as_deref_mut()
            && !unpack_meas_stream(
                cd,
                data,
                n,
                m,
                &rows,
                &mut soa.meas[m][cell_base..cell_base + n],
            )
        {
            return Err(corrupt("invalid soa measure stream"));
        }
        if let Some(cells) = aos.as_deref_mut() {
            let mut marr = vec![PreaggMeasure::default(); n];
            if !unpack_meas_stream(cd, data, n, m, &rows, &mut marr) {
                return Err(corrupt("invalid soa measure stream"));
            }
            for (c, pm) in cells.iter_mut().zip(marr) {
                c.measures[m] = pm;
            }
            decoded_meas_mask |= 1u32 << m;
        }
    }

    if let Some(cells) = aos {
        if cd.bin_meas != 0 && spec.is_none_or(|s| s.need_bins) {
            ensure_aos_bins(
                entries,
                payload,
                &mut verified,
                stats,
                cells,
                &mut decoded_bins,
            )?;
        }
        let mut present_bm = Vec::new();
        if (cd.flags & SIFT_PCUBE_PER_FACT) != 0
            && spec.is_none_or(|s| s.need_fact)
            && let Some((codec, data)) = aos::compact_aos::resolve_stream_slice(
                entries,
                &id_to_idx,
                payload,
                SIFT_SOA_STR_FACT,
                &mut verified,
                stats,
            )?
        {
            if codec == SIFT_SOA_CODEC_FACT_SOA {
                unpack_fact_columns(
                    FactStreams {
                        cd,
                        rows: &rows,
                        entries,
                        payload,
                        verified: &mut verified,
                        stats,
                        decoded_meas_mask: &mut decoded_meas_mask,
                        decoded_bins: &mut decoded_bins,
                    },
                    data,
                    cells,
                )?;
            } else if codec == SIFT_SOA_CODEC_RAW {
                aos::compact_aos::unpack_present_stream_records(
                    data,
                    n,
                    &mut present_bm,
                    "raw fact present",
                    "raw fact body",
                    "trailing raw fact bytes",
                    |fsp, i| unpack_fact_body(fsp, cd, &mut cells[i]),
                )?;
            } else {
                return Err(corrupt("unknown fact codec"));
            }
        }
        if cd.nsketches > 0
            && spec.is_none_or(|s| s.sketch_mask != 0)
            && let Some((_, data)) = aos::compact_aos::resolve_stream_slice(
                entries,
                &id_to_idx,
                payload,
                SIFT_SOA_STR_SKETCH,
                &mut verified,
                stats,
            )?
        {
            aos::compact_aos::unpack_present_stream_records(
                data,
                n,
                &mut present_bm,
                "sketch present",
                "sketch body",
                "trailing sketch bytes",
                |ssp, i| unpack_sketch_body(ssp, cd, &mut cells[i]),
            )?;
        }
        let nd = cd.cell_ndist();
        for slot in 0..nd {
            if spec.is_some_and(|s| (s.dist_mask & (1u64 << slot)) == 0) {
                continue;
            }
            if let Some((_, data)) = aos::compact_aos::resolve_stream_slice(
                entries,
                &id_to_idx,
                payload,
                str_dist(slot),
                &mut verified,
                stats,
            )? && !unpack_dist_stream(data, slot, cells)
            {
                return Err(corrupt("invalid soa dist stream"));
            }
        }
    }
    Ok(())
}

/// Unpacks a PAG2 v8/v9 SoA granule slice with optional column projection, zone-map +
/// Bloom + seek block pruning, and work-budget gating (`sift_preagg_soa_gran_unpack_projected`).
pub fn soa_gran_unpack_projected(
    cd: &PreaggCubeDesc,
    wire: &[u8],
    spec: Option<&PreaggReadSpec>,
) -> Result<SoaUnpackResult, SiftError> {
    let mut stats = SoaDecodeStats::default();
    if wire.is_empty() {
        return Ok(SoaUnpackResult::empty(false, false, stats));
    }
    let mut sp = Span::new(wire);
    let slice_kind = sp.read_u8().ok_or_else(|| corrupt("soa slice kind"))?;
    if slice_kind == SIFT_SOA_SLICE_ROW {
        if aos::compact_aos::row_slice_exceeds_budget(spec, sp.remaining()) {
            return Ok(SoaUnpackResult::empty(false, true, stats));
        }
        stats.blocks_total = 1;
        stats.blocks_decoded = 1;
        stats.stream_bytes_decoded = sp.remaining() as u64;
        let cells = unpack_granule(cd, sp.rest())?;
        let ncells = cells.len();
        return Ok(SoaUnpackResult {
            cells,
            soa: None,
            ncells,
            pruned_all: false,
            budget_exceeded: false,
            stats,
        });
    }
    let (metas, keep, payload, kept_cells, _max_blk_cells, budget_exceeded) =
        aos::compact_aos::block_slice_select(cd, slice_kind, &mut sp, spec, &mut stats)?;
    if budget_exceeded || kept_cells == 0 {
        return Ok(SoaUnpackResult::empty(
            !budget_exceeded,
            budget_exceeded,
            stats,
        ));
    }

    let want_soa = spec.is_some_and(|s| s.soa_only);
    if want_soa {
        let mut g = PreaggSoaGran::default();
        let (dm, mm) = spec.map_or((u16::MAX, u16::MAX), |s| (s.dim_mask, s.meas_mask));
        g.prepare_for(cd, dm, mm, kept_cells);
        decode_selected_blocks(DecodeSelectedBlocksArgs {
            cd,
            metas: &metas,
            keep: &keep,
            payload,
            spec,
            aos_dst: None,
            soa_dst: Some(&mut g),
            stats: &mut stats,
        })?;
        return Ok(SoaUnpackResult {
            cells: Vec::new(),
            soa: Some(g),
            ncells: kept_cells,
            pruned_all: false,
            budget_exceeded: false,
            stats,
        });
    }
    let mut cells = vec![PreaggCell::empty_for_cube(cd); kept_cells];
    decode_selected_blocks(DecodeSelectedBlocksArgs {
        cd,
        metas: &metas,
        keep: &keep,
        payload,
        spec,
        aos_dst: Some(&mut cells),
        soa_dst: None,
        stats: &mut stats,
    })?;
    Ok(SoaUnpackResult {
        cells,
        soa: None,
        ncells: kept_cells,
        pruned_all: false,
        budget_exceeded: false,
        stats,
    })
}

fn decode_selected_blocks(
    DecodeSelectedBlocksArgs {
        cd,
        metas,
        keep,
        payload,
        spec,
        mut aos_dst,
        mut soa_dst,
        stats,
    }: DecodeSelectedBlocksArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    let mut out_pos = 0usize;
    for (b, bm) in metas.iter().enumerate() {
        if !keep[b] {
            continue;
        }
        let n = bm.ncells as usize;
        let b_start = bm.block_off as usize;
        let aos_slice = aos_dst.as_deref_mut().map(|c| &mut c[out_pos..out_pos + n]);
        decode_block(DecodeBlockArgs {
            cd,
            blk: &payload[b_start..b_start + bm.block_len as usize],
            n,
            spec,
            aos_dst: aos_slice,
            soa_dst: soa_dst.as_deref_mut(),
            cell_base: out_pos,
            stats,
        })?;
        out_pos += n;
    }
    Ok(())
}

/// Unpacks a PAG2 v8/v9 SoA granule slice directly into a reusable caller-owned
/// [`PreaggSoaGran`], avoiding per-granule `PreaggSoaGran::default()` and `Vec` churn.
pub fn soa_gran_unpack_projected_into_soa(
    cd: &PreaggCubeDesc,
    wire: &[u8],
    spec: Option<&PreaggReadSpec>,
    soa_dst: &mut PreaggSoaGran,
) -> Result<SoaReuseResult, SiftError> {
    let mut stats = SoaDecodeStats::default();
    if wire.is_empty() {
        return Ok(SoaReuseResult::default());
    }
    let mut sp = Span::new(wire);
    let slice_kind = sp.read_u8().ok_or_else(|| corrupt("soa slice kind"))?;
    let (metas, keep, payload, kept_cells, _max_blk_cells, budget_exceeded) =
        aos::compact_aos::block_slice_select(cd, slice_kind, &mut sp, spec, &mut stats)?;
    if budget_exceeded || kept_cells == 0 {
        return Ok(SoaReuseResult {
            ncells: 0,
            pruned_all: !budget_exceeded,
            budget_exceeded,
            stats,
        });
    }
    let (dm, mm) = spec.map_or((u16::MAX, u16::MAX), |s| (s.dim_mask, s.meas_mask));
    soa_dst.prepare_for(cd, dm, mm, kept_cells);
    decode_selected_blocks(DecodeSelectedBlocksArgs {
        cd,
        metas: &metas,
        keep: &keep,
        payload,
        spec,
        aos_dst: None,
        soa_dst: Some(soa_dst),
        stats: &mut stats,
    })?;
    Ok(SoaReuseResult {
        ncells: kept_cells,
        pruned_all: false,
        budget_exceeded: false,
        stats,
    })
}

pub use aos::compact_aos::soa_gran_lead_keys;
