use super::*;
use sift_granule::cfilt::{CfResult, CfStats, filter_cc_live};
pub(super) fn eval_cf_cc_live_stats(
    chunk: &sift_codec::CcChunk<'_>,
    test: &CfTest<'_>,
    live_s: Option<&[u64]>,
    out: &mut [u64],
) -> Result<bool, SiftError> {
    unsafe {
        let n = chunk.nrows();
        let used_w = (n as usize).div_ceil(64);
        let out = &mut out[..used_w];
        let mut st = CfStats::default();
        let res = filter_cc_live(chunk, test, live_s, out, Some(&mut st))?;
        {
            if st.packed_passes > 0 {
                sift_r3_cfilt_stat_add(SIFT_CFSTAT_PACKED_PASSES as i32, st.packed_passes);
            }
            if st.full_decoded_arrays > 0 {
                sift_r3_cfilt_stat_add(SIFT_CFSTAT_FULL_DECODED_ARRAYS, st.full_decoded_arrays);
            }
            if st.blocks_skipped > 0 || st.blocks_touched > 0 || st.blocks_decoded > 0 {
                if st.blocks_touched > 0 {
                    sift_r3_cfilt_stat_add(SIFT_CFSTAT_BLOCKS_TOUCHED, st.blocks_touched);
                }
                if st.blocks_decoded > 0 {
                    sift_r3_cfilt_stat_add(SIFT_CFSTAT_BLOCKS_DECODED, st.blocks_decoded);
                }
                if st.blocks_skipped > 0 {
                    sift_r3_cfilt_stat_add(SIFT_CFSTAT_BLOCKS_SKIPPED, st.blocks_skipped);
                }
            } else if st.packed_passes > 0
                && let Some(lv) = live_s
            {
                let mut touched = 0u64;
                let mut skipped = 0u64;
                let nblks = (n as usize).div_ceil(1024);
                for b in 0..nblks {
                    let w0 = b * 16;
                    let w1 = (w0 + 16).min(used_w);
                    if lv[w0..w1].iter().all(|&w| w == 0) {
                        skipped += 1;
                    } else {
                        touched += 1;
                    }
                }
                if touched > 0 {
                    sift_r3_cfilt_stat_add(SIFT_CFSTAT_BLOCKS_TOUCHED, touched);
                    sift_r3_cfilt_stat_add(SIFT_CFSTAT_BLOCKS_DECODED, touched);
                }
                if skipped > 0 {
                    sift_r3_cfilt_stat_add(SIFT_CFSTAT_BLOCKS_SKIPPED, skipped);
                }
            }
        }
        let handled = !matches!(res, CfResult::Unsupported);
        crate::storage::abi::granule_gp::sift_r3_cf_cc_note(chunk.tag() as u8, handled);
        match res {
            CfResult::Unsupported | CfResult::Bits => (),
            CfResult::False => out.fill(0),
            CfResult::True => {
                if let Some(mask) = live_s {
                    out.copy_from_slice(&mask[..used_w]);
                } else {
                    out.fill(u64::MAX);
                }
                dense_clear_tail(out, n);
            }
        }
        Ok(handled)
    }
}
pub(super) fn numeric_dense(
    cp: &CCfiltPred,
    c: &CChunk,
    live: Option<&[u64]>,
    live_nn: u32,
    dense: &mut [u64],
) -> Result<c_int, SiftError> {
    unsafe {
        let (nn, store) = (c.nnonnull as u32, i32::from((&*cp.def).store));
        let cc = match c.enc {
            SIFT_CENC_INT_CONST => {
                if c.body_len < 8 {
                    return Err(corrupt_err("sift: a constant chunk is shorter than its value"));
                }
                let mut kb = [0u8; 8];
                sift_pg_base::guard::copy_opt(c.body.cast::<u8>(), kb.as_mut_ptr(), 8);
                let key = i64::from_ne_bytes(kb);
                let hit = (crate::host::bindings().f1.sift_ctest_key)(&cp.ct, key);
                return Ok(if hit { SIFT_CFILT_ALL_TRUE } else { SIFT_CFILT_ALL_FALSE });
            }
            SIFT_CENC_BOOL_BITS => {
                if (c.body_len as u64) < (nn as u64).div_ceil(8) {
                    return Err(corrupt_err(format!("sift: a boolean chunk is shorter than its {nn} values")));
                }
                let p0 = (crate::host::bindings().f1.sift_ctest_key)(&cp.ct, 0);
                let p1 = (crate::host::bindings().f1.sift_ctest_key)(&cp.ct, 1);
                let r = sift_cf_bool(
                    &crate::f2::storage::granule::chunk_body_bytes(c)[..(nn as usize).div_ceil(8)],
                    nn,
                    p0,
                    p1,
                    dense,
                );
                return Ok(match r {
                    SiftCfResult::False => SIFT_CFILT_ALL_FALSE,
                    SiftCfResult::True => SIFT_CFILT_ALL_TRUE,
                    _ => dense_result_live(dense, live, nn, live_nn),
                });
            }
            SIFT_CENC_INT_FOR | SIFT_CENC_INT_DELTA | SIFT_CENC_RLE => {
                if store != (SIFT_COLS_INT as i32) {
                    return Ok(SIFT_CFILT_UNSUPPORTED);
                }
                if chunk_framed(c) {
                    let mut err = None;
                    let ok = sift_rs_frames_int_filter(Frames::open(c), live, dense, |chunk, mask, count, out| {
                        if err.is_some() {
                            return SIFT_CFILT_UNSUPPORTED;
                        }
                        cascade_test(chunk, &cp.ct, mask, count, out).unwrap_or_else(|e| {
                            err = Some(e);
                            SIFT_CFILT_UNSUPPORTED
                        })
                    })?;
                    if let Some(e) = err {
                        return Err(e);
                    }
                    return Ok(if ok { dense_result_live(dense, live, nn, live_nn) } else { SIFT_CFILT_UNSUPPORTED });
                }
                cc_blob_open_stack(crate::f2::storage::granule::chunk_body_bytes(c), nn)?
            }
            SIFT_CENC_NUM64 => {
                if store != SIFT_COLS_INT as i32 || c.body_len < 8 {
                    return Ok(SIFT_CFILT_UNSUPPORTED);
                }
                cc_blob_open_stack(&crate::f2::storage::granule::chunk_body_bytes(c)[8..], nn)?
            }
            SIFT_CENC_ALP_RD | SIFT_CENC_FLOAT_RAW | FLOAT_BYTE_STREAM_SPLIT => {
                return float_dense(c, &cp.ct, live, live_nn, dense);
            }
            SIFT_CENC_ALP => {
                if store == (SIFT_COLS_INT as i32) {
                    return Ok(SIFT_CFILT_UNSUPPORTED);
                }
                let chunk = cc_blob_open_stack(crate::f2::storage::granule::chunk_body_bytes(c), nn)?;
                if chunk.min() < col_f8_key(f64::NEG_INFINITY) || chunk.max() > col_f8_key(f64::INFINITY) {
                    return Ok(SIFT_CFILT_UNSUPPORTED);
                }
                chunk
            }
            _ => return Ok(SIFT_CFILT_UNSUPPORTED),
        };
        cascade_test(&cc, &cp.ct, live, live_nn, dense)
    }
}
fn dict_probe_bits(
    handle: &sift_codec::CcChunk<'_>,
    bits: &[u64],
    dict_n: u32,
    live: Option<&[u64]>,
    out: &mut [u64],
) -> Result<(), SiftError> {
    let test = CfTest { kind: CfKind::Member, lo: 0, hi: 0, set: &[], member: bits, nmember: dict_n };
    if !eval_cf_cc_live_stats(handle, &test, live, out)? {
        let nw = (handle.nrows() as usize).div_ceil(64);
        handle.filter_member_live(bits, dict_n, live, &mut out[..nw])?;
    }
    Ok(())
}
fn dict_eval_matches(
    handle: &sift_codec::CcChunk<'_>,
    dc: &CR3DictPredCache,
    live: Option<&[u64]>,
    nn: u32,
    live_nn: u32,
    dense: &mut [u64],
) -> Result<c_int, SiftError> {
    if dc.n_matches == 0 {
        return Ok(SIFT_CFILT_ALL_FALSE);
    }
    if dc.is_all {
        return Ok(SIFT_CFILT_ALL_TRUE);
    }
    if dc.is_contiguous {
        let nw = (nn as usize).div_ceil(64);
        handle.filter_live(dc.min_match as i64, dc.max_match as i64, live, &mut dense[..nw])?;
    } else {
        let bits = unsafe { sift_pg_base::guard::opt_slice(dc.bits.cast_const(), (dc.dict_n as usize).div_ceil(64)) };
        dict_probe_bits(handle, bits, dc.dict_n, live, &mut dense[..SIFT_CFILT_DENSE_WORDS])?;
    }
    Ok(dense_result_live(dense, live, nn, live_nn))
}
pub(super) fn dict_dense(
    cp: &CCfiltPred,
    c: &CChunk,
    live: Option<&[u64]>,
    live_nn: u32,
    dense: &mut [u64],
    recheck_dense: Option<&mut [u64]>,
    has_recheck: &mut bool,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut d = granule_dict_zeroed();
        let codes = chunk_dict_impl(c, &mut d)?;
        let is_part = (crate::storage::granule::dec::chunk_ref_enc(c) & SIFT_ENC_PART_DICT) != 0;
        let use_part = is_part && !cp.part.is_null() && (&*cp.part).dict_n == d.n;
        let res: Result<c_int, SiftError> = (|| {
            let own;
            let dc = if use_part {
                &*cp.part
            } else {
                own = dict_pred_prepare_impl(
                    &*cp.pred,
                    sift_pg_col::host::types::part::StrDict::borrow(d.n, d.off, d.bytes),
                )?;
                own.cache()
            };
            let nn = c.nnonnull as u32;
            if dc.n_maybe == 0 && (dc.n_matches == 0 || dc.is_all) {
                return Ok(if dc.n_matches == 0 { SIFT_CFILT_ALL_FALSE } else { SIFT_CFILT_ALL_TRUE });
            }
            let handle = &cc_blob_open_stack(codes, nn)?;
            if dc.n_maybe > 0 {
                let mut local_mb = [0u64; SIFT_CFILT_DENSE_WORDS];
                let has_recheck_dst = recheck_dense.is_some();
                let mb = recheck_dense.unwrap_or(&mut local_mb[..]);
                let mb_bits =
                    sift_pg_base::guard::opt_slice(dc.maybe_bits.cast_const(), (dc.dict_n as usize).div_ceil(64));
                dict_probe_bits(handle, mb_bits, dc.dict_n, live, &mut mb[..SIFT_CFILT_DENSE_WORDS])?;
                if dense_result_live(mb, live, nn, live_nn) == SIFT_CFILT_ALL_FALSE {
                    dict_eval_matches(handle, dc, live, nn, live_nn, dense)
                } else if !has_recheck_dst {
                    Ok(SIFT_CFILT_UNSUPPORTED)
                } else {
                    *has_recheck = true;
                    sift_r3_cfilt_stat_add(SIFT_CFSTAT_DICT_RECHECK_EMITTED, 1);
                    if dict_eval_matches(handle, dc, live, nn, live_nn, dense)? == SIFT_CFILT_ALL_FALSE {
                        dense[..SIFT_CFILT_DENSE_WORDS].fill(0);
                    }
                    Ok(SIFT_CFILT_BITS)
                }
            } else {
                dict_eval_matches(handle, dc, live, nn, live_nn, dense)
            }
        })();
        if !d.part {
            scope_free(d.off.cast_mut().cast());
            scope_free(d.bytes.cast_mut().cast());
        }
        res
    }
}
