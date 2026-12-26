//! Submodule `eval` of `granule_filter_ffi`.

use super::*;

use crate::f2::storage::codec::cfilt_types::{SiftCfTest, test_to_rust};
use crate::f2::storage::codec::core::RsCcHandle;
use sift_granule::cfilt::{CfResult, CfStats, filter_cc_live};

pub(super) fn eval_cf_cc_live_stats(
    cc_rs: *const c_void,
    cft: &CCfTest,
    live: *const u64,
    dense: *mut u64,
    tag_out: &mut u8,
    handled_out: &mut bool,
) -> Result<(), SiftError> {
    *handled_out = false;
    if cc_rs.is_null() {
        return Err(corrupt_err("null cfilt chunk"));
    }
    // SAFETY: `cc_rs` points to a live `RsCcHandle`.
    let handle = unsafe { &*cc_rs.cast::<RsCcHandle>() };
    // SAFETY: `CCfTest` has identical layout to `SiftCfTest`.
    let test = unsafe { test_to_rust(&*(cft as *const CCfTest).cast::<SiftCfTest>()) };
    let n = handle.chunk.nrows();
    *tag_out = handle.chunk.tag() as u8;
    if n == 0 {
        *handled_out = true;
        return Ok(());
    }
    let total_w = ((n as usize).div_ceil(512)) * 8;
    let used_w = (n as usize).div_ceil(64);
    // SAFETY: `dense` holds `SIFT_COL_NWORDS(n)` writable u64s.
    let out = unsafe { slice::from_raw_parts_mut(dense, total_w) };
    let live_s = if live.is_null() {
        None
    } else {
        // SAFETY: `live` holds `used_w` readable u64s.
        Some(unsafe { slice::from_raw_parts(live, used_w) })
    };
    let mut st = CfStats::default();
    let res = filter_cc_live(
        &handle.chunk,
        &test,
        live_s,
        &mut out[..used_w],
        Some(&mut st),
    )?;
    // SAFETY: records cfilt kernel stats without longjmp.
    unsafe {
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

pub(super) fn numeric_dense(
    cp: &CCfiltPred,
    c: &CChunk,
    live: *const u64,
    live_nn: u32,
    dense: *mut u64,
) -> Result<c_int, SiftError> {
    let nn = c.nnonnull as u32;
    // SAFETY: `cp.def` is valid.
    let store = unsafe { (*cp.def).store as c_int };
    let cc = match c.enc {
        SIFT_CENC_INT_CONST => {
            if c.body_len < 8 {
                return Err(corrupt_err(
                    "sift: a constant chunk is shorter than its value",
                ));
            }
            let mut kb = [0u8; 8];
            // SAFETY: `c.body_len >= 8`.
            unsafe { ptr::copy_nonoverlapping(c.body.cast::<u8>(), kb.as_mut_ptr(), 8) };
            let key = i64::from_ne_bytes(kb);
            // SAFETY: `sift_ctest_key` is pure Rust.
            let hit = unsafe { sift_ctest_key((&cp.ct as *const CCTest).cast(), key) };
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
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let p0 = unsafe { sift_ctest_key((&cp.ct as *const CCTest).cast(), 0) };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let p1 = unsafe { sift_ctest_key((&cp.ct as *const CCTest).cast(), 1) };
            // SAFETY: `sift_cf_bool` is pure Rust.
            let r = unsafe { sift_cf_bool(c.body.cast::<u8>(), nn, p0, p1, dense) };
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
                crate::guard::host_try(|eb| {
                    // SAFETY: `sift_rs_frames_int_filter` calls `framed_cc_cb`.
                    unsafe {
                        sift_rs_frames_int_filter(
                            c,
                            live,
                            dense,
                            framed_cc_cb,
                            (&cp.ct as *const CCTest).cast_mut().cast(),
                            &mut ok,
                            eb,
                        )
                    }
                })?;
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
                // SAFETY: `c.body_len >= 8`.
                let chunk = crate::f2::storage::granule::dec::chunks::cc_blob_open_stack(
                    unsafe { c.body.add(8) },
                    c.body_len - 8,
                    nn,
                )?;
                return cascade_test_stack(&chunk, &cp.ct, nn, live, live_nn, dense);
            }
            // SAFETY: `c.body_len >= 8`.
            cc_blob_open_impl(unsafe { c.body.add(8) }, c.body_len - 8, nn, None)?
        }
        SIFT_CENC_ALP_RD | SIFT_CENC_FLOAT_RAW | FLOAT_BYTE_STREAM_SPLIT => {
            return float_dense(c, &cp.ct, live, live_nn, dense);
        }
        SIFT_CENC_ALP => {
            if store == (SIFT_COLS_INT as i32) {
                return Ok(SIFT_CFILT_UNSUPPORTED);
            }
            let cc = cc_blob_open_impl(c.body, c.body_len, nn, None)?;
            // SAFETY: `cc` was opened by `cc_blob_open_impl`.
            if cascade_has_nan(unsafe { sift_cc_rs_handle(cc) }) {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_cc_close(cc) };
                return Ok(SIFT_CFILT_UNSUPPORTED);
            }
            cc
        }
        _ => return Ok(SIFT_CFILT_UNSUPPORTED),
    };
    // SAFETY: `cc` was opened above.
    let res = cascade_test(
        unsafe { sift_cc_rs_handle(cc) },
        &cp.ct,
        nn,
        live,
        live_nn,
        dense,
    );
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_cc_close(cc) };
    res
}

