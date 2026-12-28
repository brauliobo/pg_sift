//! Columnar per-fact (`SIFT_SOA_CODEC_FACT_SOA`) stream encoder and decoder
//! (`src/col/f2/preagg/v2_soa_fact.c`).

mod args;
pub(crate) use args::FactStreams;
use args::UnpackFactBodyStreamsFlatArgs;
use std::collections::HashMap;

use sift_host::SiftError;

use crate::soa::codec::get_bitmap_counted;
use crate::soa::codec::get_present;
use crate::soa::codec::get_sub_vec;
use crate::soa::codec::put_bitmap;
use crate::soa::codec::put_sub_vec;
use crate::soa::float::pack_float_meas;
use crate::soa::float::unpack_float_meas;
use crate::soa::float::unpack_float_meas_scratch;
use crate::soa::pack::SIFT_SOA_FACT_CNT_ALIAS_ROWS;
use crate::soa::pack::SIFT_SOA_FACT_HAS_BINS;
use crate::soa::pack::SIFT_SOA_FACT_HAS_ENUM;
use crate::soa::pack::SIFT_SOA_FACT_HAS_MEAS;
use crate::soa::pack::SIFT_SOA_FACT_MODE_ALIAS_ELEM;
use crate::soa::pack::SIFT_SOA_FACT_MODE_FULL;
use crate::soa::pack::SIFT_SOA_FACT_MODE_MIXED;
use crate::soa::pack::SIFT_SOA_FACT_MODE_OMIT;
use crate::soa::pack::SIFT_SOA_FACT_VALID_MASK;
use crate::soa::pack::bins_pick_elide;
use crate::soa::pack::bins_track_elide;
use crate::soa::prune::SoaDecodeStats;
use crate::soa_read::aos::{
    AosCellLayout, DecodeFiveBinsFlatArgs, DecodeScratch, EnsureAosBinsFlatArgs,
    EnsureAosMeasFlatArgs, copy_within_cells, decode_five_bins_flat, ensure_aos_bins_flat,
    ensure_aos_meas_flat, put_u32_le, put_u64_le, read_five_bins_at, write_five_bins_le,
    write_measure_at,
};
use crate::soa_read::{DecodedStreamEntry, EnsureAosMeasArgs, ensure_aos_bins, ensure_aos_meas};
use crate::wire::{
    MeasKind, PreaggBins, PreaggCell, PreaggCubeDesc, PreaggElemEnum, PreaggMeasure,
    SIFT_PAG_ENUM_SLOTS, SIFT_PAG_NBINS, SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN,
    SIFT_PREAGG_MAX_MEAS, Span, corrupt, put_varint,
};

