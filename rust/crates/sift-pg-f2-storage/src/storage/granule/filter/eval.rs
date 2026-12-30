use super::*;
use crate::f2::storage::codec::cfilt::types::{SiftCfTest, test_to_rust};
use crate::f2::storage::codec::core::RsCcHandle;
use sift_granule::cfilt::{CfResult, CfStats, filter_cc_live};
pub(super) fn eval_cf_cc_live_stats(
    cc_rs: *const RsCcHandle,
    cft: &CCfTest,
    live: *const u64,
    dense: *mut u64,
    tag_out: &mut u8,
    handled_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        *handled_out = false;
        if cc_rs.is_null() {
            return Err(corrupt_err("null cfilt chunk"));
        }
        let handle = &*cc_rs;
        let test = test_to_rust(&*core::ptr::from_ref(cft).cast::<SiftCfTest>());
        let n = handle.chunk.nrows();
        *tag_out = handle.chunk.tag() as u8;
        if n == 0 {
            *handled_out = true;
            return Ok(());
        }
        let total_w = ((n as usize).div_ceil(512)) * 8;
        let used_w = (n as usize).div_ceil(64);
        let out = sift_pg_base::guard::opt_slice_mut(dense, total_w);
        let live_s = if live.is_null() {
            None
        } else {
            Some(sift_pg_base::guard::opt_slice(live, used_w))
        };
        let mut st = CfStats::default();
        let res = filter_cc_live(
            &handle.chunk,
            &test,
            live_s,
            &mut out[..used_w],
            Some(&mut st),
        )?;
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
        match res {
            CfResult::Unsupported => return Ok(()),
            CfResult::False => out.fill(0),
            CfResult::True => {
                if let Some(l) = live_s {
                    out[..used_w].copy_from_slice(l);
                    let rem = n % 64;
                    if rem != 0 {
                        out[used_w - 1] &= (1u64 << rem) - 1;
                    }
                    out[used_w..].fill(0);
                } else {
                    let full = (n / 64) as usize;
                    let rem = n % 64;
                    out[..full].fill(u64::MAX);
                    let mut i = full;
                    if rem != 0 {
                        out[i] = (1u64 << rem) - 1;
                        i += 1;
                    }
                    out[i..].fill(0);
                }
            }
            CfResult::Bits => {
                if used_w < total_w {
                    out[used_w..].fill(0);
                }
            }
        }
        *handled_out = true;
        Ok(())
    }
}
pub(super) fn numeric_dense(
    cp: &CCfiltPred,
    c: &CChunk,
    live: *const u64,
    live_nn: u32,
    dense: *mut u64,
) -> Result<c_int, SiftError> {
    unsafe {
        let (nn, store) = (c.nnonnull as u32, i32::from((&*cp.def).store));
        let cc = match c.enc {
            SIFT_CENC_INT_CONST => {
                if c.body_len < 8 {
                    return Err(corrupt_err(
                        "sift: a constant chunk is shorter than its value",
                    ));
                }
                let mut kb = [0u8; 8];
                sift_pg_base::guard::copy_opt(c.body.cast::<u8>(), kb.as_mut_ptr(), 8);
                let key = i64::from_ne_bytes(kb);
                let hit = sift_ctest_key((&raw const cp.ct).cast(), key);
                return Ok(if hit {
                    SIFT_CFILT_ALL_TRUE
                } else {
                    SIFT_CFILT_ALL_FALSE
                });
            }
            SIFT_CENC_BOOL_BITS => {
                if (c.body_len as u64) < (nn as u64).div_ceil(8) {
                    return Err(corrupt_err(format!(
                        "sift: a boolean chunk is shorter than its {nn} values"
                    )));
                }
                let p0 = sift_ctest_key((&raw const cp.ct).cast(), 0);
                let p1 = sift_ctest_key((&raw const cp.ct).cast(), 1);
                let r = sift_cf_bool(c.body.cast::<u8>(), nn, p0, p1, dense);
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
                    let mut ok = false;
                    sift_rs_frames_int_filter(
                        c,
                        live,
                        dense,
                        |cc, cnt, flive, flive_nn, fdense| {
                            let rs = sift_cc_rs_handle(cc.cast());
                            cascade_test(rs.cast(), &cp.ct, cnt, flive, flive_nn, fdense)
                                .unwrap_or(SIFT_CFILT_UNSUPPORTED)
                        },
                        &mut ok,
                    )?;
                    return Ok(if ok {
                        dense_result_live(dense, live, nn, live_nn)
                    } else {
                        SIFT_CFILT_UNSUPPORTED
                    });
                }
                if matches!(
                    cp.ct.kind,
                    FILTER_NONE | FILTER_NONNULL | FILTER_RANGE | FILTER_NOT_RANGE
                ) || (matches!(cp.ct.kind, FILTER_SET | FILTER_NOT_SET) && cp.ct.nset <= 1)
                {
                    let chunk = crate::f2::storage::granule::dec::chunks::cc_blob_open_stack(
                        c.body, c.body_len, nn,
                    )?;
                    return cascade_test_stack(&chunk, &cp.ct, nn, live, live_nn, dense);
                }
                cc_blob_open_impl(c.body, c.body_len, nn, None)?
            }
            SIFT_CENC_NUM64 => {
                if store != (SIFT_COLS_INT as i32) || c.body_len < 8 {
                    return Ok(SIFT_CFILT_UNSUPPORTED);
                }
                if matches!(
                    cp.ct.kind,
                    FILTER_NONE | FILTER_NONNULL | FILTER_RANGE | FILTER_NOT_RANGE
                ) || (matches!(cp.ct.kind, FILTER_SET | FILTER_NOT_SET) && cp.ct.nset <= 1)
                {
                    let chunk = crate::f2::storage::granule::dec::chunks::cc_blob_open_stack(
                        c.body.add(8),
                        c.body_len - 8,
                        nn,
                    )?;
                    return cascade_test_stack(&chunk, &cp.ct, nn, live, live_nn, dense);
                }
                cc_blob_open_impl(c.body.add(8), c.body_len - 8, nn, None)?
            }
            SIFT_CENC_ALP_RD | SIFT_CENC_FLOAT_RAW | FLOAT_BYTE_STREAM_SPLIT => {
                return float_dense(c, &cp.ct, live, live_nn, dense);
            }
            SIFT_CENC_ALP => {
                if store == (SIFT_COLS_INT as i32) {
                    return Ok(SIFT_CFILT_UNSUPPORTED);
                }
                let cc = cc_blob_open_impl(c.body, c.body_len, nn, None)?;
                if cascade_has_nan(sift_cc_rs_handle(cc.cast()).cast()) {
                    sift_cc_close(cc);
                    return Ok(SIFT_CFILT_UNSUPPORTED);
                }
                cc
            }
            _ => return Ok(SIFT_CFILT_UNSUPPORTED),
        };
        let res = cascade_test(
            sift_cc_rs_handle(cc.cast()).cast(),
            &cp.ct,
            nn,
            live,
            live_nn,
            dense,
        );
        sift_cc_close(cc);
        res
    }
}
fn dict_probe_bits(
    cc_rs: *const RsCcHandle,
    bits: *const u64,
    dict_n: u32,
    live: *const u64,
    out: &mut [u64],
) -> Result<(), SiftError> {
    unsafe {
        let cft = CCfTest {
            kind: SIFT_CFT_MEMBER,
            _pad0: 0,
            lo: 0,
            hi: 0,
            set: ptr::null(),
            nset: 0,
            _pad1: 0,
            member: bits,
            nmember: dict_n,
            _pad2: 0,
        };
        let mut tag = 0u8;
        let mut handled = false;
        eval_cf_cc_live_stats(cc_rs, &cft, live, out.as_mut_ptr(), &mut tag, &mut handled)?;
        crate::f2::storage::abi::granule_gp::sift_r3_cf_cc_note(tag, handled);
        if !handled {
            { sift_rs_cc_filter_member_live(cc_rs.cast(), bits, dict_n, live, out.as_mut_ptr()) }?;
        }
        Ok(())
    }
}
fn dict_eval_matches(
    cc_rs: *const RsCcHandle,
    dc: &CR3DictPredCache,
    live: *const u64,
    nn: u32,
    live_nn: u32,
    dense: *mut u64,
) -> Result<c_int, SiftError> {
    if dc.n_matches == 0 {
        return Ok(SIFT_CFILT_ALL_FALSE);
    }
    if dc.is_all {
        return Ok(SIFT_CFILT_ALL_TRUE);
    }
    if dc.is_contiguous {
        {
            unsafe {
                sift_rs_cc_filter_live(
                    cc_rs.cast(),
                    dc.min_match as i64,
                    dc.max_match as i64,
                    live,
                    dense,
                )
            }
        }?;
    } else {
        dict_probe_bits(cc_rs, dc.bits.cast_const(), dc.dict_n, live, unsafe {
            sift_pg_base::guard::opt_slice_mut(dense, SIFT_CFILT_DENSE_WORDS)
        })?;
    }
    Ok(dense_result_live(dense, live, nn, live_nn))
}
pub(super) fn dict_dense(
    cp: &CCfiltPred,
    c: &CChunk,
    live: *const u64,
    live_nn: u32,
    dense: *mut u64,
    recheck_dense: *mut u64,
    has_recheck: &mut bool,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut d = granule_dict_zeroed();
        let mut codes = ptr::null();
        let mut codes_len = 0u32;
        chunk_dict_impl(c, &mut d, &mut codes, &mut codes_len)?;
        let is_part = ((&*c.ref_).enc & SIFT_ENC_PART_DICT) != 0;
        let use_part = is_part && !cp.part.is_null() && (&*cp.part).dict_n == d.n;
        let mut own: *mut CR3DictPredCache = ptr::null_mut();
        let res: Result<c_int, SiftError> = (|| {
            let dc: &CR3DictPredCache = if use_part {
                &*cp.part
            } else {
                own = dict_pred_prepare_impl(&*cp.pred, d.n, d.off, d.bytes)?;
                &*own
            };
            let nn = c.nnonnull as u32;
            if dc.n_maybe == 0 && (dc.n_matches == 0 || dc.is_all) {
                return Ok(if dc.n_matches == 0 {
                    SIFT_CFILT_ALL_FALSE
                } else {
                    SIFT_CFILT_ALL_TRUE
                });
            }
            let cc = cc_blob_open_impl(codes, codes_len, nn, None)?;
            let cc_rs = sift_cc_rs_handle(cc.cast()).cast::<RsCcHandle>();
            let r = (|| -> Result<c_int, SiftError> {
                if dc.n_maybe > 0 {
                    let mut local_mb = [0u64; SIFT_CFILT_DENSE_WORDS];
                    let mb = if !recheck_dense.is_null() {
                        recheck_dense
                    } else {
                        local_mb.as_mut_ptr()
                    };
                    dict_probe_bits(
                        cc_rs,
                        dc.maybe_bits.cast_const(),
                        dc.dict_n,
                        live,
                        sift_pg_base::guard::opt_slice_mut(mb, SIFT_CFILT_DENSE_WORDS),
                    )?;
                    if dense_result_live(mb, live, nn, live_nn) == SIFT_CFILT_ALL_FALSE {
                        dict_eval_matches(cc_rs, dc, live, nn, live_nn, dense)
                    } else if recheck_dense.is_null() {
                        Ok(SIFT_CFILT_UNSUPPORTED)
                    } else {
                        *has_recheck = true;
                        sift_r3_cfilt_stat_add(SIFT_CFSTAT_DICT_RECHECK_EMITTED, 1);
                        if dict_eval_matches(cc_rs, dc, live, nn, live_nn, dense)?
                            == SIFT_CFILT_ALL_FALSE
                        {
                            sift_pg_base::guard::opt_slice_mut(dense, SIFT_CFILT_DENSE_WORDS)
                                .fill(sift_pg_base::zero::FromZeros::new_zeroed());
                        }
                        Ok(SIFT_CFILT_BITS)
                    }
                } else {
                    dict_eval_matches(cc_rs, dc, live, nn, live_nn, dense)
                }
            })();
            sift_cc_close(cc);
            r
        })();
        if let Some(cache) = own.as_ref() {
            if !cache.maybe_bits.is_null() {
                scope_free(cache.maybe_bits);
            }
            scope_free(cache.bits);
            scope_free(own);
        }
        if !d.part {
            scope_free(d.off.cast_mut());
            scope_free(d.bytes.cast_mut());
        }
        res
    }
}
