//! Flat-buffer AoS stream decoders (bins, measures, distinct refs, present records)
//! with optional sparse selection (`sel`).

use sift_host::SiftError;

use super::{
    AosCellLayout, DecodeScratch, compact_aos, ensure_len, write_dist_at, write_five_bins_le,
    write_measure_at,
};
use crate::soa::codec::{get_bitmap_counted, get_sub_vec};
use crate::soa::pack::{SIFT_SOA_STR_BINS, str_meas};
use crate::soa::prune::SoaDecodeStats;
use crate::soa_read::{DecodedStreamEntry, resolve_stream_fast, unpack_meas_stream_scratch};
use crate::wire::{
    PreaggCubeDesc, PreaggDistRef, PreaggMeasure, SIFT_PAG_NBINS, SIFT_PDIST_INLINE_I64,
    SIFT_PDIST_INLINE_U32, Span, corrupt,
};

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
    sel: Option<&[u32]>,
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
    let len = (SIFT_PAG_NBINS - usize::from(elide_b.is_some())) * np;
    if bv.len() < len {
        bv.resize(len, 0);
    }
    for stream in bv[..len].chunks_exact_mut(np) {
        if !get_sub_vec(sp, np, false, stream) {
            return false;
        }
    }
    let out_n = sel.map_or(n, |s| s.len());
    assert!(aos_blk.len() == out_n * csize && csize >= bins_off + 20 && totals.len() >= n);
    let (a, rest) = bv[..len].split_at(np);
    let (b, rest) = rest.split_at(np);
    let (c, rest) = rest.split_at(np);
    let (d, e) = rest.split_at(np);
    #[inline(always)]
    fn write_elided<const EB: usize>(dst: &mut [u8], v: [u64; 4], tot: u64) -> bool {
        let sum = v[0]
            .wrapping_add(v[1])
            .wrapping_add(v[2])
            .wrapping_add(v[3]);
        if sum > tot || tot - sum > u64::from(u32::MAX) {
            return false;
        }
        let m = (tot - sum) as u32;
        let [a, b, c, d] = [v[0] as u32, v[1] as u32, v[2] as u32, v[3] as u32];
        let vals = match EB {
            0 => [m, a, b, c, d],
            1 => [a, m, b, c, d],
            2 => [a, b, m, c, d],
            3 => [a, b, c, m, d],
            _ => [a, b, c, d, m],
        };
        write_five_bins_le(dst, vals);
        true
    }
    macro_rules! run_bins {
        (|$dst:ident, $p:ident, $tot:ident| $body:expr) => {{
            if let Some(sel_sl) = sel {
                if let Some(pres) = present
                    && np < n
                {
                    let mut $p = 0usize;
                    let mut si = 0usize;
                    for (i, (&$tot, &flag)) in totals[..n].iter().zip(&pres[..n]).enumerate() {
                        let is_sel = si < sel_sl.len() && sel_sl[si] as usize == i;
                        if flag != 0 {
                            if is_sel {
                                let $dst = &mut aos_blk
                                    [si * csize + bins_off..si * csize + bins_off + 20];
                                if $p >= np || !$body {
                                    return false;
                                }
                            }
                            $p += 1;
                        }
                        if is_sel {
                            si += 1;
                            if si == sel_sl.len() {
                                break;
                            }
                        }
                    }
                } else {
                    assert!(np == n);
                    for (cell, &idx_u) in aos_blk.chunks_exact_mut(csize).zip(sel_sl) {
                        let $p = idx_u as usize;
                        let $tot = totals[$p];
                        let $dst = &mut cell[bins_off..bins_off + 20];
                        if !$body {
                            return false;
                        }
                    }
                }
            } else if let Some(pres) = present
                && np < n
            {
                let mut $p = 0usize;
                for ((cell, &$tot), &flag) in aos_blk
                    .chunks_exact_mut(csize)
                    .zip(&totals[..n])
                    .zip(&pres[..n])
                {
                    if flag != 0 {
                        let $dst = &mut cell[bins_off..bins_off + 20];
                        if $p >= np || !$body {
                            return false;
                        }
                        $p += 1;
                    }
                }
            } else {
                assert!(np == n);
                for ($p, (cell, &$tot)) in aos_blk
                    .chunks_exact_mut(csize)
                    .zip(&totals[..n])
                    .enumerate()
                {
                    let $dst = &mut cell[bins_off..bins_off + 20];
                    if !$body {
                        return false;
                    }
                }
            }
            true
        }};
    }
    match elide_b {
        None => run_bins!(|dst, p, _tot| {
            write_five_bins_le(
                dst,
                [
                    a[p] as u32,
                    b[p] as u32,
                    c[p] as u32,
                    d[p] as u32,
                    e[p] as u32,
                ],
            );
            true
        }),
        Some(0) => run_bins!(|dst, p, t| write_elided::<0>(dst, [a[p], b[p], c[p], d[p]], t)),
        Some(1) => run_bins!(|dst, p, t| write_elided::<1>(dst, [a[p], b[p], c[p], d[p]], t)),
        Some(2) => run_bins!(|dst, p, t| write_elided::<2>(dst, [a[p], b[p], c[p], d[p]], t)),
        Some(3) => run_bins!(|dst, p, t| write_elided::<3>(dst, [a[p], b[p], c[p], d[p]], t)),
        Some(_) => run_bins!(|dst, p, t| write_elided::<4>(dst, [a[p], b[p], c[p], d[p]], t)),
    }
}

