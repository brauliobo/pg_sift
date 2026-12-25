//! Split submodule of `fsst`.

use super::*;

pub(super) fn nulltest_rows(cp: &CCfiltPred, c: &CChunk, out_mask: *mut u64) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let want_null = unsafe { (*cp.pred).op } == (SIFT_COLOP_ISNULL as i32);
    let nrows = c.nrows as u32;
    if c.validity.is_null() {
        return if want_null {
            SIFT_CFILT_ALL_FALSE
        } else {
            SIFT_CFILT_ALL_TRUE
        };
    }
    validity_words(c, out_mask);
    if want_null {
        let nw = (nrows as usize).div_ceil(64);
        for w in 0..nw {
            // SAFETY: `out_mask` has `nw` words.
            unsafe { *out_mask.add(w) = !*out_mask.add(w) };
        }
        if (nrows & 63) != 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_mask.add((nrows / 64) as usize) &= (1u64 << (nrows & 63)) - 1 };
        }
    }
    SIFT_CFILT_BITS
}

pub(super) fn dense_rows(
    memo: *mut CStrMemo,
    cp: &CCfiltPred,
    c: &CChunk,
    live: *const u64,
    dense: *mut u64,
    recheck_dense: *mut u64,
    has_recheck: *mut bool,
) -> Result<c_int, SiftError> {
    let mut dense_live = [0u64; SIFT_CFILT_DENSE_WORDS];
    let mut live_nn = c.nnonnull as u32;
    let mut dl: *const u64 = ptr::null();
    if !live.is_null() {
        live_nn = dense_live_make(c, live, dense_live.as_mut_ptr());
        if live_nn == 0 {
            return Ok(SIFT_CFILT_ALL_FALSE);
        }
        if live_nn < c.nnonnull as u32 {
            dl = dense_live.as_ptr();
        }
    }
    if cp.numeric {
        return numeric_dense(cp, c, dl, live_nn, dense);
    }
    if c.enc == SIFT_CENC_DICT_CODE {
        return dict_dense(cp, c, dl, live_nn, dense, recheck_dense, has_recheck);
    }
    let dl_or_live = if !live.is_null() {
        dense_live.as_ptr()
    } else {
        ptr::null()
    };
    let mut res = if c.enc == SIFT_CENC_STR_FSST {
        fsst_dense(cp, c, dl_or_live, dense)?
    } else {
        SIFT_CFILT_UNSUPPORTED
    };
    if res == SIFT_CFILT_UNSUPPORTED
        && cfstr_bits_live_in_impl(memo, cp, c, dl_or_live, live_nn, dense)?
    {
        res = dense_result_live(dense, ptr::null(), c.nnonnull as u32, c.nnonnull as u32);
    }
    Ok(res)
}

pub(super) fn key_exists_rows(c: &CChunk, out_mask: *mut u64) -> c_int {
    let nrows = c.nrows as u32;
    let nw = (nrows as usize).div_ceil(64);
    // SAFETY: `c.ref_` is valid.
    let enc = unsafe { (*c.ref_).enc };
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
        // SAFETY: `c.keyp` points to a validated `CKeyPresentHdr`.
        let kp = unsafe { &*kp_ptr };
        if kp.npresent == 0 {
            return SIFT_CFILT_ALL_FALSE;
        }
        if kp.npresent == nrows {
            return SIFT_CFILT_ALL_TRUE;
        }
        // SAFETY: `out_mask` has `nw` words.
        unsafe { ptr::write_bytes(out_mask, 0, nw) };
        let payload =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { (kp as *const crate::r3_f2_gp_ffi::granule_abi::CKeyPresentHdr).add(1) };
        if kp.mode == SIFT_KP_BITMAP {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(
                    payload.cast::<u8>(),
                    out_mask.cast::<u8>(),
                    (nrows as usize).div_ceil(8),
                );
            }
        } else if kp.mode == SIFT_KP_ARRAY16 {
            let rows = payload.cast::<u16>();
            for i in 0..kp.count as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let r = unsafe { *rows.add(i) } as u32;
                if r < nrows {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *out_mask.add((r >> 6) as usize) |= 1u64 << (r & 63) };
                }
            }
        } else {
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::write_bytes(out_mask.cast::<u8>(), 0xFF, nw * 8) };
            let rows = payload.cast::<u16>();
            for i in 0..kp.count as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let r = unsafe { *rows.add(i) } as u32;
                if r < nrows {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *out_mask.add((r >> 6) as usize) &= !(1u64 << (r & 63)) };
                }
            }
        }
        if (nrows & 63) != 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_mask.add(nw - 1) &= (1u64 << (nrows & 63)) - 1 };
        }
    }
    let mut hits = 0u32;
    for w in 0..nw {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        hits += unsafe { *out_mask.add(w) }.count_ones();
    }
    if hits == 0 {
        SIFT_CFILT_ALL_FALSE
    } else if hits == nrows {
        SIFT_CFILT_ALL_TRUE
    } else {
        SIFT_CFILT_BITS
    }
}

