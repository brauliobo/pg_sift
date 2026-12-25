//! Dense-stream compressed filter evaluators for numeric, dictionary, FSST,
//! and string chunks (`src/col/granule/filter.c` & `cfilt/str_simd.c`).

use sift_codec::{AlpRd, CcChunk, f8_key};
use sift_host::{Host, SiftError};
use sift_shred::LikeVerdict;

use crate::cfilt::{
    CFILT_DENSE_WORDS, CfResult, CfStats, CfTest, cf_bool, clear_tail_slice, filter_cc_live,
    invert_slice,
};
use crate::dec::OpenedChunk;
use crate::filter::{
    CfiltPred, CfiltResult, ColOp, ColStore, DictPredCache, PredVal, eval_str_pred_single,
};
use crate::framed::{frame_strs, frames_int_filter, open_cc_blob};
use crate::{
    CENC_ALP, CENC_ALP_RD, CENC_BOOL_BITS, CENC_FLOAT_BSS, CENC_FLOAT_RAW, CENC_INT_CONST,
    CENC_INT_DELTA, CENC_INT_FOR, CENC_NUM64, CENC_RLE, CENC_STR_BLOCK, ENC_PART_DICT, FRAME_ROWS,
    bit_words, corrupt, read_i64_le,
};

fn dense_result_live(
    dense: &mut [u64],
    live: Option<&[u64]>,
    nn: usize,
    _live_nn: usize,
) -> CfiltResult {
    cf_to_cfilt(crate::cfilt::finish_live(dense, live, nn))
}

fn cf_to_cfilt(res: CfResult) -> CfiltResult {
    match res {
        CfResult::False => CfiltResult::AllFalse,
        CfResult::True => CfiltResult::AllTrue,
        CfResult::Bits => CfiltResult::Bits,
        CfResult::Unsupported => CfiltResult::Unsupported,
    }
}

fn cascade_has_nan(cc: &CcChunk<'_>) -> bool {
    cc.min() < f8_key(f64::NEG_INFINITY) || cc.max() > f8_key(f64::INFINITY)
}

fn frame_is_live(live: Option<&[u64]>, base: usize, nn: usize) -> bool {
    let Some(l) = live else {
        return true;
    };
    let w0 = base >> 6;
    let w1 = (w0 + (FRAME_ROWS >> 6)).min(bit_words(nn));
    l[w0..w1].iter().any(|&w| w != 0)
}

fn float_dense<H: Host>(
    c: &OpenedChunk<'_>,
    test: &CfTest<'_>,
    live: Option<&[u64]>,
    live_nn: usize,
    dense: &mut [u64],
    mut stats: Option<&mut CfStats>,
    host: &H,
) -> Result<CfiltResult, SiftError> {
    let nn = c.nnonnull;
    let nw = bit_words(nn);
    dense[..nw].fill(0);
    let rd = if c.enc == CENC_ALP_RD {
        Some(AlpRd::open(c.body(), nn as u32)?)
    } else {
        None
    };
    let mut fbuf = [0.0f64; FRAME_ROWS];
    let mut base = 0usize;
    while base < nn {
        let cnt = FRAME_ROWS.min(nn - base);
        if !frame_is_live(live, base, nn) {
            if let Some(st) = stats.as_deref_mut() {
                st.blocks_skipped += 1;
            }
            base += FRAME_ROWS;
            continue;
        }
        if let Some(st) = stats.as_deref_mut() {
            st.blocks_touched += 1;
            st.blocks_decoded += 1;
        }
        if let Some(alp_rd) = &rd {
            alp_rd.decode_range(base as u32, &mut fbuf[..cnt])?;
        } else {
            c.decode_f8_range(base, base + cnt, &mut fbuf[..cnt], host)?;
        }
        for (i, &val) in fbuf[..cnt].iter().enumerate() {
            if !val.is_nan() && test.test_value(f8_key(val)) {
                let k = base + i;
                dense[k >> 6] |= 1u64 << (k & 63);
            }
        }
        base += FRAME_ROWS;
    }
    Ok(dense_result_live(dense, live, nn, live_nn))
}