#[allow(clippy::too_many_arguments)]
fn unpack_bins_stream_flat(
    layout: &AosCellLayout,
    data: &[u8],
    codec: u8,
    n: usize,
    rows: &[u64],
    sel: Option<&[u32]>,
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
    ensure_len(present, n);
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
        sel,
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
    sel: Option<&[u32]>,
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
        sel,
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
    sel: Option<&[u32]>,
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
    let out_n = sel.map_or(n, |s| s.len());
    assert!(aos_blk.len() == out_n * csize && csize >= m_off + PreaggMeasure::WIRE_SIZE);
    if data.is_empty() {
        let pm = PreaggMeasure {
            flags: layout.default_meas_flags[m],
            ..Default::default()
        };
        for cell in aos_blk.chunks_exact_mut(csize) {
            write_measure_at(cell, m_off, &pm);
        }
    } else {
        ensure_len(&mut scratch.meas, n);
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
        if let Some(sel_sl) = sel {
            let meas_sl = &scratch.meas[..n];
            for (cell, &idx_u) in aos_blk.chunks_exact_mut(csize).zip(sel_sl) {
                write_measure_at(cell, m_off, &meas_sl[idx_u as usize]);
            }
        } else {
            for (cell, pm) in aos_blk.chunks_exact_mut(csize).zip(&scratch.meas[..n]) {
                write_measure_at(cell, m_off, pm);
            }
        }
    }
    *decoded_meas_mask |= 1u32 << m;
    Ok(())
}

pub(super) fn unpack_dist_stream_flat(
    layout: &AosCellLayout,
    data: &[u8],
    n: usize,
    slot: usize,
    sel: Option<&[u32]>,
    aos_blk: &mut [u8],
    scratch: &mut DecodeScratch,
) -> bool {
    if data.is_empty() {
        return true;
    }
    let mut sp = Span::new(data);
    ensure_len(&mut scratch.bm, n);
    let Some(np) = get_bitmap_counted(&mut sp, n, &mut scratch.bm[..n]) else {
        return false;
    };
    if np == 0 {
        return sp.is_empty();
    }
    ensure_len(&mut scratch.tmp, np);
    ensure_len(&mut scratch.tmp2, np);
    ensure_len(&mut scratch.tmp3, np);
    ensure_len(&mut scratch.tmp4, np);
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
    let out_n = sel.map_or(n, |s| s.len());
    assert!(aos_blk.len() == out_n * csize && csize >= d_off + PreaggDistRef::WIRE_SIZE);
    let modes = &scratch.tmp[..np];
    let offs = &scratch.tmp2[..np];
    let lens = &scratch.tmp3[..np];
    let cnts = &scratch.tmp4[..np];
    let write_one = |cell: &mut [u8], idx: usize| {
        let cnt = if all_inline_u32 { 1u8 } else { cnts[idx] as u8 };
        write_dist_at(
            cell,
            d_off,
            offs[idx] as u32,
            lens[idx] as u16,
            modes[idx] as u8,
            cnt,
        );
    };
    if let Some(sel_sl) = sel {
        if np == n {
            for (cell, &idx_u) in aos_blk.chunks_exact_mut(csize).zip(sel_sl) {
                write_one(cell, idx_u as usize);
            }
        } else {
            let bm = &scratch.bm[..n];
            let mut p = 0usize;
            let mut si = 0usize;
            for (i, &present) in bm.iter().enumerate() {
                let is_sel = si < sel_sl.len() && sel_sl[si] as usize == i;
                if present != 0 {
                    if is_sel {
                        if p >= np {
                            return false;
                        }
                        write_one(&mut aos_blk[si * csize..(si + 1) * csize], p);
                    }
                    p += 1;
                }
                if is_sel {
                    si += 1;
                    if si == sel_sl.len() {
                        break;
                    }
                }
            }
        }
    } else if np == n {
        for (i, cell) in aos_blk.chunks_exact_mut(csize).enumerate() {
            write_one(cell, i);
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
            write_one(cell, p);
            p += 1;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(super) fn unpack_aos_present(
    data: &[u8],
    n: usize,
    sel: Option<&[u32]>,
    bm: &mut Vec<u8>,
    aos_blk: &mut [u8],
    csize: usize,
    errs: (&'static str, &'static str, &'static str),
    mut f: impl FnMut(&mut Span<'_>, &mut [u8]) -> Option<()>,
) -> Result<(), SiftError> {
    if let Some(sel_sl) = sel {
        let mut si = 0usize;
        let mut dummy = vec![0u8; csize];
        compact_aos::unpack_present_stream_records(data, n, bm, errs.0, errs.1, errs.2, |sp, i| {
            while si < sel_sl.len() && (sel_sl[si] as usize) < i {
                si += 1;
            }
            if si < sel_sl.len() && sel_sl[si] as usize == i {
                let cell = &mut aos_blk[si * csize..(si + 1) * csize];
                si += 1;
                f(sp, cell)
            } else {
                f(sp, &mut dummy)
            }
        })
    } else {
        compact_aos::unpack_present_stream_records(data, n, bm, errs.0, errs.1, errs.2, |sp, i| {
            f(sp, &mut aos_blk[i * csize..(i + 1) * csize])
        })
    }
}