pub(crate) fn pack_fact_columns(
    cd: &PreaggCubeDesc,
    cells: &[PreaggCell],
    rows: &[u64],
    out: &mut Vec<u8>,
) {
    let n = cells.len();
    let has_enum = (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0;
    let has_enum_nn = (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0;
    let fcnt: Vec<u64> = cells.iter().map(|c| c.fact_count).collect();
    let all_cnt_eq_rows = fcnt == rows;
    let mut any_fact = fcnt.iter().any(|&v| v != 0);
    let mut fact_flags = 0u8;

    let nmeas = usize::from(cd.nmeasures);
    let mut fmeas_mode = [SIFT_SOA_FACT_MODE_OMIT; SIFT_PREAGG_MAX_MEAS];
    for (m, mode_slot) in fmeas_mode.iter_mut().enumerate().take(nmeas) {
        let can_alias = cd.meas_kind_at(m).is_some_and(MeasKind::is_float);
        let mut any_nondefault = false;
        let mut n_eq = 0usize;
        for c in cells {
            if !c.fact_measures[m].is_default(MeasKind::F8) {
                any_nondefault = true;
            }
            if can_alias && c.fact_measures[m] == c.measures[m] {
                n_eq += 1;
            }
        }
        *mode_slot = if !any_nondefault {
            SIFT_SOA_FACT_MODE_OMIT
        } else if n_eq == n {
            SIFT_SOA_FACT_MODE_ALIAS_ELEM
        } else if n_eq > 0 {
            SIFT_SOA_FACT_MODE_MIXED
        } else {
            SIFT_SOA_FACT_MODE_FULL
        };
        if *mode_slot != SIFT_SOA_FACT_MODE_OMIT {
            fact_flags |= SIFT_SOA_FACT_HAS_MEAS;
            any_fact = true;
        }
    }

    let mut fbins_mode = SIFT_SOA_FACT_MODE_OMIT;
    if cd.bin_meas != 0 {
        let mut any_nonzero = false;
        let mut n_eq = 0usize;
        for c in cells {
            let fb = c.fact_bins.unwrap_or_default();
            if fb.is_nonzero() {
                any_nonzero = true;
            }
            if fb == c.bins.unwrap_or_default() {
                n_eq += 1;
            }
        }
        fbins_mode = if !any_nonzero {
            SIFT_SOA_FACT_MODE_OMIT
        } else if n_eq == n {
            SIFT_SOA_FACT_MODE_ALIAS_ELEM
        } else if n_eq > 0 {
            SIFT_SOA_FACT_MODE_MIXED
        } else {
            SIFT_SOA_FACT_MODE_FULL
        };
        if fbins_mode != SIFT_SOA_FACT_MODE_OMIT {
            fact_flags |= SIFT_SOA_FACT_HAS_BINS;
            any_fact = true;
        }
    }

    let mut slot_mask = 0u8;
    if has_enum {
        for c in cells {
            let ee = c.fact_enum.unwrap_or_default();
            let nn = c.fact_enum_nn.unwrap_or([0; SIFT_PAG_ENUM_SLOTS]);
            for (s, &nn_val) in nn.iter().enumerate().take(SIFT_PAG_ENUM_SLOTS) {
                if ee.hash[s] != 0 || ee.cnt[s] != 0 || (has_enum_nn && nn_val != 0) {
                    slot_mask |= 1u8 << s;
                }
            }
        }
        if slot_mask != 0 {
            fact_flags |= SIFT_SOA_FACT_HAS_ENUM;
            any_fact = true;
        }
    }
    if !any_fact {
        return;
    }
    if all_cnt_eq_rows {
        fact_flags |= SIFT_SOA_FACT_CNT_ALIAS_ROWS;
    }
    out.push(fact_flags);
    if !all_cnt_eq_rows {
        put_sub_vec(out, &fcnt, false, false);
    }

    if (fact_flags & SIFT_SOA_FACT_HAS_MEAS) != 0 {
        for &mode in fmeas_mode.iter().take(nmeas) {
            out.push(mode);
        }
        for (m, &mode) in fmeas_mode.iter().enumerate().take(nmeas) {
            match mode {
                SIFT_SOA_FACT_MODE_OMIT | SIFT_SOA_FACT_MODE_ALIAS_ELEM => {}
                SIFT_SOA_FACT_MODE_MIXED => {
                    let mut eq_bm = vec![0u8; n];
                    let mut diff = Vec::new();
                    for (i, c) in cells.iter().enumerate() {
                        if c.fact_measures[m] == c.measures[m] {
                            eq_bm[i] = 1;
                        } else {
                            diff.push(c.fact_measures[m]);
                        }
                    }
                    put_bitmap(&eq_bm, out);
                    pack_float_meas(&diff, None, out);
                }
                _ => {
                    let pms: Vec<_> = cells.iter().map(|c| c.fact_measures[m]).collect();
                    pack_float_meas(&pms, Some(&fcnt), out);
                }
            }
        }
    }

    if (fact_flags & SIFT_SOA_FACT_HAS_BINS) != 0 {
        let mut elide_b = None;
        if fbins_mode == SIFT_SOA_FACT_MODE_FULL {
            let mut sum_eq = true;
            let mut bmin = [u32::MAX; SIFT_PAG_NBINS];
            let mut bmax = [0u32; SIFT_PAG_NBINS];
            for (i, c) in cells.iter().enumerate() {
                let bs = c.fact_bins.unwrap_or_default();
                if !bins_track_elide(&bs, fcnt[i], &mut bmin, &mut bmax) {
                    sum_eq = false;
                    break;
                }
            }
            if sum_eq {
                elide_b = Some(bins_pick_elide(&bmin, &bmax));
            }
        }
        let hdr_byte = fbins_mode | elide_b.map_or(0, |b| ((b as u8) + 1) << 4);
        out.push(hdr_byte);
        if fbins_mode == SIFT_SOA_FACT_MODE_MIXED {
            let mut eq_bm = vec![0u8; n];
            let mut ndiff = 0usize;
            for (i, c) in cells.iter().enumerate() {
                if c.fact_bins.unwrap_or_default() == c.bins.unwrap_or_default() {
                    eq_bm[i] = 1;
                } else {
                    ndiff += 1;
                }
            }
            put_bitmap(&eq_bm, out);
            let mut bv = Vec::with_capacity(ndiff);
            for b in 0..SIFT_PAG_NBINS {
                bv.clear();
                for (i, c) in cells.iter().enumerate() {
                    if eq_bm[i] == 0 {
                        bv.push(u64::from(c.fact_bins.unwrap_or_default().n[b]));
                    }
                }
                put_sub_vec(out, &bv, false, false);
            }
        } else if fbins_mode == SIFT_SOA_FACT_MODE_FULL {
            let mut bv = Vec::with_capacity(n);
            for b in 0..SIFT_PAG_NBINS {
                if elide_b == Some(b) {
                    continue;
                }
                bv.clear();
                for c in cells {
                    bv.push(u64::from(c.fact_bins.unwrap_or_default().n[b]));
                }
                put_sub_vec(out, &bv, false, false);
            }
        }
    }

    if (fact_flags & SIFT_SOA_FACT_HAS_ENUM) != 0 {
        let mut dict: Vec<u64> = Vec::new();
        let mut map: HashMap<u64, u64> = HashMap::new();
        let mut codes: [Vec<u64>; SIFT_PAG_ENUM_SLOTS] = Default::default();
        let mut cnts: [Vec<u64>; SIFT_PAG_ENUM_SLOTS] = Default::default();
        let mut nns: [Vec<u64>; SIFT_PAG_ENUM_SLOTS] = Default::default();
        let mut nn_eq_cnt_mask = if has_enum_nn { slot_mask } else { 0u8 };

        for s in 0..SIFT_PAG_ENUM_SLOTS {
            if (slot_mask & (1u8 << s)) == 0 {
                continue;
            }
            codes[s] = Vec::with_capacity(n);
            cnts[s] = Vec::with_capacity(n);
            if has_enum_nn {
                nns[s] = Vec::with_capacity(n);
            }
        }
        for c in cells {
            let ee = c.fact_enum.unwrap_or_default();
            let nn = c.fact_enum_nn.unwrap_or([0; SIFT_PAG_ENUM_SLOTS]);
            for s in 0..SIFT_PAG_ENUM_SLOTS {
                if (slot_mask & (1u8 << s)) == 0 {
                    continue;
                }
                let h = ee.hash[s];
                let code = if h == 0 {
                    0
                } else if let Some(&existing) = map.get(&h) {
                    existing
                } else {
                    dict.push(h);
                    let next = dict.len() as u64;
                    map.insert(h, next);
                    next
                };
                codes[s].push(code);
                cnts[s].push(u64::from(ee.cnt[s]));
                if has_enum_nn {
                    nns[s].push(u64::from(nn[s]));
                    if nn[s] != ee.cnt[s] {
                        nn_eq_cnt_mask &= !(1u8 << s);
                    }
                }
            }
        }
        out.push(slot_mask);
        if has_enum_nn {
            out.push(nn_eq_cnt_mask);
        }
        put_varint(out, dict.len() as u64);
        for &h in &dict {
            out.extend_from_slice(&h.to_le_bytes());
        }
        for s in 0..SIFT_PAG_ENUM_SLOTS {
            if (slot_mask & (1u8 << s)) == 0 {
                continue;
            }
            put_sub_vec(out, &codes[s], false, false);
            put_sub_vec(out, &cnts[s], false, false);
            if has_enum_nn && (nn_eq_cnt_mask & (1u8 << s)) == 0 {
                put_sub_vec(out, &nns[s], false, false);
            }
        }
    }
}

fn read_fact_meas_modes(
    sp: &mut Span<'_>,
    cd: &PreaggCubeDesc,
    nmeas: usize,
) -> Result<[u8; SIFT_PREAGG_MAX_MEAS], SiftError> {
    let mut modes = [0u8; SIFT_PREAGG_MAX_MEAS];
    for (m, slot) in modes.iter_mut().enumerate().take(nmeas) {
        let mode = sp.read_u8().ok_or_else(|| corrupt("fact meas mode"))?;
        if mode > SIFT_SOA_FACT_MODE_FULL
            || (matches!(
                mode,
                SIFT_SOA_FACT_MODE_ALIAS_ELEM | SIFT_SOA_FACT_MODE_MIXED
            ) && !cd.meas_kind_at(m).is_some_and(MeasKind::is_float))
        {
            return Err(corrupt("invalid fact meas mode"));
        }
        *slot = mode;
    }
    Ok(modes)
}

fn read_fact_bins_header(sp: &mut Span<'_>) -> Result<(u8, Option<usize>), SiftError> {
    let mut fbins_mode = sp.read_u8().ok_or_else(|| corrupt("fact bins mode"))?;
    let mut elide_b = None;
    if (fbins_mode >> 4) != 0 {
        let eb = usize::from((fbins_mode >> 4) - 1);
        fbins_mode &= 0x0F;
        if fbins_mode != SIFT_SOA_FACT_MODE_FULL || eb >= SIFT_PAG_NBINS {
            return Err(corrupt("invalid fact bins elide tag"));
        }
        elide_b = Some(eb);
    }
    if fbins_mode == SIFT_SOA_FACT_MODE_OMIT || fbins_mode > SIFT_SOA_FACT_MODE_FULL {
        return Err(corrupt("invalid fact bins mode"));
    }
    Ok((fbins_mode, elide_b))
}

fn read_fact_enum_header(
    sp: &mut Span<'_>,
    n: usize,
    has_enum_nn: bool,
) -> Result<(u8, u8, Vec<u64>), SiftError> {
    let slot_mask = sp.read_u8().ok_or_else(|| corrupt("fact enum slot_mask"))?;
    if slot_mask == 0 || (slot_mask >> SIFT_PAG_ENUM_SLOTS) != 0 {
        return Err(corrupt("invalid fact enum slot_mask"));
    }
    let nn_eq_cnt_mask = if has_enum_nn {
        let m = sp.read_u8().ok_or_else(|| corrupt("fact enum nn_mask"))?;
        if (m & !slot_mask) != 0 {
            return Err(corrupt("invalid fact enum nn_mask"));
        }
        m
    } else {
        0
    };
    let dict_n = sp
        .read_varint32()
        .ok_or_else(|| corrupt("fact enum dict_n"))? as usize;
    if dict_n > n * SIFT_PAG_ENUM_SLOTS || dict_n > sp.remaining() / 8 {
        return Err(corrupt("invalid fact enum dict size"));
    }
    let mut dict = Vec::with_capacity(dict_n);
    for _ in 0..dict_n {
        dict.push(sp.read_u64_le().ok_or_else(|| corrupt("fact enum dict"))?);
    }
    Ok((slot_mask, nn_eq_cnt_mask, dict))
}

fn with_scratch_eq_mask(
    sp: &mut Span<'_>,
    n: usize,
    scratch: &mut DecodeScratch,
    bm_err: &'static str,
    inv_err: &'static str,
    body: impl FnOnce(&mut Span<'_>, &[u8], usize, &mut DecodeScratch) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let mut eq_bm = core::mem::take(&mut scratch.bm2);
    let res = read_mixed_eq_mask_into(sp, n, &mut eq_bm, bm_err, inv_err)
        .and_then(|ndiff| body(sp, &eq_bm, ndiff, scratch));
    scratch.bm2 = eq_bm;
    res
}

impl FactStreams<'_> {
    fn ensure_meas(&mut self, m: usize, cells: &mut [PreaggCell]) -> Result<(), SiftError> {
        ensure_aos_meas(EnsureAosMeasArgs {
            cd: self.cd,
            entries: self.entries,
            payload: self.payload,
            verified: self.verified,
            stats: self.stats,
            m,
            rows: self.rows,
            cells,
            decoded_meas_mask: self.decoded_meas_mask,
        })
    }
    fn ensure_bins(&mut self, cells: &mut [PreaggCell]) -> Result<(), SiftError> {
        ensure_aos_bins(
            self.entries,
            self.payload,
            self.verified,
            self.stats,
            cells,
            self.decoded_bins,
        )
    }
    fn ensure_meas_flat(
        &mut self,
        layout: &AosCellLayout,
        id_to_idx: &[u8; 256],
        m: usize,
        aos_blk: &mut [u8],
        scratch: &mut DecodeScratch,
    ) -> Result<(), SiftError> {
        ensure_aos_meas_flat(EnsureAosMeasFlatArgs {
            cd: self.cd,
            layout,
            entries: self.entries,
            id_to_idx,
            payload: self.payload,
            verified: self.verified,
            stats: self.stats,
            n: self.rows.len(),
            m,
            rows: self.rows,
            aos_blk,
            scratch,
            decoded_meas_mask: self.decoded_meas_mask,
        })
    }
    fn ensure_bins_flat(
        &mut self,
        layout: &AosCellLayout,
        id_to_idx: &[u8; 256],
        aos_blk: &mut [u8],
        scratch: &mut DecodeScratch,
    ) -> Result<(), SiftError> {
        ensure_aos_bins_flat(EnsureAosBinsFlatArgs {
            layout,
            entries: self.entries,
            id_to_idx,
            payload: self.payload,
            verified: self.verified,
            stats: self.stats,
            n: self.rows.len(),
            rows: self.rows,
            aos_blk,
            present: &mut scratch.bm,
            bv: &mut scratch.tmp,
            decoded_bins: self.decoded_bins,
        })
    }
}

fn read_fact_flags(sp: &mut Span<'_>, has_bins: bool, has_enum: bool) -> Result<u8, SiftError> {
    let fact_flags = sp.read_u8().ok_or_else(|| corrupt("fact flags"))?;
    if (fact_flags & !SIFT_SOA_FACT_VALID_MASK) != 0
        || ((fact_flags & SIFT_SOA_FACT_HAS_BINS) != 0 && !has_bins)
        || ((fact_flags & SIFT_SOA_FACT_HAS_ENUM) != 0 && !has_enum)
    {
        return Err(corrupt("invalid fact_soa flags"));
    }
    Ok(fact_flags)
}

pub(crate) fn unpack_fact_columns(
    mut streams: FactStreams<'_>,
    data: &[u8],
    cells: &mut [PreaggCell],
) -> Result<(), SiftError> {
    let cd = streams.cd;
    let rows = streams.rows;
    let n = cells.len();
    if data.is_empty() {
        return Ok(());
    }
    let has_enum = (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0;
    let has_enum_nn = (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0;
    let mut sp = Span::new(data);
    let fact_flags = read_fact_flags(&mut sp, cd.bin_meas != 0, has_enum)?;
    let mut fcnt = vec![0u64; n];
    if (fact_flags & SIFT_SOA_FACT_CNT_ALIAS_ROWS) != 0 {
        fcnt.copy_from_slice(rows);
    } else if !get_sub_vec(&mut sp, n, false, &mut fcnt) {
        return Err(corrupt("invalid fact_count subvec"));
    }
    for (c, &fc) in cells.iter_mut().zip(&fcnt) {
        c.fact_count = fc;
    }

    if (fact_flags & SIFT_SOA_FACT_HAS_MEAS) != 0 {
        let nmeas = usize::from(cd.nmeasures);
        let modes = read_fact_meas_modes(&mut sp, cd, nmeas)?;
        for (m, &mode) in modes.iter().enumerate().take(nmeas) {
            match mode {
                SIFT_SOA_FACT_MODE_OMIT => {}
                SIFT_SOA_FACT_MODE_ALIAS_ELEM => {
                    streams.ensure_meas(m, cells)?;
                    for c in cells.iter_mut() {
                        c.fact_measures[m] = c.measures[m];
                    }
                }
                SIFT_SOA_FACT_MODE_MIXED => {
                    let (eq_bm, ndiff) = read_mixed_eq_mask(
                        &mut sp,
                        n,
                        "fact meas eq_bm",
                        "invalid mixed fact meas mask",
                    )?;
                    streams.ensure_meas(m, cells)?;
                    let mut pms = vec![PreaggMeasure::default(); ndiff];
                    if !unpack_float_meas(&mut sp, ndiff, None, &mut pms) {
                        return Err(corrupt("invalid mixed fact float meas"));
                    }
                    let mut p = 0usize;
                    for (i, c) in cells.iter_mut().enumerate() {
                        if eq_bm[i] != 0 {
                            c.fact_measures[m] = c.measures[m];
                        } else {
                            c.fact_measures[m] = pms[p];
                            p += 1;
                        }
                    }
                }
                _ => {
                    let mut pms = vec![PreaggMeasure::default(); n];
                    if !unpack_float_meas(&mut sp, n, Some(&fcnt), &mut pms) {
                        return Err(corrupt("invalid full fact float meas"));
                    }
                    for (c, pm) in cells.iter_mut().zip(pms) {
                        c.fact_measures[m] = pm;
                    }
                }
            }
        }
    }

    if (fact_flags & SIFT_SOA_FACT_HAS_BINS) != 0 {
        let (fbins_mode, elide_b) = read_fact_bins_header(&mut sp)?;
        match fbins_mode {
            SIFT_SOA_FACT_MODE_ALIAS_ELEM => {
                streams.ensure_bins(cells)?;
                for c in cells.iter_mut() {
                    c.fact_bins = c.bins;
                }
            }
            SIFT_SOA_FACT_MODE_MIXED => {
                let (eq_bm, ndiff) = read_mixed_eq_mask(
                    &mut sp,
                    n,
                    "fact bins eq_bm",
                    "invalid mixed fact bins mask",
                )?;
                streams.ensure_bins(cells)?;
                for (i, c) in cells.iter_mut().enumerate() {
                    if eq_bm[i] != 0 {
                        c.fact_bins = c.bins;
                    }
                }
                let mut bv = vec![0u64; ndiff];
                for b in 0..SIFT_PAG_NBINS {
                    if !get_sub_vec(&mut sp, ndiff, false, &mut bv) {
                        return Err(corrupt("invalid mixed fact bins subvec"));
                    }
                    let mut p = 0usize;
                    for (i, c) in cells.iter_mut().enumerate() {
                        if eq_bm[i] == 0 {
                            let fb = c.fact_bins.get_or_insert_with(PreaggBins::default);
                            fb.n[b] = bv[p] as u32;
                            p += 1;
                        }
                    }
                }
            }
            _ => {
                let mut bv = vec![0u64; n];
                for b in 0..SIFT_PAG_NBINS {
                    if elide_b == Some(b) {
                        continue;
                    }
                    if !get_sub_vec(&mut sp, n, false, &mut bv) {
                        return Err(corrupt("invalid full fact bins subvec"));
                    }
                    for (i, c) in cells.iter_mut().enumerate() {
                        let fb = c.fact_bins.get_or_insert_with(PreaggBins::default);
                        fb.n[b] = bv[i] as u32;
                    }
                }
                if let Some(eb) = elide_b {
                    for (i, c) in cells.iter_mut().enumerate() {
                        let fb = c.fact_bins.get_or_insert_with(PreaggBins::default);
                        let mut sum = 0u64;
                        for b in 0..SIFT_PAG_NBINS {
                            if b != eb {
                                sum += u64::from(fb.n[b]);
                            }
                        }
                        if sum > fcnt[i] || fcnt[i] - sum > u64::from(u32::MAX) {
                            return Err(corrupt("invalid elided fact bin reconstruction"));
                        }
                        fb.n[eb] = (fcnt[i] - sum) as u32;
                    }
                }
            }
        }
    }

    if (fact_flags & SIFT_SOA_FACT_HAS_ENUM) != 0 {
        let (slot_mask, nn_eq_cnt_mask, dict) = read_fact_enum_header(&mut sp, n, has_enum_nn)?;
        let mut codes = vec![0u64; n];
        let mut cnts = vec![0u64; n];
        let mut nns = if has_enum_nn {
            vec![0u64; n]
        } else {
            Vec::new()
        };
        for s in 0..SIFT_PAG_ENUM_SLOTS {
            if (slot_mask & (1u8 << s)) == 0 {
                continue;
            }
            if !get_sub_vec(&mut sp, n, false, &mut codes)
                || !get_sub_vec(&mut sp, n, false, &mut cnts)
            {
                return Err(corrupt("invalid fact enum code/cnt stream"));
            }
            if has_enum_nn
                && (nn_eq_cnt_mask & (1u8 << s)) == 0
                && !get_sub_vec(&mut sp, n, false, &mut nns)
            {
                return Err(corrupt("invalid fact enum nn stream"));
            }
            for (i, c) in cells.iter_mut().enumerate() {
                if codes[i] > dict.len() as u64 {
                    return Err(corrupt("fact enum code out of range"));
                }
                let ee = c.fact_enum.get_or_insert_with(PreaggElemEnum::default);
                ee.hash[s] = if codes[i] > 0 {
                    dict[(codes[i] as usize) - 1]
                } else {
                    0
                };
                ee.cnt[s] = cnts[i] as u32;
                if has_enum_nn {
                    let nn_arr = c.fact_enum_nn.get_or_insert([0; SIFT_PAG_ENUM_SLOTS]);
                    nn_arr[s] = if (nn_eq_cnt_mask & (1u8 << s)) != 0 {
                        cnts[i] as u32
                    } else {
                        nns[i] as u32
                    };
                }
            }
        }
    }
    if !sp.is_empty() {
        return Err(corrupt("trailing bytes in fact_soa stream"));
    }
    Ok(())
}

fn read_mixed_eq_mask(
    sp: &mut Span<'_>,
    n: usize,
    mask_err: &str,
    range_err: &str,
) -> Result<(Vec<u8>, usize), SiftError> {
    let (eq_bm, neq) = get_present(sp, n).ok_or_else(|| corrupt(mask_err))?;
    if neq == 0 || neq >= n {
        return Err(corrupt(range_err));
    }
    Ok((eq_bm, n - neq))
}

fn read_mixed_eq_mask_into(
    sp: &mut Span<'_>,
    n: usize,
    eq_bm: &mut Vec<u8>,
    mask_err: &str,
    range_err: &str,
) -> Result<usize, SiftError> {
    eq_bm.resize(n, 0);
    let neq = get_bitmap_counted(sp, n, &mut eq_bm[..n]).ok_or_else(|| corrupt(mask_err))?;
    if neq == 0 || neq >= n {
        return Err(corrupt(range_err));
    }
    Ok(n - neq)
}

pub(crate) fn unpack_fact_columns_flat(
    streams: FactStreams<'_>,
    layout: &AosCellLayout,
    data: &[u8],
    id_to_idx: &[u8; 256],
    aos_blk: &mut [u8],
    scratch: &mut DecodeScratch,
) -> Result<(), SiftError> {
    if data.is_empty() {
        return Ok(());
    }
    let n = streams.rows.len();
    let has_enum = layout.has_enum;
    let csize = layout.cell_size;
    let mut sp = Span::new(data);
    let fact_flags = read_fact_flags(&mut sp, layout.has_bins, has_enum)?;

    let alias_rows = (fact_flags & SIFT_SOA_FACT_CNT_ALIAS_ROWS) != 0;
    let mut fcnt_owned = core::mem::take(&mut scratch.fcnt);
    let fcnt: &[u64] = if alias_rows {
        streams.rows
    } else {
        if fcnt_owned.len() < n {
            fcnt_owned.resize(n, 0);
        }
        if !get_sub_vec(&mut sp, n, false, &mut fcnt_owned[..n]) {
            scratch.fcnt = fcnt_owned;
            return Err(corrupt("invalid fact_count subvec"));
        }
        &fcnt_owned[..n]
    };
    assert!(aos_blk.len() == n * csize && csize >= layout.fact_off + 8);
    for (cell, &fc) in aos_blk.chunks_exact_mut(csize).zip(fcnt) {
        put_u64_le(cell, layout.fact_off, fc);
    }

    let res = unpack_fact_body_streams_flat(UnpackFactBodyStreamsFlatArgs {
        streams,
        layout,
        sp: &mut sp,
        fact_flags,
        fcnt,
        id_to_idx,
        aos_blk,
        scratch,
    });
    scratch.fcnt = fcnt_owned;
    res?;

    if !sp.is_empty() {
        return Err(corrupt("trailing bytes in fact_soa stream"));
    }
    Ok(())
}

fn unpack_fact_body_streams_flat(
    UnpackFactBodyStreamsFlatArgs {
        mut streams,
        layout,
        sp,
        fact_flags,
        fcnt,
        id_to_idx,
        aos_blk,
        scratch,
    }: UnpackFactBodyStreamsFlatArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    let cd = streams.cd;
    let rows = streams.rows;
    let n = rows.len();
    let has_enum_nn = layout.has_enum_nn;
    let csize = layout.cell_size;
    assert!(aos_blk.len() == n * csize);
    if (fact_flags & SIFT_SOA_FACT_HAS_MEAS) != 0 {
        let modes = read_fact_meas_modes(sp, cd, layout.nmeas)?;
        for (m, &mode) in modes.iter().enumerate().take(layout.nmeas) {
            let src_off = layout.meas_off + m * PreaggMeasure::WIRE_SIZE;
            let dst_off = layout.fact_meas_off + m * PreaggMeasure::WIRE_SIZE;
            match mode {
                SIFT_SOA_FACT_MODE_OMIT => {}
                SIFT_SOA_FACT_MODE_ALIAS_ELEM => {
                    streams.ensure_meas_flat(layout, id_to_idx, m, aos_blk, scratch)?;
                    copy_within_cells(aos_blk, csize, src_off, dst_off, PreaggMeasure::WIRE_SIZE);
                }
                SIFT_SOA_FACT_MODE_MIXED => {
                    let mut eq_bm = core::mem::take(&mut scratch.bm2);
                    let res = read_mixed_eq_mask_into(
                        sp,
                        n,
                        &mut eq_bm,
                        "fact meas eq_bm",
                        "invalid mixed fact meas mask",
                    )
                    .and_then(|ndiff| {
                        streams.ensure_meas_flat(layout, id_to_idx, m, aos_blk, scratch)?;
                        if scratch.meas.len() < ndiff {
                            scratch.meas.resize(ndiff, PreaggMeasure::default());
                        }
                        if !unpack_float_meas_scratch(
                            sp,
                            ndiff,
                            None,
                            &mut scratch.meas[..ndiff],
                            &mut scratch.float_sc,
                        ) {
                            return Err(corrupt("invalid mixed fact float meas"));
                        }
                        assert!(
                            csize >= src_off + PreaggMeasure::WIRE_SIZE
                                && csize >= dst_off + PreaggMeasure::WIRE_SIZE
                        );
                        let meas_sl = &scratch.meas[..ndiff];
                        let eq_sl = &eq_bm[..n];
                        let mut p = 0usize;
                        for (cell, &eq) in aos_blk.chunks_exact_mut(csize).zip(eq_sl) {
                            if eq != 0 {
                                cell.copy_within(
                                    src_off..src_off + PreaggMeasure::WIRE_SIZE,
                                    dst_off,
                                );
                            } else {
                                if p >= ndiff {
                                    return Err(corrupt("invalid mixed fact float meas"));
                                }
                                write_measure_at(cell, dst_off, &meas_sl[p]);
                                p += 1;
                            }
                        }
                        Ok(())
                    });
                    scratch.bm2 = eq_bm;
                    res?;
                }
                _ => {
                    if scratch.meas.len() < n {
                        scratch.meas.resize(n, PreaggMeasure::default());
                    }
                    if !unpack_float_meas_scratch(
                        sp,
                        n,
                        Some(fcnt),
                        &mut scratch.meas[..n],
                        &mut scratch.float_sc,
                    ) {
                        return Err(corrupt("invalid full fact float meas"));
                    }
                    assert!(csize >= dst_off + PreaggMeasure::WIRE_SIZE);
                    for (cell, pm) in aos_blk.chunks_exact_mut(csize).zip(&scratch.meas[..n]) {
                        write_measure_at(cell, dst_off, pm);
                    }
                }
            }
        }
    }

    if (fact_flags & SIFT_SOA_FACT_HAS_BINS) != 0 {
        let (fbins_mode, elide_b) = read_fact_bins_header(sp)?;
        let bins_off = layout.bins_off;
        let fbins_off = layout.fact_bins_off;
        match fbins_mode {
            SIFT_SOA_FACT_MODE_ALIAS_ELEM => {
                streams.ensure_bins_flat(layout, id_to_idx, aos_blk, scratch)?;
                copy_within_cells(aos_blk, csize, bins_off, fbins_off, PreaggBins::WIRE_SIZE);
            }
            SIFT_SOA_FACT_MODE_MIXED => {
                with_scratch_eq_mask(
                    sp,
                    n,
                    scratch,
                    "fact bins eq_bm",
                    "invalid mixed fact bins mask",
                    |sp, eq_bm, ndiff, scratch| {
                        streams.ensure_bins_flat(layout, id_to_idx, aos_blk, scratch)?;
                        if scratch.tmp.len() < SIFT_PAG_NBINS * ndiff {
                            scratch.tmp.resize(SIFT_PAG_NBINS * ndiff, 0);
                        }
                        for b in 0..SIFT_PAG_NBINS {
                            if !get_sub_vec(
                                sp,
                                ndiff,
                                false,
                                &mut scratch.tmp[b * ndiff..(b + 1) * ndiff],
                            ) {
                                return Err(corrupt("invalid mixed fact bins subvec"));
                            }
                        }
                        assert!(
                            csize >= bins_off + PreaggBins::WIRE_SIZE
                                && csize >= fbins_off + PreaggBins::WIRE_SIZE
                        );
                        let bv_sl = &scratch.tmp[..SIFT_PAG_NBINS * ndiff];
                        let mut p = 0usize;
                        for (cell, &eq) in aos_blk.chunks_exact_mut(csize).zip(&eq_bm[..n]) {
                            if eq != 0 {
                                cell.copy_within(
                                    bins_off..bins_off + PreaggBins::WIRE_SIZE,
                                    fbins_off,
                                );
                            } else {
                                if p >= ndiff {
                                    return Err(corrupt("invalid mixed fact bins subvec"));
                                }
                                write_five_bins_le(
                                    &mut cell[fbins_off..fbins_off + 20],
                                    read_five_bins_at(bv_sl, ndiff, p),
                                );
                                p += 1;
                            }
                        }
                        Ok(())
                    },
                )?;
            }
            _ => {
                if !decode_five_bins_flat(DecodeFiveBinsFlatArgs {
                    sp,
                    n,
                    np: n,
                    present: None,
                    elide_b,
                    totals: fcnt,
                    aos_blk,
                    csize,
                    bins_off: fbins_off,
                    bv: &mut scratch.tmp,
                }) {
                    return Err(corrupt("invalid full fact bins subvec"));
                }
            }
        }
    }

    if (fact_flags & SIFT_SOA_FACT_HAS_ENUM) != 0 {
        let (slot_mask, nn_eq_cnt_mask, dict) = read_fact_enum_header(sp, n, has_enum_nn)?;
        if scratch.tmp.len() < n {
            scratch.tmp.resize(n, 0);
        }
        if scratch.tmp2.len() < n {
            scratch.tmp2.resize(n, 0);
        }
        if has_enum_nn && scratch.tmp3.len() < n {
            scratch.tmp3.resize(n, 0);
        }
        assert!(
            csize >= layout.fact_enum_off + 48
                && (!has_enum_nn || csize >= layout.fact_enum_nn_off + 16)
        );
        for s in 0..SIFT_PAG_ENUM_SLOTS {
            if (slot_mask & (1u8 << s)) == 0 {
                continue;
            }
            if !get_sub_vec(sp, n, false, &mut scratch.tmp[..n])
                || !get_sub_vec(sp, n, false, &mut scratch.tmp2[..n])
            {
                return Err(corrupt("invalid fact enum code/cnt stream"));
            }
            let nn_eq = (nn_eq_cnt_mask & (1u8 << s)) != 0;
            if has_enum_nn && !nn_eq && !get_sub_vec(sp, n, false, &mut scratch.tmp3[..n]) {
                return Err(corrupt("invalid fact enum nn stream"));
            }
            let h_off = layout.fact_enum_off + s * 8;
            let c_off = layout.fact_enum_off + 32 + s * 4;
            let nn_off = layout.fact_enum_nn_off + s * 4;
            let codes = &scratch.tmp[..n];
            let cnts = &scratch.tmp2[..n];
            let nns = if has_enum_nn && !nn_eq {
                &scratch.tmp3[..n]
            } else {
                &[][..]
            };
            let dlen = dict.len() as u64;
            if codes.iter().copied().max().unwrap_or(0) > dlen {
                return Err(corrupt("fact enum code out of range"));
            }
            if !has_enum_nn {
                for ((cell, &code), &cnt_u) in aos_blk.chunks_exact_mut(csize).zip(codes).zip(cnts)
                {
                    let h = if code > 0 {
                        dict[(code as usize) - 1]
                    } else {
                        0
                    };
                    put_u64_le(cell, h_off, h);
                    put_u32_le(cell, c_off, cnt_u as u32);
                }
            } else if nn_eq {
                for ((cell, &code), &cnt_u) in aos_blk.chunks_exact_mut(csize).zip(codes).zip(cnts)
                {
                    let h = if code > 0 {
                        dict[(code as usize) - 1]
                    } else {
                        0
                    };
                    let cnt = cnt_u as u32;
                    put_u64_le(cell, h_off, h);
                    put_u32_le(cell, c_off, cnt);
                    put_u32_le(cell, nn_off, cnt);
                }
            } else {
                for (((cell, &code), &cnt_u), &nn_u) in aos_blk
                    .chunks_exact_mut(csize)
                    .zip(codes)
                    .zip(cnts)
                    .zip(nns)
                {
                    let h = if code > 0 {
                        dict[(code as usize) - 1]
                    } else {
                        0
                    };
                    put_u64_le(cell, h_off, h);
                    put_u32_le(cell, c_off, cnt_u as u32);
                    put_u32_le(cell, nn_off, nn_u as u32);
                }
            }
        }
    }
    Ok(())
}