pub(super) fn live_is_empty(live: *const u64, nrows: u32) -> bool {
    let nw = (nrows as usize).div_ceil(64);
    let mut acc = 0u64;
    for w in 0..nw {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut word = unsafe { *live.add(w) };
        if w + 1 == nw && (nrows & 63) != 0 {
            word &= (1u64 << (nrows & 63)) - 1;
        }
        acc |= word;
    }
    acc == 0
}

pub(super) fn filter_opened(
    memo: *mut CStrMemo,
    cp: &CCfiltPred,
    c: &CChunk,
    live: *const u64,
    out_mask: *mut u64,
    recheck_mask: *mut u64,
    has_recheck: *mut bool,
) -> Result<c_int, SiftError> {
    let mut dense = [0u64; SIFT_CFILT_DENSE_WORDS];
    let mut recheck_dense = [0u64; SIFT_CFILT_DENSE_WORDS];
    let mut valid = [0u64; SIFT_CFILT_WORDS];
    let nrows = c.nrows as u32;
    let mut recheck = false;
    if !has_recheck.is_null() {
        // SAFETY: `has_recheck` is a valid out pointer.
        unsafe { *has_recheck = false };
    }
    if !live.is_null() && live_is_empty(live, nrows) {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_cfilt_stat_add(SIFT_CFSTAT_EMPTY_MASK_EVALS, 1) };
        return Ok(SIFT_CFILT_ALL_FALSE);
    }
    if cp.key_exists {
        return Ok(key_exists_rows(c, out_mask));
    }
    // SAFETY: `c.ref_` is valid.
    if (unsafe { (*c.ref_).flags } & SIFT_CHUNK_ALL_NULL) != 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let op = unsafe { (*cp.pred).op };
        return Ok(if op == (SIFT_COLOP_ISNULL as i32) {
            SIFT_CFILT_ALL_TRUE
        } else {
            SIFT_CFILT_ALL_FALSE
        });
    }
    if cp.nulltest {
        return Ok(nulltest_rows(cp, c, out_mask));
    }
    let res = dense_rows(
        memo,
        cp,
        c,
        live,
        dense.as_mut_ptr(),
        if !recheck_mask.is_null() {
            recheck_dense.as_mut_ptr()
        } else {
            ptr::null_mut()
        },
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
        // SAFETY: `out_mask` has `nw` words.
        unsafe { ptr::copy_nonoverlapping(dense.as_ptr(), out_mask, nw) };
        if recheck && !recheck_mask.is_null() {
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::copy_nonoverlapping(recheck_dense.as_ptr(), recheck_mask, nw) };
        }
    } else {
        validity_words(c, valid.as_mut_ptr());
        // SAFETY: `sift_bits_scatter_valid` is pure Rust.
        unsafe { sift_bits_scatter_valid(out_mask, dense.as_ptr(), valid.as_ptr(), nrows) };
        if recheck && !recheck_mask.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_bits_scatter_valid(
                    recheck_mask,
                    recheck_dense.as_ptr(),
                    valid.as_ptr(),
                    nrows,
                );
            }
        }
    }
    if !has_recheck.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *has_recheck = recheck };
    }
    Ok(SIFT_CFILT_BITS)
}

pub(crate) fn granule_filter_ex_impl(
    memo: *mut CStrMemo,
    v: &CGranuleView,
    cp: &CCfiltPred,
    live: *const u64,
    out_mask: *mut u64,
    recheck_mask: *mut u64,
    has_recheck: *mut bool,
) -> Result<c_int, SiftError> {
    if !has_recheck.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *has_recheck = false };
    }
    // SAFETY: testing shm hook (no-op in release builds).
    unsafe { sift_r3_cfilt_shm_ensure() };
    // SAFETY: `cp.pred` and `v.hdr` are valid.
    let col = unsafe { (*cp.pred).col };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let hdr = unsafe { &*v.hdr };
    if col < 0 || col + 1 >= hdr.nchunks as c_int {
        return Ok(SIFT_CFILT_UNSUPPORTED);
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rf_flags = unsafe { (*view_hdr_chunks(v).add((col + 1) as usize)).flags };
    if !cp.key_exists
        && (rf_flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS | SIFT_CHUNK_ELEMS)) != 0
    {
        return Ok(SIFT_CFILT_UNSUPPORTED);
    }
    let mut c = chunk_zeroed();
    chunk_open_impl(v, col + 1, &mut c)?;
    let r = filter_opened(memo, cp, &c, live, out_mask, recheck_mask, has_recheck);
    chunk_close_impl(&mut c);
    r
}

