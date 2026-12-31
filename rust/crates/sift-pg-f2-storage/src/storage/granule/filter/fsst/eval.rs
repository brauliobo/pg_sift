use super::*;
use sift_abi::handles::SiftCc;
pub(super) unsafe fn nulltest_rows(cp: &CCfiltPred, c: &CChunk, out_mask: &mut [u64]) -> c_int {
    unsafe {
        let want_null = (&*cp.pred).op == (SIFT_COL_CMP_ISNULL as i32);
        let nrows = c.nrows as u32;
        if c.validity.is_null() {
            return if want_null { SIFT_CFILT_ALL_FALSE } else { SIFT_CFILT_ALL_TRUE };
        }
        validity_words(c, out_mask);
        if want_null {
            let nw = (nrows as usize).div_ceil(64);
            for word in &mut out_mask[..nw] {
                *word = !*word;
            }
            if (nrows & 63) != 0 {
                out_mask[(nrows / 64) as usize] &= (1u64 << (nrows & 63)) - 1;
            }
        }
        SIFT_CFILT_BITS
    }
}
pub(super) unsafe fn dense_rows(
    memo: *mut CStrMemo,
    cp: &CCfiltPred,
    c: &CChunk,
    live: Option<&[u64]>,
    dense: &mut [u64],
    recheck_dense: Option<&mut [u64]>,
    has_recheck: &mut bool,
) -> Result<c_int, SiftError> {
    let mut dense_live = [0u64; SIFT_CFILT_DENSE_WORDS];
    let mut live_nn = c.nnonnull as u32;
    let mut dl_sub: Option<&[u64]> = None;
    if let Some(live) = live {
        live_nn = unsafe { dense_live_make(c, live, &mut dense_live) };
        if live_nn == 0 {
            return Ok(SIFT_CFILT_ALL_FALSE);
        }
        if live_nn < c.nnonnull as u32 {
            dl_sub = Some(&dense_live[..(c.nnonnull as usize).div_ceil(64)]);
        }
    }
    if cp.numeric {
        return unsafe { numeric_dense(cp, c, dl_sub, live_nn, dense) };
    }
    if c.enc == SIFT_CENC_DICT_CODE {
        return unsafe { dict_dense(cp, c, dl_sub, live_nn, dense, recheck_dense, has_recheck) };
    }
    let dl_slice = live.map(|_| &dense_live[..(c.nnonnull as usize).div_ceil(64)]);
    let dl_or_live = if live.is_some() { dense_live.as_ptr() } else { ptr::null() };
    let mut res = if c.enc == SIFT_CENC_STR_FSST {
        unsafe { fsst_dense(cp, c, dl_slice, dense)? }
    } else {
        SIFT_CFILT_UNSUPPORTED
    };
    if res == SIFT_CFILT_UNSUPPORTED
        && unsafe { cfstr_bits_live_in_impl(memo, cp, c, dl_or_live, live_nn, dense.as_mut_ptr())? }
    {
        res = dense_result_live(dense, None, c.nnonnull as u32, c.nnonnull as u32);
    }
    Ok(res)
}
pub(super) unsafe fn key_exists_rows(c: &CChunk, out_mask: &mut [u64]) -> c_int {
    unsafe {
        let nrows = c.nrows as u32;
        let nw = (nrows as usize).div_ceil(64);
        let enc = (&*c.ref_).enc;
        if (enc & SIFT_ENC_KEY_ANY) == 0 {
            return SIFT_CFILT_UNSUPPORTED;
        }
        if (enc & SIFT_ENC_KEY_ALL_ABSENT) != 0 {
            return SIFT_CFILT_ALL_FALSE;
        }
        if (enc & SIFT_ENC_KEY_ALL_PRESENT) != 0 {
            return SIFT_CFILT_ALL_TRUE;
        }
        if (enc & SIFT_ENC_KEY_EQ_VALID) != 0 {
            if c.validity.is_null() {
                return SIFT_CFILT_ALL_TRUE;
            }
            validity_words(c, out_mask);
        } else {
            let kp_ptr = chunk_keyp(c);
            if kp_ptr.is_null() {
                return SIFT_CFILT_UNSUPPORTED;
            }
            let kp = &*kp_ptr;
            if kp.npresent == 0 {
                return SIFT_CFILT_ALL_FALSE;
            }
            if kp.npresent == nrows {
                return SIFT_CFILT_ALL_TRUE;
            }
            out_mask.fill(0);
            let payload = (kp as *const crate::f2::storage::abi::granule_gp::CKeyPresentHdr).add(1);
            if kp.mode == SIFT_KP_BITMAP {
                sift_pg_base::guard::copy_opt(
                    payload.cast::<u8>(),
                    out_mask.as_mut_ptr().cast::<u8>(),
                    (nrows as usize).div_ceil(8),
                );
            } else if kp.mode == SIFT_KP_ARRAY16 {
                let rows = payload.cast::<u16>();
                for &row in sift_pg_base::guard::opt_slice(rows, kp.count as usize) {
                    let r = u32::from(row);
                    if r < nrows {
                        out_mask[(r >> 6) as usize] |= 1u64 << (r & 63);
                    }
                }
            } else {
                out_mask.fill(u64::MAX);
                let rows = payload.cast::<u16>();
                for &row in sift_pg_base::guard::opt_slice(rows, kp.count as usize) {
                    let r = u32::from(row);
                    if r < nrows {
                        out_mask[(r >> 6) as usize] &= !(1u64 << (r & 63));
                    }
                }
            }
            if (nrows & 63) != 0 {
                out_mask[nw - 1] &= (1u64 << (nrows & 63)) - 1;
            }
        }
        let hits: u32 = out_mask.iter().map(|w| w.count_ones()).sum();
        if hits == 0 {
            SIFT_CFILT_ALL_FALSE
        } else if hits == nrows {
            SIFT_CFILT_ALL_TRUE
        } else {
            SIFT_CFILT_BITS
        }
    }
}
pub(super) fn live_is_empty(live: &[u64], nrows: u32) -> bool {
    let nw = (nrows as usize).div_ceil(64);
    let mut acc = 0u64;
    for (w, mut word) in live.iter().copied().take(nw).enumerate() {
        if w + 1 == nw && (nrows & 63) != 0 {
            word &= (1u64 << (nrows & 63)) - 1;
        }
        acc |= word;
    }
    acc == 0
}
pub(super) unsafe fn filter_opened(
    memo: *mut CStrMemo,
    cp: &CCfiltPred,
    c: &CChunk,
    live: Option<&[u64]>,
    out_mask: &mut [u64],
    recheck_mask: Option<&mut [u64]>,
    mut has_recheck: Option<&mut bool>,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut dense = [0u64; SIFT_CFILT_DENSE_WORDS];
        let mut recheck_dense = [0u64; SIFT_CFILT_DENSE_WORDS];
        let mut valid = [0u64; SIFT_CFILT_WORDS];
        let nrows = c.nrows as u32;
        let mut recheck = false;
        if let Some(hr) = has_recheck.as_deref_mut() {
            *hr = false;
        }
        if live.is_some_and(|lv| live_is_empty(lv, nrows)) {
            sift_r3_cfilt_stat_add(SIFT_CFSTAT_EMPTY_MASK_EVALS, 1);
            return Ok(SIFT_CFILT_ALL_FALSE);
        }
        if cp.key_exists {
            return Ok(key_exists_rows(c, out_mask));
        }
        if ((&*c.ref_).flags & SIFT_CHUNK_ALL_NULL) != 0 {
            let op = (&*cp.pred).op;
            return Ok(if op == (SIFT_COL_CMP_ISNULL as i32) { SIFT_CFILT_ALL_TRUE } else { SIFT_CFILT_ALL_FALSE });
        }
        if cp.nulltest {
            return Ok(nulltest_rows(cp, c, out_mask));
        }
        let res = dense_rows(
            memo,
            cp,
            c,
            live,
            &mut dense,
            recheck_mask.is_some().then_some(&mut recheck_dense[..]),
            &mut recheck,
        )?;
        if res == SIFT_CFILT_UNSUPPORTED || res == SIFT_CFILT_ALL_FALSE {
            return Ok(res);
        }
        if res == SIFT_CFILT_ALL_TRUE {
            if c.validity.is_null() {
                return Ok(SIFT_CFILT_ALL_TRUE);
            }
            validity_words(c, out_mask);
            return Ok(SIFT_CFILT_BITS);
        }
        let nw = (nrows as usize).div_ceil(64);
        if c.validity.is_null() {
            out_mask[..nw].copy_from_slice(&dense[..nw]);
            if recheck && let Some(rm) = recheck_mask {
                rm[..nw].copy_from_slice(&recheck_dense[..nw]);
            }
        } else {
            validity_words(c, &mut valid);
            sift_bits_scatter_valid(out_mask.as_mut_ptr(), dense.as_ptr(), valid.as_ptr(), nrows);
            if recheck && let Some(rm) = recheck_mask {
                sift_bits_scatter_valid(rm.as_mut_ptr(), recheck_dense.as_ptr(), valid.as_ptr(), nrows);
            }
        }
        if let Some(hr) = has_recheck.as_deref_mut() {
            *hr = recheck;
        }
        Ok(SIFT_CFILT_BITS)
    }
}
pub(crate) unsafe fn granule_filter_ex_impl(
    memo: *mut CStrMemo,
    v: &CGranuleView,
    cp: &CCfiltPred,
    live: *const u64,
    out_mask: *mut u64,
    recheck_mask: *mut u64,
    has_recheck: *mut bool,
) -> Result<c_int, SiftError> {
    unsafe {
        sift_pg_base::guard::write_opt(has_recheck, false);
        sift_r3_cfilt_shm_ensure();
        let col = (&*cp.pred).col;
        let gv = crate::f2::storage::abi::GranuleViewRef::from_ref(v);
        let Some(rf) = (col >= 0).then(|| gv.chunk_ref((col + 1) as usize)).flatten() else {
            return Ok(SIFT_CFILT_UNSUPPORTED);
        };
        let rf_flags = rf.flags;
        if !cp.key_exists && (rf_flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS | SIFT_CHUNK_ELEMS)) != 0 {
            return Ok(SIFT_CFILT_UNSUPPORTED);
        }
        let mut c = chunk_zeroed();
        chunk_open_impl(v, col + 1, &mut c)?;
        let nw = (c.nrows as usize).div_ceil(64);
        let mask = sift_pg_base::guard::opt_slice_mut(out_mask, nw);
        let live_s = (!live.is_null()).then(|| sift_pg_base::guard::opt_slice(live, nw));
        let recheck_s = (!recheck_mask.is_null()).then(|| sift_pg_base::guard::opt_slice_mut(recheck_mask, nw));
        let r = filter_opened(memo, cp, &c, live_s, mask, recheck_s, has_recheck.as_mut());
        chunk_close_impl(&mut c);
        r
    }
}
pub unsafe fn sift_r3_dict_pred_prepare(
    p: *const CColPred,
    n: u32,
    off: *const u32,
    bytes: *const c_char,
    out: *mut *mut CR3DictPredCache,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let dc = dict_pred_prepare_impl(&*p, n, off, bytes)?;
            *out = dc;
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_cfilt_compile(
    cp: *mut CCfiltPred,
    def: *const CR3ColDef,
    p: *const CColPred,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let ok = cfilt_compile_impl(&mut *cp, &*def, &*p)?;
            *ok_out = ok;
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_fsst_pred_prepare(
    fsst: *const c_void,
    p: *const CColPred,
    out: *mut *mut CFsstPredCache,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let fc = fsst_pred_prepare_impl(fsst.cast(), &*p)?;
            *out = fc;
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_r3_granule_filter_ex(
    memo: *mut CStrMemo,
    v: &CGranuleView,
    cp: &CCfiltPred,
    live: *const u64,
    out_mask: *mut u64,
    recheck_mask: *mut u64,
    has_recheck: *mut bool,
    res_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let res = granule_filter_ex_impl(memo, v, cp, live, out_mask, recheck_mask, has_recheck)?;
        *res_out = res;
        Ok(())
    }
}
pub unsafe fn sift_r3_granule_filter_compressed_live(
    v: *const CGranuleView,
    cp: *const CCfiltPred,
    live: *const u64,
    out_mask: *mut u64,
    res_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let m = sift_cfstr_memo_active();
        crate::guard::run_ffi(err, || {
            sift_r3_granule_filter_ex(m, &*v, &*cp, live, out_mask, ptr::null_mut(), ptr::null_mut(), res_out)
        })
    }
}
#[derive(Debug)]
pub struct SiftR3GranuleFilterCompressedLiveExArgs {
    pub v: *const CGranuleView,
    pub cp: *const CCfiltPred,
    pub live: *const u64,
    pub out_mask: *mut u64,
    pub recheck_mask: *mut u64,
    pub has_recheck: *mut bool,
    pub res_out: *mut c_int,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_granule_filter_compressed_live_ex(
    SiftR3GranuleFilterCompressedLiveExArgs {
        v,
        cp,
        live,
        out_mask,
        recheck_mask,
        has_recheck,
        res_out,
        err,
    }: SiftR3GranuleFilterCompressedLiveExArgs,
) -> SiftStatus {
    unsafe {
        let m = sift_cfstr_memo_active();
        crate::guard::run_ffi(err, || {
            sift_r3_granule_filter_ex(m, &*v, &*cp, live, out_mask, recheck_mask, has_recheck, res_out)
        })
    }
}
pub unsafe extern "C" fn sift_cf_cc_filter_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    cc: *const SiftCc,
    t: *const CCfTest,
    dense: *mut u64,
    handled: *mut bool,
) -> bool {
    unsafe {
        let mut tag = 0u8;
        let ok = run_in_arena(a, err, false, || {
            sift_rs_cf_cc_filter_live(
                sift_cc_rs_handle(cc.cast()).cast(),
                t.cast(),
                ptr::null(),
                dense,
                &mut tag,
                handled,
            )
        });
        if ok {
            crate::f2::storage::abi::granule_gp::sift_r3_cf_cc_note(tag, *handled);
        }
        ok
    }
}
pub unsafe extern "C" fn sift_cfstr_bits_live_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    m: *mut CStrMemo,
    cp: *const CCfiltPred,
    c: *const CChunk,
    dense_live: *const u64,
    live_nn: u32,
    dense: *mut u64,
    handled: *mut bool,
) -> bool {
    unsafe {
        run_in_arena(a, err, false, || {
            sift_pg_base::guard::call_host(|eb| {
                sift_r3_cfstr_bits_live_in(SiftR3CfstrBitsLiveInArgs {
                    m,
                    cp,
                    c,
                    dense_live,
                    live_nn,
                    dense,
                    handled_out: handled,
                    err: eb,
                })
            })
        })
    }
}
pub unsafe extern "C" fn sift_granule_filter_compressed_live_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    memo: *mut CStrMemo,
    v: *const CGranuleView,
    cp: *const CCfiltPred,
    live: *const u64,
    out_mask: *mut u64,
    res: *mut c_int,
) -> bool {
    unsafe {
        run_in_arena(a, err, false, || {
            sift_r3_granule_filter_ex(memo, &*v, &*cp, live, out_mask, ptr::null_mut(), ptr::null_mut(), res)
        })
    }
}
