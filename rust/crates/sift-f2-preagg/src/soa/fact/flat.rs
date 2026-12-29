//! Flat-buffer AoS decoder for `SIFT_SOA_CODEC_FACT_SOA` streams with
//! lazy projection skipping (`proj_meas_mask`, `need_bins`) and sparse
//! cell materialization (`sel`).

use sift_host::SiftError;

use super::{
    FactStreams, read_fact_bins_header, read_fact_enum_header, read_fact_flags,
    read_fact_meas_modes, read_mixed_eq_mask_into, with_scratch_eq_mask,
};
use crate::soa::codec::{get_sub_vec, skip_sub_vec};
use crate::soa::float::{skip_float_meas, unpack_float_meas_scratch};
use crate::soa::pack::{
    SIFT_SOA_FACT_CNT_ALIAS_ROWS, SIFT_SOA_FACT_HAS_BINS, SIFT_SOA_FACT_HAS_ENUM,
    SIFT_SOA_FACT_HAS_MEAS, SIFT_SOA_FACT_MODE_ALIAS_ELEM, SIFT_SOA_FACT_MODE_MIXED,
    SIFT_SOA_FACT_MODE_OMIT,
};
use crate::soa_read::aos::{
    AosCellLayout, DecodeScratch, copy_within_cells, decode_five_bins_flat, put_u32_le, put_u64_le,
    read_five_bins_at, write_five_bins_le, write_measure_at,
};
use crate::wire::{
    PreaggBins, PreaggMeasure, SIFT_PAG_ENUM_SLOTS, SIFT_PAG_NBINS, Span, corrupt,
};