fn dict_probe_bits(
    cc_rs: *const c_void,
    bits: *const u64,
    dict_n: u32,
    live: *const u64,
    out: *mut u64,
) -> Result<(), SiftError> {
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
    eval_cf_cc_live_stats(cc_rs, &cft, live, out, &mut tag, &mut handled)?;
    // SAFETY: updates thread-local cfilt kernel stats without longjmp.
    unsafe { crate::f2::storage::abi::granule_gp::sift_r3_cf_cc_note(tag, handled) };
    if !handled {
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_rs_cc_filter_member_live(cc_rs, bits, dict_n, live, out, eb) }
        })?;
    }
    Ok(())
}

fn dict_eval_matches(
    cc_rs: *const c_void,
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
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_rs_cc_filter_live(
                    cc_rs,
                    dc.min_match as i64,
                    dc.max_match as i64,
                    live,
                    dense,
                    eb,
                )
            }
        })?;
    } else {
        dict_probe_bits(cc_rs, dc.bits.cast_const(), dc.dict_n, live, dense)?;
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
    has_recheck: *mut bool,
) -> Result<c_int, SiftError> {
    let mut d = granule_dict_zeroed();
    let mut codes = ptr::null();
    let mut codes_len = 0u32;
    chunk_dict_impl(c, &mut d, &mut codes, &mut codes_len)?;
    // SAFETY: `c.ref_` is valid.
    let is_part = (unsafe { (*c.ref_).enc } & SIFT_ENC_PART_DICT) != 0;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let use_part = is_part && !cp.part.is_null() && unsafe { (*cp.part).dict_n } == d.n;
    let mut own: *mut CR3DictPredCache = ptr::null_mut();
    let res: Result<c_int, SiftError> = (|| {
        let dc: &CR3DictPredCache = if use_part {
            // SAFETY: `cp.part` is valid.
            unsafe { &*cp.part }
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            own = dict_pred_prepare_impl(unsafe { &*cp.pred }, d.n, d.off, d.bytes)?;
            // SAFETY: `own` was just allocated.
            unsafe { &*own }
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
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let cc_rs = unsafe { sift_cc_rs_handle(cc) };
        let r = (|| -> Result<c_int, SiftError> {
            if dc.n_maybe > 0 {
                let mut local_mb = [0u64; SIFT_CFILT_DENSE_WORDS];
                let mb = if !recheck_dense.is_null() {
                    recheck_dense
                } else {
                    local_mb.as_mut_ptr()
                };
                dict_probe_bits(cc_rs, dc.maybe_bits.cast_const(), dc.dict_n, live, mb)?;
                if dense_result_live(mb, live, nn, live_nn) == SIFT_CFILT_ALL_FALSE {
                    dict_eval_matches(cc_rs, dc, live, nn, live_nn, dense)
                } else if recheck_dense.is_null() {
                    Ok(SIFT_CFILT_UNSUPPORTED)
                } else {
                    if !has_recheck.is_null() {
                        // SAFETY: `has_recheck` is a valid out pointer.
                        unsafe { *has_recheck = true };
                    }
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_cfilt_stat_add(SIFT_CFSTAT_DICT_RECHECK_EMITTED, 1) };
                    if dict_eval_matches(cc_rs, dc, live, nn, live_nn, dense)?
                        == SIFT_CFILT_ALL_FALSE
                    {
                        // SAFETY: `dense` has `SIFT_CFILT_DENSE_WORDS` words.
                        unsafe { ptr::write_bytes(dense, 0, SIFT_CFILT_DENSE_WORDS) };
                    }
                    Ok(SIFT_CFILT_BITS)
                }
            } else {
                dict_eval_matches(cc_rs, dc, live, nn, live_nn, dense)
            }
        })();
        // SAFETY: `cc` was opened above.
        unsafe { sift_cc_close(cc) };
        r
    })();
    if !own.is_null() {
        // SAFETY: `own` and its arrays were allocated by `dict_pred_prepare_impl`.
        unsafe {
            if !(*own).maybe_bits.is_null() {
                scope_free((*own).maybe_bits.cast());
            }
            scope_free((*own).bits.cast());
            scope_free(own.cast());
        }
    }
    if !d.part {
        // SAFETY: granule dictionary arrays were allocated by `chunk_dict_impl`.
        unsafe {
            scope_free(d.off.cast_mut().cast());
            scope_free(d.bytes.cast_mut().cast());
        }
    }
    res
}