pub(crate) fn numeric_dense<H: Host>(
    cp: &CfiltPred<'_>,
    c: &OpenedChunk<'_>,
    live: Option<&[u64]>,
    live_nn: usize,
    dense: &mut [u64],
    stats: Option<&mut CfStats>,
    host: &H,
) -> Result<CfiltResult, SiftError> {
    let Some(nt) = cp.num_test.as_ref() else {
        return Ok(CfiltResult::Unsupported);
    };
    let t = nt.as_cf_test();
    let nn = c.nnonnull;
    match c.enc {
        CENC_INT_CONST => {
            let key = read_i64_le(c.body(), 0)?;
            Ok(if t.test_value(key) {
                CfiltResult::AllTrue
            } else {
                CfiltResult::AllFalse
            })
        }
        CENC_BOOL_BITS => {
            if c.body().len() < nn.div_ceil(8) {
                return Err(corrupt("BOOL_BITS body shorter than values"));
            }
            match cf_bool(c.body(), nn, t.test_value(0), t.test_value(1), dense) {
                CfResult::False => Ok(CfiltResult::AllFalse),
                CfResult::True => Ok(CfiltResult::AllTrue),
                _ => Ok(dense_result_live(dense, live, nn, live_nn)),
            }
        }
        CENC_INT_FOR | CENC_INT_DELTA | CENC_RLE => {
            if cp.def.store != ColStore::Int {
                return Ok(CfiltResult::Unsupported);
            }
            if c.is_framed() {
                let ok = frames_int_filter(
                    c.body(),
                    nn,
                    live,
                    dense,
                    stats,
                    host,
                    |cc, cnt, flive, flive_nn, fdense, st| {
                        let r = filter_cc_live(cc, &t, flive, fdense, st)?;
                        Ok(match r {
                            CfResult::Bits => dense_result_live(fdense, flive, cnt, flive_nn),
                            other => cf_to_cfilt(other),
                        })
                    },
                )?;
                return Ok(if ok {
                    dense_result_live(dense, live, nn, live_nn)
                } else {
                    CfiltResult::Unsupported
                });
            }
            let (cc, _) = open_cc_blob(c.body(), nn as u32, host)?;
            let r = filter_cc_live(&cc, &t, live, dense, stats)?;
            Ok(match r {
                CfResult::Bits => dense_result_live(dense, live, nn, live_nn),
                other => cf_to_cfilt(other),
            })
        }
        CENC_NUM64 => {
            if cp.def.store != ColStore::Int || c.body().len() < 8 {
                return Ok(CfiltResult::Unsupported);
            }
            let (cc, _) = open_cc_blob(&c.body()[8..], nn as u32, host)?;
            let r = filter_cc_live(&cc, &t, live, dense, stats)?;
            Ok(match r {
                CfResult::Bits => dense_result_live(dense, live, nn, live_nn),
                other => cf_to_cfilt(other),
            })
        }
        CENC_ALP_RD | CENC_FLOAT_RAW | CENC_FLOAT_BSS => {
            float_dense(c, &t, live, live_nn, dense, stats, host)
        }
        CENC_ALP => {
            if cp.def.store == ColStore::Int {
                return Ok(CfiltResult::Unsupported);
            }
            let (cc, _) = open_cc_blob(c.body(), nn as u32, host)?;
            if cascade_has_nan(&cc) {
                return Ok(CfiltResult::Unsupported);
            }
            let r = filter_cc_live(&cc, &t, live, dense, stats)?;
            Ok(match r {
                CfResult::Bits => dense_result_live(dense, live, nn, live_nn),
                other => cf_to_cfilt(other),
            })
        }
        _ => Ok(CfiltResult::Unsupported),
    }
}