#[allow(clippy::too_many_arguments)]
fn write_mixed_cells(
    aos_blk: &mut [u8],
    csize: usize,
    eq_sl: &[u8],
    ndiff: usize,
    sel: Option<&[u32]>,
    err_msg: &'static str,
    mut on_eq: impl FnMut(&mut [u8]),
    mut on_diff: impl FnMut(&mut [u8], usize),
) -> Result<(), SiftError> {
    let mut p = 0usize;
    if let Some(sel_sl) = sel {
        let mut si = 0usize;
        for (i, &eq) in eq_sl.iter().enumerate() {
            if si < sel_sl.len() && sel_sl[si] as usize == i {
                let cell = &mut aos_blk[si * csize..(si + 1) * csize];
                if eq != 0 {
                    on_eq(cell);
                } else {
                    if p >= ndiff {
                        return Err(corrupt(err_msg));
                    }
                    on_diff(cell, p);
                }
                si += 1;
                if si == sel_sl.len() {
                    break;
                }
            }
            if eq == 0 {
                p += 1;
            }
        }
    } else {
        for (cell, &eq) in aos_blk.chunks_exact_mut(csize).zip(eq_sl) {
            if eq != 0 {
                on_eq(cell);
            } else {
                if p >= ndiff {
                    return Err(corrupt(err_msg));
                }
                on_diff(cell, p);
                p += 1;
            }
        }
    }
    Ok(())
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
    let out_n = streams.sel.map_or(n, |s| s.len());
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
    assert!(aos_blk.len() == out_n * csize && csize >= layout.fact_off + 8);
    if let Some(sel) = streams.sel {
        for (cell, &idx) in aos_blk.chunks_exact_mut(csize).zip(sel) {
            put_u64_le(cell, layout.fact_off, fcnt[idx as usize]);
        }
    } else {
        for (cell, &fc) in aos_blk.chunks_exact_mut(csize).zip(fcnt) {
            put_u64_le(cell, layout.fact_off, fc);
        }
    }

    let res = unpack_fact_body_streams_flat(
        streams, layout, &mut sp, fact_flags, fcnt, id_to_idx, aos_blk, scratch,
    );
    scratch.fcnt = fcnt_owned;
    res?;

    if !sp.is_empty() {
        return Err(corrupt("trailing bytes in fact_soa stream"));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn unpack_fact_body_streams_flat(
    mut streams: FactStreams<'_>,
    layout: &AosCellLayout,
    sp: &mut Span<'_>,
    fact_flags: u8,
    fcnt: &[u64],
    id_to_idx: &[u8; 256],
    aos_blk: &mut [u8],
    scratch: &mut DecodeScratch,
) -> Result<(), SiftError> {
    let cd = streams.cd;
    let n = streams.rows.len();
    let sel = streams.sel;
    let out_n = sel.map_or(n, |s| s.len());
    let has_enum_nn = layout.has_enum_nn;
    let csize = layout.cell_size;
    assert!(aos_blk.len() == out_n * csize);

    if (fact_flags & SIFT_SOA_FACT_HAS_MEAS) != 0 {
        let modes = read_fact_meas_modes(sp, cd, layout.nmeas)?;
        for (m, &mode) in modes.iter().enumerate().take(layout.nmeas) {
            if (streams.proj_meas_mask & (1u16 << m)) == 0 {
                match mode {
                    SIFT_SOA_FACT_MODE_OMIT | SIFT_SOA_FACT_MODE_ALIAS_ELEM => {}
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
                            if !skip_float_meas(sp, ndiff, &mut scratch.bm) {
                                return Err(corrupt("invalid mixed fact float meas"));
                            }
                            Ok(())
                        });
                        scratch.bm2 = eq_bm;
                        res?;
                    }
                    _ => {
                        if !skip_float_meas(sp, n, &mut scratch.bm) {
                            return Err(corrupt("invalid full fact float meas"));
                        }
                    }
                }
                continue;
            }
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
                        write_mixed_cells(
                            aos_blk,
                            csize,
                            &eq_bm[..n],
                            ndiff,
                            sel,
                            "invalid mixed fact float meas",
                            |cell| {
                                cell.copy_within(
                                    src_off..src_off + PreaggMeasure::WIRE_SIZE,
                                    dst_off,
                                );
                            },
                            |cell, p| write_measure_at(cell, dst_off, &meas_sl[p]),
                        )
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
                    if let Some(sel_sl) = sel {
                        let meas_sl = &scratch.meas[..n];
                        for (cell, &idx) in aos_blk.chunks_exact_mut(csize).zip(sel_sl) {
                            write_measure_at(cell, dst_off, &meas_sl[idx as usize]);
                        }
                    } else {
                        for (cell, pm) in aos_blk.chunks_exact_mut(csize).zip(&scratch.meas[..n]) {
                            write_measure_at(cell, dst_off, pm);
                        }
                    }
                }
            }
        }
    }

    if (fact_flags & SIFT_SOA_FACT_HAS_BINS) != 0 {
        let (fbins_mode, elide_b) = read_fact_bins_header(sp)?;
        if !streams.need_bins {
            match fbins_mode {
                SIFT_SOA_FACT_MODE_ALIAS_ELEM => {}
                SIFT_SOA_FACT_MODE_MIXED => {
                    with_scratch_eq_mask(
                        sp,
                        n,
                        scratch,
                        "fact bins eq_bm",
                        "invalid mixed fact bins mask",
                        |sp, _eq_bm, _ndiff, _scratch| {
                            for _ in 0..SIFT_PAG_NBINS {
                                if !skip_sub_vec(sp) {
                                    return Err(corrupt("invalid mixed fact bins subvec"));
                                }
                            }
                            Ok(())
                        },
                    )?;
                }
                _ => {
                    let nstreams = SIFT_PAG_NBINS - usize::from(elide_b.is_some());
                    for _ in 0..nstreams {
                        if !skip_sub_vec(sp) {
                            return Err(corrupt("invalid full fact bins subvec"));
                        }
                    }
                }
            }
        } else {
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
                            write_mixed_cells(
                                aos_blk,
                                csize,
                                &eq_bm[..n],
                                ndiff,
                                sel,
                                "invalid mixed fact bins subvec",
                                |cell| {
                                    cell.copy_within(
                                        bins_off..bins_off + PreaggBins::WIRE_SIZE,
                                        fbins_off,
                                    );
                                },
                                |cell, p| {
                                    write_five_bins_le(
                                        &mut cell[fbins_off..fbins_off + 20],
                                        read_five_bins_at(bv_sl, ndiff, p),
                                    );
                                },
                            )
                        },
                    )?;
                }
                _ => {
                    if !decode_five_bins_flat(
                        sp,
                        n,
                        n,
                        None,
                        elide_b,
                        fcnt,
                        sel,
                        aos_blk,
                        csize,
                        fbins_off,
                        &mut scratch.tmp,
                    ) {
                        return Err(corrupt("invalid full fact bins subvec"));
                    }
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
            if let Some(sel_sl) = sel {
                for (cell, &idx_u) in aos_blk.chunks_exact_mut(csize).zip(sel_sl) {
                    let i = idx_u as usize;
                    let code = codes[i];
                    let h = if code > 0 {
                        dict[(code as usize) - 1]
                    } else {
                        0
                    };
                    let cnt = cnts[i] as u32;
                    put_u64_le(cell, h_off, h);
                    put_u32_le(cell, c_off, cnt);
                    if has_enum_nn {
                        put_u32_le(cell, nn_off, if nn_eq { cnt } else { nns[i] as u32 });
                    }
                }
            } else if !has_enum_nn {
                for ((cell, &code), &cnt_u) in
                    aos_blk.chunks_exact_mut(csize).zip(codes).zip(cnts)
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
                for ((cell, &code), &cnt_u) in
                    aos_blk.chunks_exact_mut(csize).zip(codes).zip(cnts)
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
