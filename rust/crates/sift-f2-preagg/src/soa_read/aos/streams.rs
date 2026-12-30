//! Flat-buffer AoS stream decoders (bins, measures, distinct refs, present records)
//! with optional sparse selection (`sel`).

use sift_host::SiftError;

use super::{
    AosCellLayout, DecodeScratch, compact_aos, ensure_len, write_dist_at, write_five_bins_le,
    write_measure_at, write_measures_into_aos,
};
use crate::soa::codec::{
    SIFT_SOA_MEAS_FLOAT_SOA, SIFT_SOA_MEAS_IS_FLOAT, get_bitmap_counted, get_sub_vec, skip_sub_vec,
};
use crate::soa::float::{
    bitmap_count_and_select_ranks, get_sub_vec_sparse, peek_sub_vec_const,
    unpack_float_meas_sparse_scratch,
};
use crate::soa::pack::{SIFT_SOA_STR_BINS, SIFT_SOA_STR_ROWS, str_meas};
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
    totals_sparse: bool,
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
    let out_n = sel.map_or(n, |s| s.len());
    assert!(
        aos_blk.len() == out_n * csize
            && csize >= bins_off + 20
            && if totals_sparse {
                sel.is_some() && totals.len() >= out_n
            } else {
                totals.len() >= n
            }
    );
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
    let nstreams = SIFT_PAG_NBINS - usize::from(elide_b.is_some());
    let decode_streams =
        |sp: &mut Span<'_>, bv: &mut Vec<u64>, stride: usize, sel_p: Option<&[u32]>| -> bool {
            let len = nstreams * stride;
            if bv.len() < len {
                bv.resize(len, 0);
            }
            for stream in bv[..len].chunks_exact_mut(stride) {
                let ok = match sel_p {
                    Some(s) => get_sub_vec_sparse(sp, np, false, s, stream),
                    None => get_sub_vec(sp, np, false, stream),
                };
                if !ok {
                    return false;
                }
            }
            true
        };
    if let Some(sel_sl) = sel
        && sel_sl.len() * 2 < np
    {
        let mut sel_si = Vec::with_capacity(sel_sl.len());
        let mut sel_p = Vec::with_capacity(sel_sl.len());
        if let Some(pres) = present
            && np < n
        {
            let mut p = 0u32;
            let mut si = 0usize;
            for (i, &flag) in pres[..n].iter().enumerate() {
                let is_sel = si < sel_sl.len() && sel_sl[si] as usize == i;
                if flag != 0 {
                    if is_sel {
                        if (p as usize) >= np {
                            return false;
                        }
                        sel_si.push(si as u32);
                        sel_p.push(p);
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
        } else {
            assert!(np == n);
            for (si, &idx_u) in sel_sl.iter().enumerate() {
                sel_si.push(si as u32);
                sel_p.push(idx_u);
            }
        }
        let k = sel_p.len();
        if k == 0 {
            return (0..nstreams).all(|_| skip_sub_vec(sp));
        }
        if !decode_streams(sp, bv, k, Some(&sel_p)) {
            return false;
        }
        let (a, b, c, d, e) = (
            &bv[..k],
            &bv[k..2 * k],
            &bv[2 * k..3 * k],
            &bv[3 * k..4 * k],
            &bv[4 * k..nstreams * k],
        );
        for (ki, &si_u) in sel_si.iter().enumerate() {
            let si = si_u as usize;
            let dst = &mut aos_blk[si * csize + bins_off..si * csize + bins_off + 20];
            let tot = if totals_sparse {
                totals[si]
            } else {
                totals[sel_sl[si] as usize]
            };
            let ok = match elide_b {
                None => {
                    write_five_bins_le(
                        dst,
                        [
                            a[ki] as u32,
                            b[ki] as u32,
                            c[ki] as u32,
                            d[ki] as u32,
                            e[ki] as u32,
                        ],
                    );
                    true
                }
                Some(0) => write_elided::<0>(dst, [a[ki], b[ki], c[ki], d[ki]], tot),
                Some(1) => write_elided::<1>(dst, [a[ki], b[ki], c[ki], d[ki]], tot),
                Some(2) => write_elided::<2>(dst, [a[ki], b[ki], c[ki], d[ki]], tot),
                Some(3) => write_elided::<3>(dst, [a[ki], b[ki], c[ki], d[ki]], tot),
                Some(_) => write_elided::<4>(dst, [a[ki], b[ki], c[ki], d[ki]], tot),
            };
            if !ok {
                return false;
            }
        }
        return true;
    }
    if !decode_streams(sp, bv, np, None) {
        return false;
    }
    let (a, b, c, d, e) = (
        &bv[..np],
        &bv[np..2 * np],
        &bv[2 * np..3 * np],
        &bv[3 * np..4 * np],
        &bv[4 * np..nstreams * np],
    );
    macro_rules! run_bins {
        (|$dst:ident, $p:ident, $tot:ident| $body:expr) => {{
            if let Some(sel_sl) = sel {
                if let Some(pres) = present
                    && np < n
                {
                    let mut $p = 0usize;
                    let mut si = 0usize;
                    for (i, &flag) in pres[..n].iter().enumerate() {
                        let is_sel = si < sel_sl.len() && sel_sl[si] as usize == i;
                        if flag != 0 {
                            if is_sel {
                                let $tot = if totals_sparse { totals[si] } else { totals[i] };
                                let $dst =
                                    &mut aos_blk[si * csize + bins_off..si * csize + bins_off + 20];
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
                    for (si, (cell, &idx_u)) in
                        aos_blk.chunks_exact_mut(csize).zip(sel_sl).enumerate()
                    {
                        let $p = idx_u as usize;
                        let $tot = if totals_sparse {
                            totals[si]
                        } else {
                            totals[$p]
                        };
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
    rows_sparse: bool,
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
        rows_sparse,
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
    rows_sparse: bool,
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
        rows_sparse,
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
    rows_sparse: bool,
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
    } else if let Some(sel_sl) = sel
        && sel_sl.len() * 2 < n
        && (data[0] & (SIFT_SOA_MEAS_IS_FLOAT | SIFT_SOA_MEAS_FLOAT_SOA))
            == (SIFT_SOA_MEAS_IS_FLOAT | SIFT_SOA_MEAS_FLOAT_SOA)
    {
        let k = sel_sl.len();
        ensure_len(&mut scratch.meas, k);
        if !unpack_float_meas_sparse_scratch(
            data,
            n,
            rows,
            rows_sparse,
            sel_sl,
            &mut scratch.meas[..k],
            &mut scratch.float_sc,
        ) {
            return Err(corrupt("invalid soa measure stream"));
        }
        write_measures_into_aos(aos_blk, csize, m_off, &scratch.meas[..k], None);
    } else {
        ensure_len(&mut scratch.meas, n);
        let dense_rows_owned = if rows_sparse {
            let mut buf = core::mem::take(&mut scratch.tmp4);
            ensure_len(&mut buf, n);
            compact_aos::decode_u64_stream_or_zero(
                entries,
                id_to_idx,
                payload,
                SIFT_SOA_STR_ROWS,
                n,
                verified,
                stats,
                &mut buf[..n],
                true,
                "invalid soa rows stream",
            )?;
            Some(buf)
        } else {
            None
        };
        let dense_rows = dense_rows_owned.as_deref().map_or(rows, |b| &b[..n]);
        let ok = unpack_meas_stream_scratch(
            cd,
            data,
            n,
            m,
            dense_rows,
            &mut scratch.meas[..n],
            &mut scratch.tmp,
            &mut scratch.tmp2,
            &mut scratch.bm,
            &mut scratch.float_sc,
        );
        if let Some(buf) = dense_rows_owned {
            scratch.tmp4 = buf;
        }
        if !ok {
            return Err(corrupt("invalid soa measure stream"));
        }
        write_measures_into_aos(aos_blk, csize, m_off, &scratch.meas[..n], sel);
    }
    *decoded_meas_mask |= 1u32 << m;
    Ok(())
}

fn read_dist_modes(
    sp: &mut Span<'_>,
    np: usize,
    tmp: &mut Vec<u64>,
) -> Option<(Option<u64>, bool, bool)> {
    let const_mode = peek_sub_vec_const(sp, false)?;
    if let Some(m) = const_mode {
        return Some((
            Some(m),
            m == u64::from(SIFT_PDIST_INLINE_I64),
            m == u64::from(SIFT_PDIST_INLINE_U32),
        ));
    }
    ensure_len(tmp, np);
    if !get_sub_vec(sp, np, false, &mut tmp[..np]) {
        return None;
    }
    let (mut ai64, mut au32) = (true, true);
    for &m in &tmp[..np] {
        ai64 &= m == u64::from(SIFT_PDIST_INLINE_I64);
        au32 &= m == u64::from(SIFT_PDIST_INLINE_U32);
        if !ai64 && !au32 {
            break;
        }
    }
    Some((None, ai64, au32))
}

fn read_dist_opt_subvec(
    sp: &mut Span<'_>,
    np: usize,
    sel_p: Option<&[u32]>,
    buf: &mut Vec<u64>,
) -> Option<Option<u64>> {
    let cv = peek_sub_vec_const(sp, false)?;
    if cv.is_none() {
        let out_len = sel_p.map_or(np, |s| s.len());
        ensure_len(buf, out_len);
        let ok = match sel_p {
            Some(s) => get_sub_vec_sparse(sp, np, false, s, &mut buf[..out_len]),
            None => get_sub_vec(sp, np, false, &mut buf[..out_len]),
        };
        if !ok {
            return None;
        }
    }
    Some(cv)
}

fn read_dist_lens_and_cnts(
    sp: &mut Span<'_>,
    np: usize,
    sel_k: Option<usize>,
    has_lens: bool,
    all_inline_u32: bool,
    scratch: &mut DecodeScratch,
) -> Option<(Option<u64>, Option<u64>)> {
    let sel_p = sel_k.map(|k| &scratch.float_sc.sel_p[..k]);
    let const_len = if has_lens {
        read_dist_opt_subvec(sp, np, sel_p, &mut scratch.tmp3)?
    } else {
        Some(0)
    };
    let const_cnt = if all_inline_u32 {
        Some(1)
    } else {
        read_dist_opt_subvec(sp, np, sel_p, &mut scratch.tmp4)?
    };
    sp.is_empty().then_some((const_len, const_cnt))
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
    let csize = layout.cell_size;
    let d_off = layout.dists_off + slot * PreaggDistRef::WIRE_SIZE;
    let out_n = sel.map_or(n, |s| s.len());
    assert!(aos_blk.len() == out_n * csize && csize >= d_off + PreaggDistRef::WIRE_SIZE);
    let mut sp = Span::new(data);

    // Sparse path: avoid expanding the n-bit bitmap and decode only selected present cells.
    if let Some(sel_sl) = sel
        && sel_sl.len() * 2 < n
    {
        let Some(np) = bitmap_count_and_select_ranks(
            &mut sp,
            n,
            sel_sl,
            &mut scratch.float_sc.sel_si,
            &mut scratch.float_sc.sel_p,
        ) else {
            return false;
        };
        if np == 0 {
            return sp.is_empty();
        }
        let Some((const_mode, all_inline_i64, all_inline_u32)) =
            read_dist_modes(&mut sp, np, &mut scratch.tmp)
        else {
            return false;
        };
        let has_lens = !all_inline_i64 && !all_inline_u32;
        let k = scratch.float_sc.sel_p.len();
        if k == 0 {
            return skip_sub_vec(&mut sp)
                && (!has_lens || skip_sub_vec(&mut sp))
                && (all_inline_u32 || skip_sub_vec(&mut sp))
                && sp.is_empty();
        }
        let sel_p = &scratch.float_sc.sel_p[..k];
        ensure_len(&mut scratch.tmp2, k);
        if !get_sub_vec_sparse(&mut sp, np, all_inline_i64, sel_p, &mut scratch.tmp2[..k]) {
            return false;
        }
        let Some((const_len, const_cnt)) =
            read_dist_lens_and_cnts(&mut sp, np, Some(k), has_lens, all_inline_u32, scratch)
        else {
            return false;
        };
        let (modes, offs, lens, cnts) = (
            &scratch.tmp,
            &scratch.tmp2[..k],
            &scratch.tmp3,
            &scratch.tmp4,
        );
        for (ki, (&si_u, &p_u)) in scratch
            .float_sc
            .sel_si
            .iter()
            .zip(scratch.float_sc.sel_p.iter())
            .enumerate()
        {
            let si = si_u as usize;
            write_dist_at(
                &mut aos_blk[si * csize..(si + 1) * csize],
                d_off,
                offs[ki] as u32,
                const_len.unwrap_or_else(|| lens[ki]) as u16,
                const_mode.unwrap_or_else(|| modes[p_u as usize]) as u8,
                const_cnt.unwrap_or_else(|| cnts[ki]) as u8,
            );
        }
        return true;
    }

    ensure_len(&mut scratch.bm, n);
    let Some(np) = get_bitmap_counted(&mut sp, n, &mut scratch.bm[..n]) else {
        return false;
    };
    if np == 0 {
        return sp.is_empty();
    }
    let Some((const_mode, all_inline_i64, all_inline_u32)) =
        read_dist_modes(&mut sp, np, &mut scratch.tmp)
    else {
        return false;
    };
    ensure_len(&mut scratch.tmp2, np);
    if !get_sub_vec(&mut sp, np, all_inline_i64, &mut scratch.tmp2[..np]) {
        return false;
    }
    let Some((const_len, const_cnt)) = read_dist_lens_and_cnts(
        &mut sp,
        np,
        None,
        !all_inline_i64 && !all_inline_u32,
        all_inline_u32,
        scratch,
    ) else {
        return false;
    };
    let (modes, offs, lens, cnts) = (
        &scratch.tmp,
        &scratch.tmp2[..np],
        &scratch.tmp3,
        &scratch.tmp4,
    );
    let write_one = |cell: &mut [u8], idx: usize| {
        write_dist_at(
            cell,
            d_off,
            offs[idx] as u32,
            const_len.unwrap_or_else(|| lens[idx]) as u16,
            const_mode.unwrap_or_else(|| modes[idx]) as u8,
            const_cnt.unwrap_or_else(|| cnts[idx]) as u8,
        );
    };
    if let Some(sel_sl) = sel {
        if np == n {
            for (cell, &idx_u) in aos_blk.chunks_exact_mut(csize).zip(sel_sl) {
                write_one(cell, idx_u as usize);
            }
        } else {
            let bm = &scratch.bm[..n];
            let (mut p, mut si) = (0usize, 0usize);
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
            si += sel_sl[si..]
                .iter()
                .take_while(|&&s| (s as usize) < i)
                .count();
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