fn dict_eval_matches(
    cc: &CcChunk<'_>,
    dc: &DictPredCache,
    live: Option<&[u64]>,
    nn: usize,
    live_nn: usize,
    dense: &mut [u64],
    stats: Option<&mut CfStats>,
) -> Result<CfiltResult, SiftError> {
    if dc.n_matches == 0 {
        return Ok(CfiltResult::AllFalse);
    }
    if dc.is_all {
        return Ok(CfiltResult::AllTrue);
    }
    let test = if dc.is_contiguous {
        CfTest::range(i64::from(dc.min_match), i64::from(dc.max_match))
    } else {
        CfTest::member(&dc.bits, dc.dict_n)
    };
    let r = filter_cc_live(cc, &test, live, dense, stats)?;
    Ok(match r {
        CfResult::Bits => dense_result_live(dense, live, nn, live_nn),
        other => cf_to_cfilt(other),
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn dict_dense<H: Host>(
    cp: &CfiltPred<'_>,
    c: &OpenedChunk<'_>,
    live: Option<&[u64]>,
    live_nn: usize,
    dense: &mut [u64],
    mut recheck_dense: Option<&mut [u64]>,
    has_recheck: &mut bool,
    mut stats: Option<&mut CfStats>,
    host: &H,
) -> Result<CfiltResult, SiftError> {
    let (dict, codes_buf) = c.open_dict(host)?;
    let nn = c.nnonnull;
    let owned_dc;
    let dc = match cp.part_dict {
        Some(pdc) if (c.cref.enc & ENC_PART_DICT) != 0 && pdc.dict_n == dict.len() => pdc,
        _ => {
            owned_dc = DictPredCache::prepare(cp.pred, dict.len(), &dict.off, &dict.bytes);
            &owned_dc
        }
    };
    if dc.n_maybe == 0 && (dc.n_matches == 0 || dc.is_all) {
        return Ok(if dc.n_matches == 0 {
            CfiltResult::AllFalse
        } else {
            CfiltResult::AllTrue
        });
    }
    let (cc, _) = open_cc_blob(codes_buf, nn as u32, host)?;
    if dc.n_maybe > 0
        && let Some(mb_bits) = dc.maybe_bits.as_deref()
    {
        let mut local_mb = [0u64; CFILT_DENSE_WORDS];
        let mb_dst: &mut [u64] = match recheck_dense.as_deref_mut() {
            Some(buf) => buf,
            None => &mut local_mb,
        };
        let mb_test = CfTest::member(mb_bits, dc.dict_n);
        let mb_res = filter_cc_live(&cc, &mb_test, live, mb_dst, stats.as_deref_mut())?;
        let mb_cfilt = match mb_res {
            CfResult::Bits => dense_result_live(mb_dst, live, nn, live_nn),
            other => cf_to_cfilt(other),
        };
        if mb_cfilt == CfiltResult::AllFalse {
            return dict_eval_matches(&cc, dc, live, nn, live_nn, dense, stats);
        }
        if recheck_dense.is_none() {
            return Ok(CfiltResult::Unsupported);
        }
        *has_recheck = true;
        if let Some(st) = stats.as_deref_mut() {
            st.dict_recheck_emitted += 1;
        }
        let mres = dict_eval_matches(&cc, dc, live, nn, live_nn, dense, stats)?;
        if mres == CfiltResult::AllFalse {
            dense[..bit_words(nn)].fill(0);
        } else if mres == CfiltResult::AllTrue {
            let nw = bit_words(nn);
            for w in 0..nw {
                dense[w] = live.map_or(u64::MAX, |l| l[w]);
            }
            clear_tail_slice(dense, nn);
        }
        return Ok(CfiltResult::Bits);
    }
    dict_eval_matches(&cc, dc, live, nn, live_nn, dense, stats)
}

pub(crate) fn fsst_dense<H: Host>(
    cp: &CfiltPred<'_>,
    c: &OpenedChunk<'_>,
    live: Option<&[u64]>,
    live_nn: usize,
    dense: &mut [u64],
    host: &H,
) -> Result<CfiltResult, SiftError> {
    let p = cp.pred;
    if !matches!(
        p.op,
        ColOp::Eq | ColOp::Ne | ColOp::In | ColOp::NotIn | ColOp::Prefix
    ) {
        return Ok(CfiltResult::Unsupported);
    }
    let fsst = c.open_fsst(host)?;
    let nn = c.nnonnull;
    let nw = bit_words(nn);
    dense[..nw].fill(0);
    let invert = matches!(p.op, ColOp::Ne | ColOp::NotIn);
    match p.op {
        ColOp::Eq | ColOp::Ne => {
            let needle = p.vals.first().and_then(PredVal::as_bytes).unwrap_or(&[]);
            fsst.filter_eq(needle, live, &mut dense[..nw])?;
        }
        ColOp::In | ColOp::NotIn => {
            let needles: Vec<&[u8]> = p.vals.iter().filter_map(PredVal::as_bytes).collect();
            fsst.filter_in(&needles, live, &mut dense[..nw])?;
        }
        ColOp::Prefix => {
            let prefix = p.vals.first().and_then(PredVal::as_bytes).unwrap_or(&[]);
            fsst.filter_prefix(prefix, live, &mut dense[..nw])?;
        }
        _ => return Ok(CfiltResult::Unsupported),
    }
    if invert {
        invert_slice(dense, nn);
    }
    Ok(dense_result_live(dense, live, nn, live_nn))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn str_slab_dense<H: Host>(
    cp: &CfiltPred<'_>,
    c: &OpenedChunk<'_>,
    live: Option<&[u64]>,
    live_nn: usize,
    dense: &mut [u64],
    mut recheck_dense: Option<&mut [u64]>,
    has_recheck: &mut bool,
    mut stats: Option<&mut CfStats>,
    host: &H,
) -> Result<CfiltResult, SiftError> {
    let nn = c.nnonnull;
    let nw = bit_words(nn);
    dense[..nw].fill(0);
    if let Some(rc) = recheck_dense.as_deref_mut() {
        rc[..nw].fill(0);
    }
    if c.enc == CENC_STR_BLOCK && c.is_framed() {
        let nframes = nn.div_ceil(FRAME_ROWS) as u32;
        for f in 0..nframes {
            let base = (f as usize) * FRAME_ROWS;
            if !frame_is_live(live, base, nn) {
                if let Some(st) = stats.as_deref_mut() {
                    st.blocks_skipped += 1;
                }
                continue;
            }
            if let Some(st) = stats.as_deref_mut() {
                st.blocks_touched += 1;
                st.blocks_decoded += 1;
            }
            let (offs, bytes) = frame_strs(c.body(), nn, f, host)?;
            let cnt = offs.len() - 1;
            for j in 0..cnt {
                let s = &bytes[offs[j] as usize..offs[j + 1] as usize];
                if !eval_str_row(
                    cp.pred,
                    s,
                    base + j,
                    live,
                    dense,
                    recheck_dense.as_deref_mut(),
                    has_recheck,
                ) {
                    return Ok(CfiltResult::Unsupported);
                }
            }
        }
        if *has_recheck {
            return Ok(CfiltResult::Bits);
        }
        return Ok(dense_result_live(dense, live, nn, live_nn));
    }

    let strs = c.decode_strs_range(0, nn, host)?;
    for (k, s) in strs.iter().enumerate() {
        if !eval_str_row(
            cp.pred,
            s,
            k,
            live,
            dense,
            recheck_dense.as_deref_mut(),
            has_recheck,
        ) {
            return Ok(CfiltResult::Unsupported);
        }
    }
    if *has_recheck {
        return Ok(CfiltResult::Bits);
    }
    Ok(dense_result_live(dense, live, nn, live_nn))
}

fn eval_str_row(
    pred: &crate::ColPred,
    s: &[u8],
    k: usize,
    live: Option<&[u64]>,
    dense: &mut [u64],
    recheck_dense: Option<&mut [u64]>,
    has_recheck: &mut bool,
) -> bool {
    if let Some(l) = live
        && ((l[k >> 6] >> (k & 63)) & 1) == 0
    {
        return true;
    }
    match eval_str_pred_single(pred, s) {
        LikeVerdict::Yes => dense[k >> 6] |= 1u64 << (k & 63),
        LikeVerdict::Maybe => {
            if let Some(rc) = recheck_dense {
                rc[k >> 6] |= 1u64 << (k & 63);
                *has_recheck = true;
            } else {
                return false;
            }
        }
        LikeVerdict::No => {}
    }
    true
}