// ---- Throwing entrypoints (invoked via thin C trampolines in r3_granule_pg.c) ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_dict_pred_prepare(
    p: *const CColPred,
    n: u32,
    off: *const u32,
    bytes: *const c_char,
    out: *mut *mut CR3DictPredCache,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let dc = dict_pred_prepare_impl(unsafe { &*p }, n, off, bytes)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = dc };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_cfilt_compile(
    cp: *mut CCfiltPred,
    def: *const CR3ColDef,
    p: *const CColPred,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let ok = cfilt_compile_impl(unsafe { &mut *cp }, unsafe { &*def }, unsafe { &*p })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *ok_out = ok };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_fsst_pred_prepare(
    fsst: *const c_void,
    p: *const CColPred,
    out: *mut *mut CFsstPredCache,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let fc = fsst_pred_prepare_impl(fsst, unsafe { &*p })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = fc };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_granule_filter_ex(
    memo: *mut CStrMemo,
    v: *const CGranuleView,
    cp: *const CCfiltPred,
    live: *const u64,
    out_mask: *mut u64,
    recheck_mask: *mut u64,
    has_recheck: *mut bool,
    res_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let res = granule_filter_ex_impl(
            memo,
            unsafe { &*v },
            unsafe { &*cp },
            live,
            out_mask,
            recheck_mask,
            has_recheck,
        )?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *res_out = res };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_granule_filter_compressed_live(
    v: *const CGranuleView,
    cp: *const CCfiltPred,
    live: *const u64,
    out_mask: *mut u64,
    res_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let m = unsafe { sift_cfstr_memo_active() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_r3_granule_filter_ex(
            m,
            v,
            cp,
            live,
            out_mask,
            ptr::null_mut(),
            ptr::null_mut(),
            res_out,
            err,
        )
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_granule_filter_compressed_live_ex(
    v: *const CGranuleView,
    cp: *const CCfiltPred,
    live: *const u64,
    out_mask: *mut u64,
    recheck_mask: *mut u64,
    has_recheck: *mut bool,
    res_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let m = unsafe { sift_cfstr_memo_active() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_r3_granule_filter_ex(
            m,
            v,
            cp,
            live,
            out_mask,
            recheck_mask,
            has_recheck,
            res_out,
            err,
        )
    }
}

// ---- Arena worker wrappers replacing `src/col/granule/filter_a.c` (zero setjmp/longjmp!) ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cf_cc_filter_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    cc: *const c_void,
    t: *const CCfTest,
    dense: *mut u64,
    handled: *mut bool,
) -> bool {
    // SAFETY: caller passes valid arena, err, cc, test, dense, and handled pointers.
    unsafe {
        let mut tag = 0u8;
        let ok = run_in_arena(a, err, false, |eb| {
            sift_rs_cf_cc_filter_live(
                sift_cc_rs_handle(cc),
                t.cast(),
                ptr::null(),
                dense,
                &mut tag,
                handled,
                eb,
            )
        });
        if ok {
            crate::r3_f2_gp_ffi::granule_abi::sift_r3_cf_cc_note(tag, *handled);
        }
        ok
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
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
    // SAFETY: delegates to pure Rust `sift_r3_cfstr_bits_live_in` inside arena scope.
    unsafe {
        run_in_arena(a, err, false, |eb| {
            sift_r3_cfstr_bits_live_in(m, cp, c, dense_live, live_nn, dense, handled, eb)
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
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
    // SAFETY: delegates to pure Rust `sift_r3_granule_filter_ex` inside arena scope.
    unsafe {
        run_in_arena(a, err, false, |eb| {
            sift_r3_granule_filter_ex(
                memo,
                v,
                cp,
                live,
                out_mask,
                ptr::null_mut(),
                ptr::null_mut(),
                res,
                eb,
            )
        })
    }
}
